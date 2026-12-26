//! The keys of encrypted server channels in the client's flow (docs/e2ee.md). Each channel has
//! numbered keys, kept here in a key ring. Whoever writes first makes the first one; a new one
//! replaces it when someone who held it can no longer read the channel; members hand them to
//! devices that lack them, by themselves or only when someone approves, as the channel's rules say.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use hermes_proto::ErrorCode;
use hermes_proto::compat::features;
use hermes_proto::e2ee::{
    DeclineKeyRequest, DeviceKeys, EpochCheck, HeldKeys, KeyHandover, KeyPolicy, KeyPolicyOverride,
    KeyRequest, MAX_CHANNEL_KEYS, RequestAllKeysRequest, RequestKeysRequest, SealedChannelKey,
    StartEpochRequest,
};
use hermes_proto::id::Id;
use hermes_proto::permissions::Permissions;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::config::write_atomic;
use crate::core::{Core, CoreError, CoreEvent, Result, now_ms};
use crate::e2ee;
use crate::key_transfer::{AccountPart, KeyBundle};
use crate::rest;
use crate::secure::{AccountKeys, DEVICES_MAX_AGE_MS};
use crate::store::{Changed, HistoryAnchor};
use crate::sync::LockAny;
use crate::view;

/// A device asks for a channel's keys at most this often.
const REQUEST_EVERY_MS: i64 = 30_000;
/// How long a member waits, at most, before serving a request: others may be quicker.
const SERVE_JITTER_MS: u64 = 1500;
/// A request that could not be served is tried again after this long, a few times.
const SERVE_AGAIN: Duration = Duration::from_secs(10);
const SERVE_TRIES: u32 = 3;

pub const WAITING_FOR_KEYS: &str =
    "Encrypted. This will show once another member is online to share the keys with this device.";
/// The channel needs someone who manages the server to approve each new device.
pub const WAITING_FOR_APPROVAL: &str =
    "Encrypted. This will show once someone who manages the server approves this device.";
/// The same channel, where that person said no.
pub const TURNED_DOWN: &str =
    "Encrypted. Someone who manages the server turned this device's request down.";
/// The channel does not give new devices what was written before them: it never shows.
pub const HISTORY_HIDDEN: &str =
    "Written before this device could read the channel, and it doesn't share earlier messages.";

/// A channel's keys, encrypted on disk with a key from the OS credential store. They do not go in
/// the store itself: Windows credentials hold far too little.
pub(crate) struct KeyRing {
    path: Option<PathBuf>,
    wrap: Zeroizing<[u8; 32]>,
    keys: BTreeMap<(Id, u32), Zeroizing<[u8; 32]>>,
    pins: Pins,
    /// This account's earlier device keys, brought over from another device or a recovery key:
    /// direct messages sealed for those devices open here too.
    earlier: Vec<e2ee::Identity>,
    /// What the backup says of the account itself; its inbox is among `earlier`.
    account: Option<AccountPart>,
    /// The file could not be read and was set aside.
    damaged: bool,
}

/// What a server must not be able to talk this device out of.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Pins {
    /// Channels seen to need approval before a key is handed over.
    approved: BTreeSet<Id>,
    /// Channels seen to keep the past from new members.
    hidden_history: BTreeSet<Id>,
    /// The first sealed message seen in each conversation.
    sealed_since: BTreeMap<Id, Id>,
    /// This instance was seen to encrypt its channels.
    instance_sealed: bool,
    /// What was being written in each conversation.
    #[serde(default)]
    drafts: BTreeMap<Id, String>,
    /// Messages that had not gone out when Hermes closed: channel, text, what they answer. The
    /// form up to 1.5.1; only read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    outbox: Vec<(Id, String, Option<Id>)>,
    /// Messages that have not gone out yet.
    #[serde(default)]
    unsent: Vec<Unsent>,
    /// My own notes on people.
    #[serde(default)]
    notes: BTreeMap<Id, String>,
    /// Names I gave people, shown instead of theirs.
    #[serde(default)]
    local_names: BTreeMap<Id, String>,
    /// Messages I saved to come back to, newest saved last.
    #[serde(default)]
    saved: Vec<SavedMessage>,
}

/// A message I saved: where it is, and a copy of what it said when saved (the list shows
/// without asking the server, and an encrypted message stays readable here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMessage {
    pub channel: Id,
    pub message: Id,
    /// Unix ms.
    pub saved_at: i64,
    pub author: String,
    pub text: String,
}

/// A message that has not gone out yet, with everything needed to send it after a restart. Its
/// nonce stays the same, so the server knows one that did arrive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unsent {
    channel: Id,
    nonce: String,
    content: String,
    reply_to: Option<Id>,
    /// Uploaded already; the key of an encrypted one beside it.
    files: Vec<(
        hermes_proto::models::Attachment,
        Option<hermes_proto::e2ee::SealedFile>,
    )>,
    poll: Option<hermes_proto::api::NewPoll>,
    created_at: i64,
    /// It failed for this reason, so it waits for the person.
    failed: Option<String>,
}

impl Unsent {
    fn of(p: &crate::store::PendingMessage) -> Unsent {
        Unsent {
            channel: p.channel_id,
            nonce: p.nonce.clone(),
            content: p.content.clone(),
            reply_to: p.reply_to,
            files: (p.attachments.iter())
                .map(|a| (a.clone(), a.sealed.clone()))
                .collect(),
            poll: p.poll.clone(),
            created_at: p.created_at,
            failed: match &p.state {
                crate::store::PendingState::Failed(why) => Some(why.clone()),
                _ => None,
            },
        }
    }

    fn pending(self, local_id: crate::store::LocalId) -> crate::store::PendingMessage {
        use crate::store::PendingState;
        crate::store::PendingMessage {
            local_id,
            nonce: self.nonce,
            channel_id: self.channel,
            content: self.content,
            reply_to: self.reply_to,
            attachments: (self.files.into_iter())
                .map(|(mut file, sealed)| {
                    file.sealed = sealed;
                    file
                })
                .collect(),
            poll: self.poll,
            state: (self.failed).map_or(PendingState::Queued, PendingState::Failed),
            created_at: self.created_at,
        }
    }
}

/// Saved messages kept at most.
const MAX_SAVED: usize = 1000;

/// The ring's file.
#[derive(Serialize, Deserialize)]
struct Stored<K> {
    keys: Vec<(Id, u32, K)>,
    pins: Pins,
    /// `KeyRing::earlier`, as `Identity::to_secret`.
    #[serde(default)]
    devices: Vec<K>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<AccountPart>,
}

impl KeyRing {
    /// An error means that there are keys which can't be read right now: nothing may be saved
    /// over them.
    pub(crate) fn load(
        mut path: Option<PathBuf>,
        wrap: Zeroizing<[u8; 32]>,
    ) -> std::io::Result<KeyRing> {
        let mut keys = BTreeMap::new();
        let file = match &path {
            Some(path) => crate::disk::read_kept(path)?,
            None => None,
        };
        let stored = file.as_ref().and_then(|sealed| {
            let plain = e2ee::open_local(&wrap, sealed).ok()?;
            serde_json::from_slice::<Stored<String>>(&plain)
                .ok()
                .or_else(|| {
                    // The form from before pins were kept.
                    let keys = serde_json::from_slice(&plain).ok()?;
                    Some(Stored {
                        keys,
                        pins: Pins::default(),
                        devices: Vec::new(),
                        account: None,
                    })
                })
        });
        let damaged = file.is_some() && stored.is_none();
        if damaged
            && let Some(file) = &path
            && let Err(err) = crate::disk::set_aside(file)
        {
            tracing::warn!(
                "the channel keys in {} are unreadable and could not be set aside ({err}); new \
                 ones are only kept until Hermes closes",
                file.display()
            );
            path = None;
        }
        let (list, pins, devices, account) =
            stored.map_or_else(Default::default, |s| (s.keys, s.pins, s.devices, s.account));
        for (channel, epoch, key) in list {
            if let Ok(key) = e2ee::decode_key(&key) {
                keys.insert((channel, epoch), key);
            }
        }
        let earlier = devices
            .into_iter()
            .map(Zeroizing::new)
            .filter_map(|secret| e2ee::Identity::from_secret(&secret))
            .collect();
        Ok(KeyRing {
            path,
            wrap,
            keys,
            pins,
            earlier,
            account,
            damaged,
        })
    }

    pub(crate) fn account(&self) -> Option<&AccountPart> {
        self.account.as_ref()
    }

    pub(crate) fn set_account(&mut self, account: Option<AccountPart>) {
        if self.account != account {
            self.account = account;
            self.save();
        }
    }

    fn identity(&self, device: &str) -> Option<&e2ee::Identity> {
        self.earlier.iter().find(|i| i.device_id() == device)
    }

    /// Whether the secret keys of `device` are here.
    pub(crate) fn holds_device(&self, device: &str) -> bool {
        self.identity(device).is_some()
    }

    /// The account's own key pair.
    pub(crate) fn inbox(&self) -> Option<&e2ee::Identity> {
        self.identity(self.account.as_ref()?.inbox.as_ref()?)
    }

    /// Whether the key pair `part` names is here.
    pub(crate) fn has_inbox(&self, part: &AccountPart) -> bool {
        part.inbox
            .as_ref()
            .is_some_and(|id| self.identity(id).is_some())
    }

    /// Makes a key pair for the account; its device ID, to go in its [`AccountPart`].
    pub(crate) fn new_inbox(&mut self) -> String {
        let inbox = e2ee::Identity::generate();
        let id = inbox.device_id().to_owned();
        self.earlier.push(inbox);
        self.save();
        id
    }

    pub(crate) fn damaged(&self) -> bool {
        self.damaged
    }

    /// Earlier device keys of this account (see `earlier`).
    pub(crate) fn earlier(&self) -> &[e2ee::Identity] {
        &self.earlier
    }

    /// Every key this device holds for `user`, `current` (this device's) first.
    pub(crate) fn export(&self, current: &e2ee::Identity, user: Id) -> KeyBundle {
        KeyBundle {
            user,
            identities: std::iter::once(current)
                .chain(&self.earlier)
                .map(|i| i.to_secret().to_string())
                .collect(),
            channel_keys: self
                .keys
                .iter()
                .map(|((channel, epoch), key)| {
                    (*channel, *epoch, e2ee::encode_key(key).to_string())
                })
                .collect(),
            account: self.account.clone(),
            account_key: None,
        }
    }

    /// Takes in what another device of mine had; a key held already stays. How many keys were new.
    pub(crate) fn import(&mut self, bundle: &KeyBundle, current: &e2ee::Identity) -> usize {
        let mut new = 0;
        for secret in &bundle.identities {
            let Some(identity) = e2ee::Identity::from_secret(secret) else {
                continue;
            };
            let known = identity.device_id() == current.device_id()
                || self
                    .earlier
                    .iter()
                    .any(|e| e.device_id() == identity.device_id());
            if !known {
                self.earlier.push(identity);
                new += 1;
            }
        }
        for (channel, epoch, key) in &bundle.channel_keys {
            if let Ok(key) = e2ee::decode_key(key)
                && let std::collections::btree_map::Entry::Vacant(free) =
                    self.keys.entry((*channel, *epoch))
            {
                free.insert(key);
                new += 1;
            }
        }
        if new > 0 {
            self.save();
        }
        new
    }

    /// The newest key held for a channel; 0 when there is none.
    fn newest_epoch(&self, channel: Id) -> u32 {
        self.epochs(channel).last().copied().unwrap_or(0)
    }

    /// Applies what was pinned to what the server says, and pins what is stricter. Whether the
    /// server was asking for less than has been seen before.
    fn pin_policy(&mut self, channel: Id, policy: &mut KeyPolicy) -> bool {
        let mut loosened = false;
        let mut changed = false;
        if policy.handover == KeyHandover::Approved {
            changed |= self.pins.approved.insert(channel);
        } else if self.pins.approved.contains(&channel) {
            policy.handover = KeyHandover::Approved;
            loosened = true;
        }
        if !policy.new_members_read_history {
            changed |= self.pins.hidden_history.insert(channel);
        } else if self.pins.hidden_history.contains(&channel) {
            policy.new_members_read_history = false;
            loosened = true;
        }
        if changed {
            self.save();
        }
        loosened
    }

    /// I changed this channel's rules myself, so whatever the server says next is real.
    fn unpin_policy(&mut self, channel: Id) {
        let removed = self.pins.approved.remove(&channel);
        if self.pins.hidden_history.remove(&channel) || removed {
            self.save();
        }
    }

    /// Remembers the earliest sealed message seen in a conversation.
    pub(crate) fn note_sealed(&mut self, channel: Id, message: Id) {
        let first = self.pins.sealed_since.entry(channel).or_insert(message);
        let earlier = message < *first;
        let new = *first == message;
        if earlier {
            *first = message;
        }
        if earlier || new {
            self.save();
        }
    }

    /// The first sealed message seen in a conversation.
    pub(crate) fn sealed_since(&self, channel: Id) -> Option<Id> {
        self.pins.sealed_since.get(&channel).copied()
    }

    fn remember_instance_sealed(&mut self) {
        if !self.pins.instance_sealed {
            self.pins.instance_sealed = true;
            self.save();
        }
    }

    fn get(&self, channel: Id, epoch: u32) -> Option<Zeroizing<[u8; 32]>> {
        self.keys.get(&(channel, epoch)).cloned()
    }

    /// The epochs of a channel I hold keys for, oldest first.
    fn epochs(&self, channel: Id) -> Vec<u32> {
        self.keys
            .range((channel, 0)..=(channel, u32::MAX))
            .map(|((_, epoch), _)| *epoch)
            .collect()
    }

    /// Every channel's epochs I hold keys for.
    fn held(&self) -> Vec<HeldKeys> {
        let mut out: Vec<HeldKeys> = Vec::new();
        for (channel, epoch) in self.keys.keys() {
            match out.last_mut().filter(|h| h.channel_id == *channel) {
                Some(held) => held.epochs.push(*epoch),
                None => out.push(HeldKeys {
                    channel_id: *channel,
                    epochs: vec![*epoch],
                }),
            }
        }
        out
    }

    /// Whether it was new.
    fn insert(&mut self, channel: Id, epoch: u32, key: Zeroizing<[u8; 32]>) -> bool {
        // A key already held is never replaced: whoever hands one over cannot swap it.
        if let std::collections::btree_map::Entry::Vacant(free) = self.keys.entry((channel, epoch))
        {
            free.insert(key);
            self.save();
            return true;
        }
        false
    }

    /// Forgets a channel's keys newer than `epoch`; how many.
    fn forget_after(&mut self, channel: Id, epoch: u32) -> usize {
        let newer: Vec<u32> = self
            .epochs(channel)
            .into_iter()
            .filter(|e| *e > epoch)
            .collect();
        for e in &newer {
            self.keys.remove(&(channel, *e));
        }
        if !newer.is_empty() {
            self.save();
        }
        newer.len()
    }

    fn remove(&mut self, channel: Id, epoch: u32) {
        if self.keys.remove(&(channel, epoch)).is_some() {
            self.save();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let encoded: Vec<(Id, u32, Zeroizing<String>)> = self
            .keys
            .iter()
            .map(|((channel, epoch), key)| (*channel, *epoch, e2ee::encode_key(key)))
            .collect();
        let list: Vec<(Id, u32, &str)> = encoded
            .iter()
            .map(|(channel, epoch, key)| (*channel, *epoch, key.as_str()))
            .collect();
        let devices: Vec<Zeroizing<String>> = self.earlier.iter().map(|i| i.to_secret()).collect();
        let stored = Stored {
            keys: list,
            pins: self.pins.clone(),
            devices: devices.iter().map(|s| s.as_str()).collect(),
            account: self.account.clone(),
        };
        let Ok(plain) = serde_json::to_vec(&stored).map(Zeroizing::new) else {
            return;
        };
        let Ok(sealed) = e2ee::seal_local(&self.wrap, &plain) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(err) = write_atomic(path, &sealed) {
            tracing::error!("could not keep this channel's keys: {err}");
        }
    }
}

/// What is known of a channel's keys.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ChannelState {
    fetched_at: i64,
    current: u32,
    rotate_needed: bool,
    policy: KeyPolicy,
    /// This device asked and was turned down.
    declined: bool,
}

/// What became of a key handed to this device.
enum Opened {
    Kept,
    /// Not the channel's key: someone else may hand over the right one.
    Wrong,
    /// Could not be checked now.
    Unsure,
}

/// Whom a new key is for, beyond those who read the channel already.
#[derive(Clone, Copy)]
enum Change<'a> {
    None,
    /// A device just let in.
    Device(&'a KeyRequest),
    /// A bot just let in, with the devices its owner stands for.
    Reader(Id, &'a [DeviceKeys]),
    /// Not for this bot, whatever the server says.
    Without(Id),
}

/// Per account: channels' states and the requests waiting for someone to approve them.
#[derive(Default)]
pub(crate) struct ChannelKeyCache {
    states: HashMap<Id, ChannelState>,
    asked_at: HashMap<Id, i64>,
    waiting: Vec<KeyRequest>,
    /// The epoch up to which the keys sealed for the account itself were looked at.
    inbox_seen: HashMap<Id, u32>,
    /// Channels already warned about, so that it is said once.
    warned: HashSet<Id>,
}

fn locked(err: impl std::fmt::Display) -> CoreError {
    CoreError::Encryption(format!("Could not encrypt: {err}"))
}

/// Why a send fails when this device lacks the channel's current key. A message that failed
/// with it offers "Start a new key" to those allowed (#95).
pub const KEYS_NOT_SHARED: &str = "This channel's keys have not been shared with this device yet";

impl Core {
    /// Whether what is written in this channel is encrypted.
    pub fn channel_is_encrypted(&self, inst: &str, channel: Id) -> bool {
        let (said, server_channel) = self.store().instance(inst).map_or((false, false), |s| {
            (
                s.channel_encrypted(channel),
                // One gone meanwhile counts too: what waited to be sent there must not go out
                // in clear.
                s.channel(channel).is_none_or(|c| {
                    !c.kind.is_private()
                        && c.kind.has_messages()
                        && c.kind != hermes_proto::models::ChannelKind::Feed
                }),
            )
        });
        let Some(keys) = self.account_keys(inst) else {
            return said;
        };
        let mut ring = keys.ring.lock_any();
        if said && server_channel {
            ring.remember_instance_sealed();
        }
        // One word from the server must not be enough to turn encryption off.
        said || (server_channel && ring.pins.instance_sealed)
    }

    fn forget_state(keys: &AccountKeys, channel: Id) {
        let mut cache = keys.channels.lock_any();
        cache.states.remove(&channel);
    }

    /// What the server says about a channel's keys, no older than `max_age_ms`. Any new key it
    /// holds for this device goes in the ring.
    async fn channel_state(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        max_age_ms: i64,
    ) -> Result<ChannelState> {
        let now = now_ms();
        if let Some(state) = keys
            .channels
            .lock_any()
            .states
            .get(&channel)
            .filter(|s| now - s.fetched_at < max_age_ms)
        {
            return Ok(*state);
        }
        let response = self
            .rest(inst)?
            .channel_keys(channel, keys.identity.device_id())
            .await?;
        let held = keys.ring.lock_any().epochs(channel);
        let mut wrong = Vec::new();
        for sealed in &response.keys {
            if !held.contains(&sealed.epoch) {
                let check = response.checks.iter().find(|c| c.epoch == sealed.epoch);
                if let Opened::Wrong = self
                    .open_sealed_key(inst, keys, channel, sealed, check)
                    .await
                {
                    wrong.push(sealed.epoch);
                }
            }
        }
        if !wrong.is_empty() && self.has_key_safety(inst) {
            // Turned down once: the server then keeps them from me, and takes another's.
            self.ask_for_keys_of(inst, keys, channel, wrong, false)
                .await;
        }
        self.look_in_inbox(inst, keys, channel, response.current_epoch, response.policy)
            .await;
        if response.wants_letterbox {
            self.say_letterbox(inst, keys, channel, response.current_epoch)
                .await;
        }
        let mut policy = response.policy;
        let loosened = keys.ring.lock_any().pin_policy(channel, &mut policy);
        if loosened && keys.channels.lock_any().warned.insert(channel) {
            self.emit(CoreEvent::Error(
                "The server now says a channel's keys need less approval than before. This device \
                 keeps to the stricter rule."
                    .to_owned(),
            ));
        }
        let state = ChannelState {
            fetched_at: now,
            current: response.current_epoch,
            rotate_needed: response.rotate_needed,
            policy,
            declined: response.declined,
        };
        keys.channels.lock_any().states.insert(channel, state);
        Ok(state)
    }

    /// Takes the keys that were sealed for the account while none of its devices was signed in.
    /// In an approved channel this device, once let in, also hands the account the current key:
    /// it is then among those the next one goes to. Once per epoch and run.
    async fn look_in_inbox(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        current: u32,
        policy: KeyPolicy,
    ) {
        let (inbox, lacking) = {
            let ring = keys.ring.lock_any();
            let Some(inbox) = ring.inbox().map(|i| i.public(keys.me)) else {
                return;
            };
            let held = ring.epochs(channel);
            (inbox, (1..=current).any(|e| !held.contains(&e)))
        };
        let approved = policy.handover == KeyHandover::Approved;
        let seen = keys.channels.lock_any().inbox_seen.get(&channel).copied();
        if current == 0 || seen == Some(current) || !(lacking || approved) {
            return;
        }
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        let Ok(response) = rest.channel_keys(channel, &inbox.device_id).await else {
            return;
        };
        for sealed in &response.keys {
            if keys.ring.lock_any().get(channel, sealed.epoch).is_none() {
                let check = response.checks.iter().find(|c| c.epoch == sealed.epoch);
                self.open_sealed_key(inst, keys, channel, sealed, check)
                    .await;
            }
        }
        let has_current = response.keys.iter().any(|k| k.epoch == current);
        let key = keys.ring.lock_any().get(channel, current);
        // Not let in yet: there is nothing to hand over, so this looks again later.
        if approved && !has_current && key.is_none() {
            return;
        }
        keys.channels.lock_any().inbox_seen.insert(channel, current);
        if approved
            && !has_current
            && let Some(key) = key
        {
            let sealed = e2ee::seal_channel_key(
                &keys.identity,
                keys.me,
                channel,
                current,
                &key,
                keys.me,
                &inbox,
            );
            if let Ok(sealed) = sealed
                && let Err(err) = rest.deliver_channel_keys(channel, vec![sealed]).await
            {
                tracing::debug!("the account itself could not be given a key: {err}");
            }
        }
    }

    fn has_key_safety(&self, inst: &str) -> bool {
        self.store()
            .instance(inst)
            .is_some_and(|s| s.has_feature(features::KEY_SAFETY))
    }

    /// The pinned keys of someone's device, asked for if they are new to me. An error is one of
    /// the network; `None` means nobody lists such a device.
    pub(crate) async fn device_of(
        &self,
        inst: &str,
        keys: &AccountKeys,
        user: Id,
        device: &str,
    ) -> Result<Option<hermes_proto::e2ee::DeviceKeys>> {
        if let Some(found) = keys.known_device(user, device) {
            return Ok(Some(found));
        }
        self.fetch_devices(inst, keys, &[user], 0).await?;
        Ok(keys.known_device(user, device))
    }

    /// Checks a key handed to this device and keeps it. Only what its pinned sender signed
    /// counts, and only if it is what the maker of the epoch said it is.
    async fn open_sealed_key(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        sealed: &SealedChannelKey,
        check: Option<&EpochCheck>,
    ) -> Opened {
        let sender = match self
            .device_of(inst, keys, sealed.sender_id, &sealed.sender_device)
            .await
        {
            Ok(Some(sender)) => sender,
            Ok(None) => {
                tracing::warn!("a key of channel {channel} came from an unknown device");
                return Opened::Wrong;
            }
            Err(_) => return Opened::Unsure,
        };
        let opened = if sealed.device == keys.identity.device_id() {
            e2ee::open_channel_key(&keys.identity, channel, sealed, &sender)
        } else {
            match keys.ring.lock_any().identity(&sealed.device) {
                Some(own) => e2ee::open_channel_key(own, channel, sealed, &sender),
                None => Err(e2ee::E2eeError::NotForThisDevice),
            }
        };
        let key = match opened {
            Ok(key) => key,
            Err(err) => {
                tracing::warn!("a key of channel {channel} failed to open: {err}");
                return Opened::Wrong;
            }
        };
        if let Some(check) = check {
            match self
                .device_of(inst, keys, check.user_id, &check.device)
                .await
            {
                Ok(Some(maker)) if e2ee::contradicts_check(&key, channel, check, &maker) => {
                    tracing::warn!(
                        "{} handed over a wrong key of channel {channel}: turned down",
                        sealed.sender_id
                    );
                    return Opened::Wrong;
                }
                Ok(_) => {}
                Err(_) => return Opened::Unsure,
            }
        }
        if keys.ring.lock_any().insert(channel, sealed.epoch, key) {
            self.backup_soon(inst);
        }
        Opened::Kept
    }

    /// The devices an approved channel's next key goes to: those someone who holds the current
    /// key let in. The server's word is not enough for that, so each handover has to prove it.
    /// For handovers of clients that sent no proof, a device known here for longer has to do.
    fn approved_devices(
        &self,
        keys: &AccountKeys,
        channel: Id,
        current: u32,
        members: &hermes_proto::e2ee::KeyMembers,
    ) -> HashSet<(Id, String)> {
        let key = keys.ring.lock_any().get(channel, current);
        let directory = keys.directory.lock_any();
        if members.handovers.is_empty() {
            // A server from before handovers were listed only says who holds the key.
            return members
                .holders
                .iter()
                .flat_map(|&user| {
                    directory
                        .live_devices(user)
                        .into_iter()
                        .map(move |d| (user, d.device_id))
                })
                .filter(|(user, device)| directory.is_familiar(*user, device))
                .collect();
        }
        members
            .handovers
            .iter()
            .filter(|h| match (&h.proof, &key) {
                (Some(_), Some(key)) => e2ee::proves_handover(key, channel, h),
                _ => directory.is_familiar(h.user_id, &h.device),
            })
            .map(|h| (h.user_id, h.device.clone()))
            .collect()
    }

    /// Tells the server, for its bots, what the letterbox of a channel's current key is.
    async fn say_letterbox(&self, inst: &str, keys: &AccountKeys, channel: Id, epoch: u32) {
        let Some(key) = keys.ring.lock_any().get(channel, epoch) else {
            return;
        };
        let signed = e2ee::sign_letterbox(&keys.identity, keys.me, channel, epoch, &key);
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        if let Err(err) = rest.put_letterbox(channel, &signed).await {
            tracing::debug!("could not say the letterbox of {channel}: {err}");
        }
    }

    /// Asks the server anew about a channel's keys the next time they are needed.
    pub(crate) fn forget_channel_state(&self, inst: &str, channel: Id) {
        let keys_of = self.ruling_channel(inst, channel);
        if let Some(keys) = self.account_keys(inst) {
            Self::forget_state(&keys, keys_of);
        }
    }

    /// The bots' devices that someone who holds the current key let in. For a bot that has to be
    /// proven in every channel, also where people get the keys by themselves: a server could say
    /// of any bot that it reads the channel.
    fn proven_bots(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        current: u32,
        members: &hermes_proto::e2ee::KeyMembers,
    ) -> HashSet<(Id, String)> {
        let Some(key) = keys.ring.lock_any().get(channel, current) else {
            return HashSet::new();
        };
        members
            .handovers
            .iter()
            .filter(|h| self.is_bot(inst, h.user_id) && e2ee::proves_handover(&key, channel, h))
            .map(|h| (h.user_id, h.device.clone()))
            .collect()
    }

    fn is_bot(&self, inst: &str, user: Id) -> bool {
        self.store().instance(inst).is_some_and(|s| s.is_bot(user))
    }

    /// Lets a bot read what is written in a channel from now on: with a new key, which it is
    /// handed and nothing older. Only for those with Manage Server.
    pub async fn let_bot_read(&self, inst: &str, channel: Id, bot: Id) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let owner = self
            .store()
            .instance(inst)
            .and_then(|s| s.bot(bot).map(|b| b.owner.id))
            .ok_or_else(|| CoreError::Refused("This bot is not here any more".into()))?;
        let devices = self.bot_devices(inst, &keys, bot, owner).await?;
        // Without the current key the others who read it could not be told from made-up ones.
        self.key_for_sending(inst, &keys, channel).await?;
        for _ in 0..3 {
            let state = self.channel_state(inst, &keys, channel, 0).await?;
            let change = Change::Reader(bot, &devices);
            if self
                .start_epoch(inst, &keys, channel, state, change)
                .await?
            {
                return Ok(());
            }
        }
        Err(CoreError::Refused(
            "This channel got another new key at the same time. Try again.".into(),
        ))
    }

    /// Takes that back, and starts a key without the bot. If this device can't, the next one to
    /// write does.
    pub async fn stop_bot_reading(&self, inst: &str, channel: Id, bot: Id) -> Result<()> {
        self.rest(inst)?.stop_bot_reading(channel, bot).await?;
        let Some(keys) = self.account_keys(inst) else {
            return Ok(());
        };
        let state = self.channel_state(inst, &keys, channel, 0).await?;
        if state.current == 0 || keys.ring.lock_any().get(channel, state.current).is_none() {
            return Ok(());
        }
        let started = self
            .start_epoch(inst, &keys, channel, state, Change::Without(bot))
            .await;
        if let Err(err) = started {
            tracing::warn!("channel {channel} has no key without the bot yet: {err}");
        }
        Ok(())
    }

    /// Starts the next key, for everyone it is meant for and with `change`. `false`: someone else
    /// was quicker, which is fine unless something was to change.
    async fn start_epoch(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        state: ChannelState,
        change: Change<'_>,
    ) -> Result<bool> {
        self.refuse_rollback(inst, keys, channel, state).await?;
        let rest = self.rest(inst)?;
        let members = rest.channel_key_members(channel).await?;
        let mut users = members.users.clone();
        if !users.contains(&keys.me) {
            users.push(keys.me);
        }
        let mut readers = self.proven_bots(inst, keys, channel, state.current, &members);
        if let Change::Reader(bot, _) | Change::Without(bot) = change {
            // One just let in is added below, with the devices its owner stands for.
            readers.retain(|(user, _)| *user != bot);
        }
        users.retain(|u| !self.is_bot(inst, *u) || readers.iter().any(|(bot, _)| bot == u));
        // Nobody gets an approved channel's key without having been let in.
        let approved = match state.policy.handover {
            KeyHandover::Automatic => None,
            KeyHandover::Approved => {
                let mut approved = self.approved_devices(keys, channel, state.current, &members);
                if let Change::Device(r) = change {
                    approved.insert((r.user_id, r.device.clone()));
                }
                approved.extend(readers.iter().cloned());
                users.retain(|u| *u == keys.me || approved.iter().any(|(a, _)| a == u));
                Some(approved)
            }
        };
        self.fetch_devices(inst, keys, &users, DEVICES_MAX_AGE_MS)
            .await?;
        let epoch = state.current + 1;
        let key = e2ee::new_channel_key();
        // The devices are copied out first: sealing for a big channel takes a while, and the
        // directory is needed elsewhere meanwhile.
        let mut devices: Vec<_> = {
            let directory = keys.directory.lock_any();
            users
                .iter()
                .flat_map(|&user| {
                    directory
                        .live_devices(user)
                        .into_iter()
                        .map(move |d| (user, d))
                })
                .filter(|(user, d)| {
                    let one = (*user, d.device_id.clone());
                    if readers.iter().any(|(bot, _)| bot == user) {
                        return readers.contains(&one);
                    }
                    approved.as_ref().is_none_or(|a| a.contains(&one))
                })
                .collect()
        };
        if !devices
            .iter()
            .any(|(_, d)| d.device_id == keys.identity.device_id())
        {
            devices.push((keys.me, keys.identity.public(keys.me)));
        }
        if let Change::Reader(bot, its) = change {
            // First, as only so many go along with the new key itself.
            devices.splice(0..0, its.iter().map(|d| (bot, d.clone())));
        }
        let mut sealed = Vec::with_capacity(devices.len());
        for (user, device) in devices {
            sealed.push(
                e2ee::seal_channel_key(
                    &keys.identity,
                    keys.me,
                    channel,
                    epoch,
                    &key,
                    user,
                    &device,
                )
                .map_err(locked)?,
            );
        }
        let rest_of_keys = sealed.split_off(sealed.len().min(MAX_CHANNEL_KEYS));
        let check = e2ee::epoch_check(&keys.identity, keys.me, channel, epoch, &key);
        let letterbox = e2ee::sign_letterbox(&keys.identity, keys.me, channel, epoch, &key);
        keys.ring.lock_any().insert(channel, epoch, key);
        let req = StartEpochRequest {
            epoch,
            keys: sealed,
            check: Some(check),
            letterbox: Some(letterbox),
        };
        let started = match change {
            Change::Reader(bot, _) => rest.let_bot_read(channel, bot, &req).await,
            _ => rest.start_channel_epoch(channel, &req).await,
        };
        if let Err(err) = started {
            keys.ring.lock_any().remove(channel, epoch);
            Self::forget_state(keys, channel);
            return match err {
                rest::Error::Api(api) if api.code == ErrorCode::Conflict => Ok(false),
                err => Err(err.into()),
            };
        }
        self.backup_soon(inst);
        for chunk in rest_of_keys.chunks(MAX_CHANNEL_KEYS) {
            rest.deliver_channel_keys(channel, chunk.to_vec()).await?;
        }
        Self::forget_state(keys, channel);
        Ok(true)
    }

    /// Refuses a server that offers an older key than this device already holds: it would send
    /// messages back to a key someone who has left may still have.
    async fn refuse_rollback(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        state: ChannelState,
    ) -> Result<()> {
        let newest = keys.ring.lock_any().newest_epoch(channel);
        if newest <= state.current {
            return Ok(());
        }
        // A key may have arrived since this was asked.
        let fresh = self.channel_state(inst, keys, channel, 0).await?;
        if newest > fresh.current {
            return Err(CoreError::Encryption(
                "The server offered an older key for this channel than this device has, so nothing \
                 was sent. If the server was restored from a backup, an owner can start a new key \
                 from the channel's menu."
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Nothing of mine goes into a feed channel, the only kind of a server's channels that is
    /// never encrypted: not even what was written before the server called it one.
    pub(crate) fn refuse_feed(&self, inst: &str, channel: Id) -> Result<()> {
        if self
            .store()
            .instance(inst)
            .is_some_and(|s| s.is_feed(channel))
        {
            return Err(CoreError::Refused("Only webhooks post here".into()));
        }
        Ok(())
    }

    /// The channel whose keys count for `channel`: a thread uses those of the one it is in.
    pub(crate) fn ruling_channel(&self, inst: &str, channel: Id) -> Id {
        let store = self.store();
        store
            .instance(inst)
            .map_or(channel, |s| s.ruling_channel(channel))
    }

    /// The key to write in a channel with. Makes one if there is none or it has to be replaced.
    pub(crate) async fn key_for_sending(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
    ) -> Result<(u32, Zeroizing<[u8; 32]>)> {
        let mut state = self
            .channel_state(inst, keys, channel, self.inner.channel_state_max_age_ms)
            .await?;
        self.refuse_rollback(inst, keys, channel, state).await?;
        // In an approved channel only someone who was let in may go on with the next key; anyone
        // else asks, or starts anew on purpose ([`Core::restart_channel_key`]).
        let let_in = state.policy.handover == KeyHandover::Automatic
            || keys.ring.lock_any().get(channel, state.current).is_some();
        if state.current == 0 || (state.rotate_needed && let_in) {
            self.start_epoch(inst, keys, channel, state, Change::None)
                .await?;
            state = self.channel_state(inst, keys, channel, 0).await?;
        }
        let key = keys.ring.lock_any().get(channel, state.current);
        match key {
            Some(key) => Ok((state.current, key)),
            None => {
                self.request_keys(inst, keys, channel).await;
                Err(CoreError::Encryption(KEYS_NOT_SHARED.into()))
            }
        }
    }

    /// The key a message was written with, if this device has it; otherwise asks for it.
    pub(crate) async fn key_for_reading(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        epoch: u32,
    ) -> Option<Zeroizing<[u8; 32]>> {
        if let Some(key) = keys.ring.lock_any().get(channel, epoch) {
            return Some(key);
        }
        let _ = self
            .channel_state(inst, keys, channel, self.inner.channel_state_max_age_ms)
            .await;
        let key = keys.ring.lock_any().get(channel, epoch);
        if key.is_none() {
            self.request_keys(inst, keys, channel).await;
        }
        key
    }

    /// Why a message of `channel` can't be read yet, from the channel's rules: whether its keys
    /// will come on their own, wait for an approval, or never come (earlier messages hidden).
    pub(crate) async fn waiting_reason(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        epoch: u32,
    ) -> &'static str {
        let max_age = self.inner.channel_state_max_age_ms;
        match self.channel_state(inst, keys, channel, max_age).await {
            // The current key still comes; only what is older than that stays closed.
            Ok(state) if !state.policy.new_members_read_history && epoch < state.current => {
                HISTORY_HIDDEN
            }
            Ok(state) if state.declined => TURNED_DOWN,
            Ok(state) if state.policy.handover == KeyHandover::Approved => WAITING_FOR_APPROVAL,
            _ => WAITING_FOR_KEYS,
        }
    }

    /// Tells the channel this device lacks its keys.
    async fn request_keys(&self, inst: &str, keys: &AccountKeys, channel: Id) {
        {
            let now = now_ms();
            let mut cache = keys.channels.lock_any();
            if cache
                .asked_at
                .get(&channel)
                .is_some_and(|at| now - at < REQUEST_EVERY_MS)
            {
                return;
            }
            cache.asked_at.insert(channel, now);
        }
        self.ask_for_keys_of(inst, keys, channel, Vec::new(), false)
            .await;
    }

    /// Asks once more for a channel's keys after someone turned this device down.
    pub async fn ask_for_channel_keys_again(&self, inst: &str, channel: Id) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let channel = self.ruling_channel(inst, channel);
        self.ask_for_keys_of(inst, &keys, channel, Vec::new(), true)
            .await;
        self.keys_delivered(inst, channel);
        Ok(())
    }

    /// Asks for the keys of a channel this device lacks, and turns down `rejected` ones.
    async fn ask_for_keys_of(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
        rejected: Vec<u32>,
        again: bool,
    ) {
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        let request = RequestKeysRequest {
            device: keys.identity.device_id().to_owned(),
            held: keys.ring.lock_any().epochs(channel),
            rejected,
            again,
        };
        if let Err(err) = rest.request_channel_keys(channel, &request).await {
            tracing::warn!("could not ask for the keys of channel {channel}: {err}");
        }
    }

    /// After `ready`: asks for every key this device lacks, so channels are readable before they
    /// are first opened, and even if nobody is online by then.
    pub(crate) async fn request_all_keys(&self, inst: &str, keys: &AccountKeys) {
        if !self.has_key_safety(inst) {
            return;
        }
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        let request = RequestAllKeysRequest {
            device: keys.identity.device_id().to_owned(),
            held: keys.ring.lock_any().held(),
        };
        if let Err(err) = rest.request_all_keys(&request).await {
            tracing::warn!("could not ask for this device's missing keys: {err}");
        }
    }

    /// Devices lack keys: answers them after a short wait. Whoever draws the shortest wait is
    /// first, the others then find them served. Requests that come during the wait share a round.
    pub(crate) fn key_requested(&self, inst: &str) {
        self.serve_after(inst, Duration::ZERO, 1);
    }

    fn serve_after(&self, inst: &str, wait: Duration, attempt: u32) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        if keys.serve_due.swap(true, Ordering::AcqRel) {
            return;
        }
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            let jitter = Duration::from_millis(rand::random_range(0..SERVE_JITTER_MS));
            tokio::time::sleep(wait + jitter).await;
            keys.serve_due.store(false, Ordering::Release);
            let _one = keys.serving.lock().await;
            if !core.serve_waiting_requests(&inst, &keys).await && attempt < SERVE_TRIES {
                core.serve_after(&inst, SERVE_AGAIN, attempt + 1);
            }
        });
    }

    /// New keys wait for this device, or someone turned it down: takes them and opens what
    /// could not be read, or says why it stays closed.
    pub(crate) fn keys_delivered(&self, inst: &str, channel: Id) {
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            let Some(keys) = core.account_keys(&inst) else {
                return;
            };
            Self::forget_state(&keys, channel);
            if let Err(err) = core.channel_state(&inst, &keys, channel, 0).await {
                tracing::warn!("could not fetch the keys of channel {channel}: {err}");
                return;
            }
            // Its threads are sealed with them too.
            let open: Vec<Id> = core.store().instance(&inst).map_or_else(Vec::new, |s| {
                let threads = s.threads_of(channel).map(|t| t.channel.id);
                std::iter::once(channel)
                    .chain(threads)
                    .filter(|c| s.window(*c).is_some())
                    .collect()
            });
            for channel in open {
                let _ = core
                    .load_history(&inst, channel, HistoryAnchor::Latest)
                    .await;
            }
            core.search_again(&inst, &keys, Some(channel));
        });
    }

    /// The channel moved to another key.
    pub(crate) fn key_epoch_changed(&self, inst: &str, channel: Id) {
        if let Some(keys) = self.account_keys(inst) {
            Self::forget_state(&keys, channel);
        }
    }

    /// Serves the devices waiting for keys, as far as this one can. Whether all went well.
    async fn serve_waiting_requests(&self, inst: &str, keys: &Arc<AccountKeys>) -> bool {
        let Ok(rest) = self.rest(inst) else {
            return true;
        };
        let requests = match rest.waiting_key_requests().await {
            Ok(requests) => requests,
            Err(err) => {
                tracing::debug!("could not list who waits for keys: {err}");
                return false;
            }
        };
        // Answered or turned down by someone else meanwhile.
        keys.channels
            .lock_any()
            .waiting
            .retain(|w| requests.iter().any(|r| r.same_device(w)));
        let mut all = true;
        for request in requests {
            if let Err(err) = self.serve_request(inst, keys, &request).await {
                tracing::warn!("could not hand over keys: {err}");
                all = false;
            }
        }
        all
    }

    /// Answers a request the way the channel's rules say, if this device can.
    async fn serve_request(
        &self,
        inst: &str,
        keys: &AccountKeys,
        request: &KeyRequest,
    ) -> Result<()> {
        let channel = request.channel_id;
        // A bot never asks: it reads what somebody let it, from then on.
        if request.device == keys.identity.device_id() || self.is_bot(inst, request.user_id) {
            return Ok(());
        }
        let (mine, hidden) = {
            let ring = keys.ring.lock_any();
            let hidden = ring.pins.hidden_history.contains(&channel);
            (ring.epochs(channel), hidden)
        };
        if mine.is_empty() {
            // Said in the log, so a request that waits forever shows why (#95).
            tracing::debug!(
                "a device asks for keys of channel {channel}, but this device holds none of them"
            );
            return Ok(());
        }
        // Nothing it lacks is here. Where the past is hidden it gets a new key instead.
        let useful = mine.iter().any(|e| !request.held.contains(e));
        if !useful && !hidden {
            return Ok(());
        }
        let state = self.channel_state(inst, keys, channel, 0).await?;
        if state.policy.handover == KeyHandover::Approved {
            let can_approve = self.store().instance(inst).is_some_and(|s| {
                s.space_of(channel)
                    .is_some_and(|space| view::can_in_space(s, space, Permissions::MANAGE_SPACE))
            });
            if !can_approve {
                return Ok(());
            }
            let (new, waiting) = {
                let mut cache = keys.channels.lock_any();
                let known = cache.waiting.iter().any(|w| w.same_device(request));
                cache.waiting.retain(|w| !w.same_device(request));
                cache.waiting.push(request.clone());
                (!known, cache.waiting.len())
            };
            self.changed(inst, [Changed::Channel(channel)]);
            if new {
                self.emit(CoreEvent::Info(format!(
                    "Waiting for you to share keys ({waiting}): Server settings, Encryption"
                )));
            }
            return Ok(());
        }
        if !state.policy.new_members_read_history {
            // Two answers would make two new keys, so look again whether someone was quicker.
            let waiting = self.rest(inst)?.waiting_key_requests().await?;
            if !waiting.iter().any(|w| w.same_device(request)) {
                return Ok(());
            }
        }
        self.hand_over(inst, keys, request, state).await
    }

    /// Gives a device what the channel's rules allow. Where the past stays hidden, that is a new
    /// key and nothing older.
    async fn hand_over(
        &self,
        inst: &str,
        keys: &AccountKeys,
        request: &KeyRequest,
        state: ChannelState,
    ) -> Result<()> {
        let channel = request.channel_id;
        if self.is_bot(inst, request.user_id) {
            return Err(CoreError::Refused(
                "A bot is let in from the server's settings, Bots".into(),
            ));
        }
        if !state.policy.new_members_read_history {
            // A new key needs Send Messages or Manage Server; without them the server refuses
            // it, so someone else who has them answers instead.
            let may_start = self.store().instance(inst).is_some_and(|s| {
                view::can(s, channel, Permissions::SEND_MESSAGES)
                    || view::can_restart_channel_key(s, channel)
            });
            if !may_start {
                tracing::debug!(
                    "a device asks for keys of channel {channel}; I may not start a new one"
                );
                return Ok(());
            }
            return self
                .start_epoch(inst, keys, channel, state, Change::Device(request))
                .await
                .map(drop);
        }
        self.fetch_devices(inst, keys, &[request.user_id], 0)
            .await?;
        let device = keys
            .directory
            .lock_any()
            .live_devices(request.user_id)
            .into_iter()
            .find(|d| d.device_id == request.device);
        let Some(device) = device else {
            return Ok(());
        };
        let held: Vec<(u32, Zeroizing<[u8; 32]>)> = {
            let ring = keys.ring.lock_any();
            ring.epochs(channel)
                .into_iter()
                .filter(|epoch| !request.held.contains(epoch))
                .filter_map(|epoch| Some((epoch, ring.get(channel, epoch)?)))
                .collect()
        };
        let mut sealed = Vec::with_capacity(held.len());
        for (epoch, key) in held {
            sealed.push(
                e2ee::seal_channel_key(
                    &keys.identity,
                    keys.me,
                    channel,
                    epoch,
                    &key,
                    request.user_id,
                    &device,
                )
                .map_err(locked)?,
            );
        }
        for chunk in sealed.chunks(MAX_CHANNEL_KEYS) {
            self.rest(inst)?
                .deliver_channel_keys(channel, chunk.to_vec())
                .await?;
        }
        Ok(())
    }

    /// Starts a new key for a channel whose current one no online device holds (#95): everyone
    /// can write again; messages under the old key stay unreadable on devices that never had it.
    /// Only for the server's owner and those with Manage Server.
    pub async fn restart_channel_key(&self, inst: &str, channel: Id) -> Result<()> {
        let channel = self.ruling_channel(inst, channel);
        let allowed = self
            .store()
            .instance(inst)
            .is_some_and(|s| view::can_restart_channel_key(s, channel));
        if !allowed {
            return Err(CoreError::Refused(
                "Only the owner or someone with Manage Server can start a new key".into(),
            ));
        }
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let state = self.channel_state(inst, &keys, channel, 0).await?;
        // Keys newer than the server's: it was restored from a backup (or claims so). Someone
        // who may start a key asked for one, so the channel is not stuck behind the check.
        let forgotten = keys.ring.lock_any().forget_after(channel, state.current);
        if forgotten > 0 {
            tracing::warn!(
                "channel {channel}: forgot {forgotten} keys newer than the server's to start anew"
            );
        }
        self.start_epoch(inst, &keys, channel, state, Change::None)
            .await?;
        self.changed(inst, [Changed::Channel(channel)]);
        Ok(())
    }

    /// Those waiting for someone to approve them, in channels of this instance.
    pub fn key_requests(&self, inst: &str) -> Vec<KeyRequest> {
        // Called while drawing, with the store locked: account_keys would lock it again.
        let keys = self.inner.accounts.lock_any().get(inst).cloned();
        keys.map_or_else(Vec::new, |keys| keys.channels.lock_any().waiting.clone())
    }

    /// Hands the keys over by hand: the only way in for an approved channel.
    pub async fn approve_key_request(&self, inst: &str, request: &KeyRequest) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let state = self
            .channel_state(inst, &keys, request.channel_id, 0)
            .await?;
        self.hand_over(inst, &keys, request, state).await?;
        keys.channels
            .lock_any()
            .waiting
            .retain(|r| !r.same_device(request));
        self.changed(inst, [Changed::Channel(request.channel_id)]);
        Ok(())
    }

    /// Turns a request down: the person is told, and it shows again only if they ask again.
    pub async fn decline_key_request(&self, inst: &str, request: &KeyRequest) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        // An older server can't tell them; it is only put away here then.
        if self.has_key_safety(inst) {
            let decline = DeclineKeyRequest {
                user_id: request.user_id,
                device: request.device.clone(),
            };
            self.rest(inst)?
                .decline_key_request(request.channel_id, &decline)
                .await?;
        }
        keys.channels
            .lock_any()
            .waiting
            .retain(|r| !r.same_device(request));
        self.changed(inst, [Changed::Channel(request.channel_id)]);
        Ok(())
    }

    pub async fn space_key_policy(&self, inst: &str, space: Id) -> Result<KeyPolicy> {
        Ok(self.rest(inst)?.space_key_policy(space).await?)
    }

    pub async fn set_space_key_policy(
        &self,
        inst: &str,
        space: Id,
        policy: KeyPolicy,
    ) -> Result<()> {
        self.rest(inst)?.set_space_key_policy(space, policy).await?;
        if let Some(keys) = self.account_keys(inst) {
            let channels: Vec<Id> = self.store().instance(inst).map_or_else(Vec::new, |s| {
                s.spaces
                    .get(&space)
                    .map_or_else(Vec::new, |state| state.channels.keys().copied().collect())
            });
            let mut ring = keys.ring.lock_any();
            for channel in channels {
                ring.unpin_policy(channel);
            }
        }
        Ok(())
    }

    /// The messages I saved on `inst`, the latest saved first.
    pub fn saved_messages(&self, inst: &str) -> Vec<SavedMessage> {
        let Some(keys) = self.account_keys(inst) else {
            return Vec::new();
        };
        let ring = keys.ring.lock_any();
        ring.pins.saved.iter().rev().cloned().collect()
    }

    pub fn is_saved(&self, inst: &str, message: Id) -> bool {
        self.account_keys(inst).is_some_and(|keys| {
            let ring = keys.ring.lock_any();
            ring.pins.saved.iter().any(|s| s.message == message)
        })
    }

    /// Saves a message (sealed, on this device), or with `None` forgets `message`. False when
    /// this instance keeps nothing sealed here (not signed in).
    pub fn set_saved(&self, inst: &str, message: Id, saved: Option<SavedMessage>) -> bool {
        let Some(keys) = self.account_keys(inst) else {
            return false;
        };
        let mut ring = keys.ring.lock_any();
        ring.pins.saved.retain(|s| s.message != message);
        if let Some(saved) = saved {
            ring.pins.saved.push(saved);
            let extra = ring.pins.saved.len().saturating_sub(MAX_SAVED);
            ring.pins.saved.drain(..extra);
        }
        ring.save();
        true
    }

    /// What was being written in a conversation.
    pub fn draft(&self, inst: &str, channel: Id) -> Option<String> {
        let keys = self.account_keys(inst)?;
        let ring = keys.ring.lock_any();
        ring.pins.drafts.get(&channel).cloned()
    }

    /// Keeps what is being written, sealed; an empty text forgets it.
    pub fn set_draft(&self, inst: &str, channel: Id, text: &str) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let mut ring = keys.ring.lock_any();
        let changed = if text.trim().is_empty() {
            ring.pins.drafts.remove(&channel).is_some()
        } else if ring.pins.drafts.get(&channel).map(String::as_str) == Some(text) {
            false
        } else {
            ring.pins.drafts.insert(channel, text.to_owned());
            true
        };
        if changed {
            ring.save();
        }
    }

    /// Keeps what has not been sent yet, sealed, for the next start.
    pub fn save_outbox(&self) {
        for inst in self.instance_ids() {
            self.save_unsent(&inst);
        }
    }

    /// [`Core::save_outbox`] for one account. Writes only when something changed.
    pub(crate) fn save_unsent(&self, inst: &str) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        if !keys.unsent_loaded.load(Ordering::Acquire) {
            return;
        }
        let unsent: Vec<Unsent> = self.store().instance(inst).map_or_else(Vec::new, |s| {
            s.unsent().into_iter().map(Unsent::of).collect()
        });
        let mut ring = keys.ring.lock_any();
        if ring.pins.unsent != unsent {
            ring.pins.unsent = unsent;
            ring.save();
        }
    }

    /// Brings back what had not gone out when Hermes closed, and sends whatever waits: also what
    /// was written before the account signed in again.
    pub(crate) fn resend_outbox(&self, inst: &str) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        if !keys.unsent_loaded.load(Ordering::Acquire) {
            let kept = {
                let mut ring = keys.ring.lock_any();
                let mut kept = ring.pins.unsent.clone();
                for (channel, content, reply_to) in std::mem::take(&mut ring.pins.outbox) {
                    kept.push(Unsent {
                        channel,
                        nonce: crate::core::uuid_v4(),
                        content,
                        reply_to,
                        files: Vec::new(),
                        poll: None,
                        created_at: crate::now_ms(),
                        failed: None,
                    });
                }
                kept
            };
            self.bring_back(inst, kept.into_iter().map(|u| |id| u.pending(id)));
            keys.unsent_loaded.store(true, Ordering::Release);
            self.save_unsent(inst);
        }
        self.queue_unsent(inst);
    }

    /// My note on someone.
    pub fn note(&self, inst: &str, user: Id) -> Option<String> {
        let keys = self.account_keys(inst)?;
        let ring = keys.ring.lock_any();
        ring.pins.notes.get(&user).cloned()
    }

    pub fn set_note(&self, inst: &str, user: Id, text: &str) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let mut ring = keys.ring.lock_any();
        if text.trim().is_empty() {
            ring.pins.notes.remove(&user);
        } else {
            ring.pins.notes.insert(user, text.to_owned());
        }
        ring.save();
    }

    /// The name I gave someone, shown only to me.
    pub fn local_name(&self, inst: &str, user: Id) -> Option<String> {
        let keys = self.account_keys(inst)?;
        let ring = keys.ring.lock_any();
        ring.pins.local_names.get(&user).cloned()
    }

    pub fn set_local_name(&self, inst: &str, user: Id, name: &str) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        {
            let mut ring = keys.ring.lock_any();
            if name.trim().is_empty() {
                ring.pins.local_names.remove(&user);
            } else {
                ring.pins.local_names.insert(user, name.trim().to_owned());
            }
            ring.save();
        }
        self.load_local_names(inst);
    }

    /// Brings the names I gave people into the store.
    pub(crate) fn load_local_names(&self, inst: &str) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let names: HashMap<Id, String> = keys
            .ring
            .lock_any()
            .pins
            .local_names
            .iter()
            .map(|(id, name)| (*id, name.clone()))
            .collect();
        self.with_store(inst, |s| s.local_names = names);
        self.changed(inst, [Changed::Users]);
    }

    pub async fn channel_key_policy(&self, inst: &str, channel: Id) -> Result<KeyPolicyOverride> {
        Ok(self.rest(inst)?.channel_key_policy(channel).await?)
    }

    pub async fn set_channel_key_policy(
        &self,
        inst: &str,
        channel: Id,
        policy: KeyPolicyOverride,
    ) -> Result<()> {
        self.rest(inst)?
            .set_channel_key_policy(channel, policy)
            .await?;
        if let Some(keys) = self.account_keys(inst) {
            keys.ring.lock_any().unpin_policy(channel);
        }
        Ok(())
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    fn ring() -> KeyRing {
        KeyRing::load(None, Zeroizing::new([7; 32])).unwrap()
    }

    #[test]
    fn a_stricter_rule_stays_until_i_change_it() {
        let mut ring = ring();
        let strict = KeyPolicy {
            handover: KeyHandover::Approved,
            new_members_read_history: false,
        };
        let mut seen = strict;
        assert!(!ring.pin_policy(Id(1), &mut seen));
        let mut looser = KeyPolicy {
            handover: KeyHandover::Automatic,
            new_members_read_history: true,
        };
        assert!(ring.pin_policy(Id(1), &mut looser));
        assert_eq!(looser.handover, KeyHandover::Approved);
        assert!(!looser.new_members_read_history);
        ring.unpin_policy(Id(1));
        let mut looser = KeyPolicy {
            handover: KeyHandover::Automatic,
            new_members_read_history: true,
        };
        assert!(!ring.pin_policy(Id(1), &mut looser));
    }

    #[test]
    fn a_key_held_is_never_replaced() {
        let mut ring = ring();
        ring.insert(Id(1), 1, Zeroizing::new([1; 32]));
        ring.insert(Id(1), 1, Zeroizing::new([2; 32]));
        assert_eq!(*ring.get(Id(1), 1).unwrap(), [1; 32]);
        assert_eq!(ring.newest_epoch(Id(1)), 1);
    }

    #[test]
    fn the_first_sealed_message_only_moves_back() {
        let mut ring = ring();
        ring.note_sealed(Id(1), Id(50));
        ring.note_sealed(Id(1), Id(60));
        assert_eq!(ring.sealed_since(Id(1)), Some(Id(50)));
        ring.note_sealed(Id(1), Id(40));
        assert_eq!(ring.sealed_since(Id(1)), Some(Id(40)));
    }
}
