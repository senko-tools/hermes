//! End-to-end encryption in the client's flow (docs/e2ee.md; the cryptography is in [`crate::e2ee`]):
//! this device's keys, everyone's public keys, and sealing and opening messages and files.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use hermes_proto::e2ee::{DeviceKeys, MessageLock, SealedFile, SealedThumb};
use hermes_proto::id::Id;
use hermes_proto::models::{Attachment, ChannelKind, Message, MessageKind};

use crate::core::{Core, CoreError, CoreEvent, InstanceId, Result, content_type, now_ms};
use crate::e2ee::{self, Directory, E2eeError, Identity, Inner, InnerAttachment};
use crate::picture_cache::Form;
use crate::store::Changed;
use crate::sync::LockAny;
use crate::tokens::TokenStore;

/// A secret kept in `slot`, or `None` if there is none to keep yet. An unreadable credential store
/// is an error on a device that has had keys here: making new ones would lose the old for good.
/// On one that never had any, this system simply has no store, and the file takes over.
fn kept_secret(
    tokens: &TokenStore,
    inst: &str,
    slot: &str,
    had_keys: bool,
) -> std::result::Result<Option<String>, String> {
    match tokens.read(inst, slot) {
        Err(_) if !had_keys => Ok(None),
        kept => kept,
    }
}

/// Devices asked for longer ago than this are asked for again before sending to them. Changes are
/// announced too, so this only matters for an announcement that got lost.
pub(crate) const DEVICES_MAX_AGE_MS: i64 = 60_000;
/// What an encrypted file is called on the server, which never learns the real name.
const STORED_NAME: &str = "encrypted.bin";

pub const NOT_FOR_THIS_DEVICE: &str = "Encrypted before this device was signed in, so it cannot \
     be read here yet: Settings, Privacy can bring your keys from another device or your \
     recovery key.";
/// The reason on encrypted messages while this device's keys can't be opened (a locked keyring).
pub const KEYS_LOCKED: &str =
    "This device's keys can't be opened right now: unlock your keyring and restart Hermes.";
pub const TAMPERED: &str = "This encrypted message could not be verified, so it is not shown.";
/// How soon someone's devices are asked for again when a message names an unknown one.
const UNKNOWN_DEVICE_RETRY_MS: i64 = 5_000;
pub const UNSEALED: &str = "This message was not encrypted although this conversation is, so it may not be from who it says. It is not shown.";
const REPLAYED: &str =
    "This encrypted message does not match where the server put it, so it is not shown.";

/// This account's keys on one instance.
pub(crate) struct AccountKeys {
    pub(crate) me: Id,
    pub(crate) identity: Identity,
    pub(crate) directory: Mutex<Directory>,
    /// The keys of encrypted server channels.
    pub(crate) ring: Mutex<crate::channel_keys::KeyRing>,
    pub(crate) channels: Mutex<crate::channel_keys::ChannelKeyCache>,
    /// The words of the encrypted messages, for searching.
    pub(crate) index: Arc<Mutex<crate::search_index::SearchIndex>>,
    /// A round of serving key requests is due; those that come meanwhile are part of it.
    pub(crate) serve_due: AtomicBool,
    /// One round at a time.
    pub(crate) serving: tokio::sync::Mutex<()>,
    /// What had not gone out when Hermes closed is back in the store; before that the kept list
    /// must not be replaced.
    pub(crate) unsent_loaded: AtomicBool,
}

impl AccountKeys {
    /// The keys of someone's device, if known. This device knows itself, also while the server
    /// does not list it yet: right after signing up, before it was published.
    /// Whether I knew this device before, or have been told about it: not one that just appeared.
    pub(crate) fn is_familiar(&self, user: Id, device: &str) -> bool {
        (user == self.me
            && (device == self.identity.device_id() || self.ring.lock_any().holds_device(device)))
            || self.directory.lock_any().is_familiar(user, device)
    }

    pub(crate) fn known_device(&self, user: Id, device: &str) -> Option<DeviceKeys> {
        if user == self.me && device == self.identity.device_id() {
            return Some(self.identity.public(user));
        }
        self.directory.lock_any().device(user, device).cloned()
    }
}

/// The keys of each instance's account, from its first `ready` on.
pub(crate) type Accounts = Mutex<HashMap<InstanceId, Arc<AccountKeys>>>;

/// What the encryption of a conversation shows to the people in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationKeys {
    /// Compare this with the others over another channel.
    pub safety_number: String,
    /// `(user, device IDs)` of everyone in it.
    pub devices: Vec<(Id, Vec<String>)>,
}

fn safe_file_name(inst: &str) -> String {
    inst.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

impl Core {
    fn secret_slot(me: Id) -> String {
        format!("e2ee-device-{me}")
    }

    /// This account's keys on `inst`, made on first use. `None` until signed in.
    pub(crate) fn account_keys(&self, inst: &str) -> Option<Arc<AccountKeys>> {
        let me = self.store().instance(inst).and_then(|s| s.me_id())?;
        let mut accounts = self.inner.accounts.lock_any();
        if let Some(keys) = accounts.get(inst)
            && keys.me == me
        {
            return Some(keys.clone());
        }
        let slot = Self::secret_slot(me);
        let tokens = self.tokens();
        let had_keys = self.paths().is_some_and(|paths| {
            let dir = paths.dir.join("e2ee");
            let name = safe_file_name(inst);
            dir.join(format!("{name}-{me}.json")).exists()
                || dir.join(format!("{name}-{me}-channels.bin")).exists()
        });
        let unreadable = |err: &dyn std::fmt::Display| {
            static TOLD: AtomicBool = AtomicBool::new(false);
            if !TOLD.swap(true, Ordering::Relaxed) {
                tracing::error!("the encryption keys cannot be read: {err}");
                self.emit(CoreEvent::Error(format!(
                    "Your encryption keys cannot be read right now ({err}). Unlock your \
                     credential store and restart Hermes; nothing has been changed."
                )));
            }
        };
        let keep = |slot: &str| match kept_secret(tokens, inst, slot, had_keys) {
            Ok(secret) => Some(secret),
            Err(err) => {
                unreadable(&err);
                None
            }
        };
        // A key that cannot be saved lives only until Hermes closes: say so, once.
        let not_saved = |what: &str, err: &dyn std::fmt::Display| {
            tracing::error!("could not keep this device's {what}: {err}");
            static TOLD: AtomicBool = AtomicBool::new(false);
            if !TOLD.swap(true, Ordering::Relaxed) {
                self.emit(CoreEvent::Error(format!(
                    "This device's encryption keys could not be saved ({err}). Messages may not \
                     be readable here after Hermes restarts; check your credential store."
                )));
            }
        };
        // Keys that were here and are gone from the credential store (cleared, or a new user
        // profile) while their files stay: new keys are made, and the old files can't be opened.
        let mut missing = false;
        let identity = keep(&slot)?;
        missing |= had_keys && identity.is_none();
        let identity = identity.and_then(|secret| Identity::from_secret(&secret));
        let identity = identity.unwrap_or_else(|| {
            let identity = Identity::generate();
            if let Err(err) = tokens.set(inst, &slot, &identity.to_secret()) {
                not_saved("encryption key", &err);
            }
            identity
        });
        let path = self.paths().map(|paths| {
            paths
                .dir
                .join("e2ee")
                .join(format!("{}-{me}.json", safe_file_name(inst)))
        });
        let ring_slot = format!("e2ee-ring-{me}");
        let wrap = keep(&ring_slot)?;
        missing |= had_keys && wrap.is_none();
        let wrap = wrap
            .and_then(|secret| e2ee::decode_key(&secret).ok())
            .unwrap_or_else(|| {
                let wrap = e2ee::new_channel_key();
                if let Err(err) = tokens.set(inst, &ring_slot, &e2ee::encode_key(&wrap)) {
                    not_saved("channel key ring", &err);
                }
                wrap
            });
        let ring_path = self.paths().map(|paths| {
            paths
                .dir
                .join("e2ee")
                .join(format!("{}-{me}-channels.bin", safe_file_name(inst)))
        });
        let index_slot = format!("e2ee-index-{me}");
        let index_key = keep(&index_slot)?
            .and_then(|secret| e2ee::decode_key(&secret).ok())
            .unwrap_or_else(|| {
                let key = e2ee::new_channel_key();
                if let Err(err) = tokens.set(inst, &index_slot, &e2ee::encode_key(&key)) {
                    not_saved("search index key", &err);
                }
                key
            });
        let index_path = self.paths().map(|paths| {
            paths
                .dir
                .join("e2ee")
                .join(format!("{}-{me}-search.bin", safe_file_name(inst)))
        });
        let directory = Directory::load_sealed(path, wrap.clone());
        let ring = match crate::channel_keys::KeyRing::load(ring_path, wrap) {
            Ok(ring) => ring,
            Err(err) => {
                unreadable(&err);
                return None;
            }
        };
        if missing {
            self.emit(CoreEvent::Error(
                "This device's encryption keys are gone from the credential store, so new ones \
                 were made. Older encrypted messages can't be read here; the people you write to \
                 see a new device."
                    .to_owned(),
            ));
        } else if directory.damaged() || ring.damaged() {
            self.emit(CoreEvent::Error(
                "A file holding this device's encryption records was damaged and has been set \
                 aside. Compare numbers with the people you write to."
                    .to_owned(),
            ));
        }
        if crate::tokens::take_damaged_warning() {
            self.emit(CoreEvent::Error(
                "The file with your sign-ins was damaged and has been set aside. Other accounts \
                 may have to sign in again."
                    .to_owned(),
            ));
        }
        if crate::tokens::take_fallback_warning() {
            self.emit(CoreEvent::Error(
                "No credential store is available, so your keys are kept in a file on this device."
                    .to_owned(),
            ));
        }
        let keys = Arc::new(AccountKeys {
            me,
            identity,
            directory: Mutex::new(directory),
            ring: Mutex::new(ring),
            channels: Mutex::default(),
            index: Arc::new(Mutex::new(crate::search_index::SearchIndex::new(
                index_path, index_key,
            ))),
            serve_due: AtomicBool::new(false),
            serving: tokio::sync::Mutex::default(),
            unsent_loaded: AtomicBool::new(false),
        });
        accounts.insert(inst.to_owned(), keys.clone());
        Some(keys)
    }

    /// After `ready`: publishes this device's public keys.
    pub(crate) fn publish_device(&self, inst: &str) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            let request = keys.identity.registration(keys.me);
            let mut attempt = 0;
            // Until it worked: nobody can write to this device before.
            while let Err(err) = rest.register_device(&request).await {
                attempt += 1;
                tracing::warn!("could not publish this device's encryption keys: {err}");
                // The connection may just have gone again; that is no news.
                if attempt == 3 || !err.is_temporary() {
                    core.emit(CoreEvent::Error(
                        "This device's encryption keys could not be published; others may not be \
                         able to write to it yet."
                            .to_owned(),
                    ));
                }
                let current = core
                    .rest(&inst)
                    .ok()
                    .and_then(|r| r.token().map(str::to_owned));
                if !err.is_temporary() || current.as_deref() != rest.token() {
                    break;
                }
                let (first, cap) = (
                    std::time::Duration::from_secs(2),
                    std::time::Duration::from_secs(120),
                );
                tokio::time::sleep(crate::retry::backoff(attempt, first, cap, 0.2)).await;
            }
            core.say_clock(&inst, &rest);
            // My own other devices get a copy of what I send.
            let _ = core.fetch_devices(&inst, &keys, &[keys.me], 0).await;
            core.request_all_keys(&inst, &keys).await;
            core.key_requested(&inst);
            core.catch_up_backup(&inst).await;
            core.catch_up_key_links(&inst).await;
            core.start_index_sync(&inst, &keys);
        });
    }

    /// The time to write into what is encrypted ([`crate::rest::Rest::now_ms`]).
    pub(crate) fn server_now(&self, inst: &str) -> i64 {
        self.rest(inst)
            .map_or_else(|_| now_ms(), |rest| rest.now_ms())
    }

    /// Tells that this computer's clock or the server's is wrong, once per run.
    fn say_clock(&self, inst: &str, rest: &crate::rest::Rest) {
        static TOLD: AtomicBool = AtomicBool::new(false);
        let Some(off) = rest.clock_off() else {
            return;
        };
        tracing::warn!("the clock of {inst} is {off} ms ahead of this computer's");
        if !TOLD.swap(true, Ordering::Relaxed) {
            let minutes = off.unsigned_abs() / 60_000;
            let far = if minutes < 120 {
                format!("{minutes} minutes")
            } else if minutes < 2880 {
                format!("{} hours", minutes / 60)
            } else {
                format!("{} days", minutes / 1440)
            };
            self.emit(CoreEvent::Info(format!(
                "This computer's clock and the server's are {far} apart. Messages go by the \
                 server's; check the date and time here."
            )));
        }
    }

    /// Someone's devices changed. Pinned here, so a change is noticed even if I never write to them.
    pub(crate) fn devices_changed(&self, inst: &str, user: Id, devices: Vec<DeviceKeys>) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        keys.directory.lock_any().update(user, devices, now_ms());
        self.changed(inst, [Changed::Users]);
    }

    /// Asks the server for the devices of those not asked about for `max_age_ms`.
    pub(crate) async fn fetch_devices(
        &self,
        inst: &str,
        keys: &AccountKeys,
        users: &[Id],
        max_age_ms: i64,
    ) -> Result<()> {
        let now = now_ms();
        let stale: Vec<Id> = {
            let directory = keys.directory.lock_any();
            users
                .iter()
                .copied()
                .filter(|user| {
                    directory
                        .fetched_at(*user)
                        .is_none_or(|at| now - at >= max_age_ms)
                })
                .collect()
        };
        if stale.is_empty() {
            return Ok(());
        }
        let mut found = Vec::new();
        for chunk in stale.chunks(hermes_proto::e2ee::MAX_DEVICE_QUERY) {
            found.extend(self.rest(inst)?.query_devices(chunk).await?);
        }
        let mut directory = keys.directory.lock_any();
        for user in found {
            directory.update(user.user_id, user.devices, now);
        }
        Ok(())
    }

    /// Everyone in a DM or group DM, me included.
    fn recipients(&self, inst: &str, channel: Id, me: Id) -> Vec<Id> {
        let store = self.store();
        let mut users: Vec<Id> = store
            .instance(inst)
            .and_then(|s| s.dms.get(&channel))
            .map(|c| c.recipients.iter().map(|u| u.id).collect())
            .unwrap_or_default();
        if !users.contains(&me) {
            users.push(me);
        }
        users
    }

    /// Whether what is written in this channel is encrypted.
    pub fn channel_is_private(&self, inst: &str, channel: Id) -> bool {
        self.store()
            .instance(inst)
            .and_then(|s| s.channel(channel))
            .is_some_and(|c| matches!(c.kind, ChannelKind::Dm | ChannelKind::GroupDm))
    }

    /// Who to encrypt to in a conversation. An error names who cannot be written to safely yet: no
    /// message goes out in a form they cannot read, and none goes out in clear.
    async fn devices_for(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
    ) -> Result<Vec<DeviceKeys>> {
        let users = self.recipients(inst, channel, keys.me);
        self.fetch_devices(inst, keys, &users, DEVICES_MAX_AGE_MS)
            .await?;
        // Only keys of a bot that its owner stands for.
        let owners: Vec<(Id, Id)> = {
            let store = self.store();
            let known = |u: &Id| {
                let user = store.instance(inst)?.users.get(u)?;
                Some((user.id, user.bot?))
            };
            users.iter().filter_map(known).collect()
        };
        let mut bots = HashMap::new();
        for (bot, owner) in owners {
            bots.insert(bot, self.bot_devices(inst, keys, bot, owner).await?);
        }
        let mut devices = vec![keys.identity.public(keys.me)];
        let directory = keys.directory.lock_any();
        for user in users {
            let live = match bots.get(&user) {
                Some(devices) => devices.clone(),
                None => directory.live_devices(user),
            };
            if directory.is_verified(user) && directory.unseen(user) > 0 {
                let name = self
                    .store()
                    .instance(inst)
                    .map_or_else(|| user.to_string(), |s| s.display_name(None, user));
                return Err(CoreError::Encryption(format!(
                    "{name} has a new device. Compare numbers or press OK on the notice before \
                     sending."
                )));
            }
            if live.is_empty() && user != keys.me {
                let name = self
                    .store()
                    .instance(inst)
                    .map_or_else(|| user.to_string(), |s| s.display_name(None, user));
                return Err(CoreError::Encryption(format!(
                    "{name} has not opened a version of Hermes with encryption yet, so this cannot \
                     be sent safely"
                )));
            }
            for device in live {
                if !devices.iter().any(|d| d.device_id == device.device_id) {
                    devices.push(device);
                }
            }
        }
        Ok(devices)
    }

    /// Seals what is about to be sent.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn seal(
        &self,
        inst: &str,
        channel: Id,
        content: &str,
        attachments: &[Attachment],
        reply_to: Option<Id>,
        edits: Option<Id>,
        poll_options: Vec<String>,
    ) -> Result<hermes_proto::e2ee::Envelope> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let reply_excerpt = reply_to.and_then(|id| {
            let store = self.store();
            let window = store.instance(inst)?.window(channel)?;
            let message = window.messages.iter().find(|m| m.id == id)?;
            Some(message.content.chars().take(100).collect())
        });
        let inner = Inner {
            content: content.to_owned(),
            attachments: attachments.iter().filter_map(inner_attachment).collect(),
            reply_to,
            reply_excerpt,
            sent_at: Some(self.server_now(inst)),
            edits,
            poll_options,
            controls: Vec::new(),
        };
        let sealed = if self.channel_is_private(inst, channel) {
            let devices = self.devices_for(inst, &keys, channel).await?;
            e2ee::seal_message(&keys.identity, keys.me, channel, &devices, &inner)
        } else {
            let keys_of = self.ruling_channel(inst, channel);
            let (epoch, key) = self.key_for_sending(inst, &keys, keys_of).await?;
            e2ee::seal_channel_message(&keys.identity, keys.me, channel, epoch, &key, &inner)
        };
        sealed.map_err(|err| CoreError::Encryption(format!("Could not encrypt: {err}")))
    }

    /// A plain message after the first sealed one of its conversation did not come from a client
    /// that encrypts, and all of them do: the server can write anything in clear under any name.
    fn check_plain(&self, inst: &str, message: &mut Message) {
        if message.deleted || message.kind != MessageKind::Default {
            return;
        }
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let since = keys.ring.lock_any().sealed_since(message.channel_id);
        if since.is_some_and(|first| message.id > first) {
            refuse(message, MessageLock::Unsealed, UNSEALED);
        }
    }

    /// Opens a message from the server in place: `content` and the attachments become what the
    /// author wrote, or say why it cannot be shown. The server's copy is dropped either way.
    pub async fn open_message(&self, inst: &str, message: &mut Message) {
        let Some(envelope) = message.e2ee.take() else {
            // Opened before, when it is not plain any more.
            if message.lock == MessageLock::Plain {
                self.check_plain(inst, message);
                if message.webhook
                    && message.lock == MessageLock::Plain
                    && let Some(keys) = self.account_keys(inst)
                {
                    self.index_message(&keys, message);
                }
            }
            return;
        };
        // Someone's device sealed it: no webhook can.
        message.webhook = false;
        let Some(keys) = self.account_keys(inst) else {
            // Signed in but no keys: the credential store could not be read.
            refuse(message, MessageLock::NotForThisDevice, KEYS_LOCKED);
            return;
        };
        let author = message.author.id;
        let sender = match keys.known_device(author, &envelope.device) {
            Some(sender) => Some(sender),
            None => {
                // A page of messages from a device nobody lists asks only once.
                let asked = keys.directory.lock_any().fetched_at(author);
                let recently = asked.is_some_and(|at| now_ms() - at < UNKNOWN_DEVICE_RETRY_MS);
                if !recently && let Err(err) = self.fetch_devices(inst, &keys, &[author], 0).await {
                    tracing::warn!("could not ask for {author}'s encryption keys: {err}");
                }
                keys.known_device(author, &envelope.device)
            }
        };
        let Some(sender) = sender else {
            refuse(message, MessageLock::Tampered, TAMPERED);
            return;
        };
        // What a device signs after it was removed does not count.
        let written = message
            .edited_at
            .unwrap_or(message.id.timestamp_ms() as i64);
        if keys
            .directory
            .lock_any()
            .revoked_before(author, &envelope.device, written)
        {
            refuse(message, MessageLock::Tampered, TAMPERED);
            return;
        }
        let opened = match envelope.epoch {
            Some(epoch) => {
                let keys_of = self.ruling_channel(inst, message.channel_id);
                let key = self.key_for_reading(inst, &keys, keys_of, epoch).await;
                let Some(key) = key else {
                    let why = self.waiting_reason(inst, &keys, keys_of, epoch).await;
                    refuse(message, MessageLock::NotForThisDevice, why);
                    return;
                };
                e2ee::open_channel_message(author, message.channel_id, &sender, &envelope, &key)
            }
            None => {
                let open = |identity: &Identity| {
                    e2ee::open_message_keyed(
                        identity,
                        author,
                        message.channel_id,
                        &sender,
                        &envelope,
                    )
                };
                match open(&keys.identity) {
                    // Sealed for an earlier device of mine, whose key came over to this one.
                    Err(E2eeError::NotForThisDevice) => {
                        let ring = keys.ring.lock_any();
                        let mut opened = Err(E2eeError::NotForThisDevice);
                        for earlier in ring.earlier() {
                            opened = open(earlier);
                            if !matches!(opened, Err(E2eeError::NotForThisDevice)) {
                                break;
                            }
                        }
                        opened
                    }
                    other => other,
                }
            }
        };
        match opened {
            Ok((inner, _)) if e2ee::replayed(&inner, message.id, message.edited_at) => {
                refuse(message, MessageLock::Tampered, REPLAYED);
            }
            Ok((inner, key)) => {
                keys.ring
                    .lock_any()
                    .note_sealed(message.channel_id, message.id);
                apply_inner(message, inner);
                open_reactions(message, &key);
                message.message_key = Some(key.to_string());
                self.index_message(&keys, message);
            }
            Err(E2eeError::NotForThisDevice) => {
                refuse(message, MessageLock::NotForThisDevice, NOT_FOR_THIS_DEVICE);
            }
            Err(err) => {
                tracing::warn!("message {} failed to open: {err}", message.id);
                refuse(message, MessageLock::Tampered, TAMPERED);
            }
        }
    }

    /// Opens a list of messages (history, search results, pins).
    pub async fn open_messages(&self, inst: &str, messages: &mut [Message]) {
        for message in messages {
            self.open_message(inst, message).await;
        }
    }

    /// Uploads a file to attach in `channel`. In a DM it is encrypted first, and the server sees
    /// neither its name nor its type, nor what `info` says of it.
    pub async fn upload_to(
        &self,
        inst: &str,
        channel: Id,
        path: &Path,
        info: FileInfo,
    ) -> Result<Attachment> {
        self.refuse_feed(inst, channel)?;
        // The server's limit, checked before anything is sent.
        let refusal = |size: u64| {
            self.store()
                .instance(inst)
                .and_then(|s| s.upload_refusal(size))
                .map_or(Ok(()), |why| Err(CoreError::Refused(why)))
        };
        if !self.channel_is_encrypted(inst, channel) {
            let size = tokio::fs::metadata(path)
                .await
                .map_err(|e| CoreError::Io(format!("{}: {e}", path.display())))?
                .len();
            refusal(size)?;
            return self.upload_with_info(inst, path, &info).await;
        }
        let size = info.size;
        let poster = info.poster.clone();
        // Sound and video are compressed already: never zstd them, so they are sealed in pieces
        // and play while they download (#7). A file that zstd shrank by a few percent had to be
        // downloaded whole before it could start.
        let streams = {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let kind = crate::core::content_type(name);
            kind.starts_with("video/") || kind.starts_with("audio/")
        };
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| CoreError::Io(format!("{}: {e}", path.display())))?;
        let (sealed, key, nonce, plain_size, compression, preview, chunk_size) =
            tokio::task::spawn_blocking(move || {
                // A video's poster stands as its preview; a picture gets a small copy.
                let preview = match poster.or_else(|| crate::compress::preview(&bytes)) {
                    Some(preview) => Some(e2ee::seal_file(&preview)?),
                    None => None,
                };
                let shrunk = if streams {
                    crate::compress::Shrunk {
                        plain_size: bytes.len() as u64,
                        bytes,
                        compression: None,
                    }
                } else {
                    crate::compress::shrink(bytes)
                };
                // What is not compressed (media nearly always) is sealed in pieces, so it can be
                // played while it downloads.
                let chunk_size = shrunk.compression.is_none().then_some(e2ee::FILE_CHUNK);
                let (sealed, key, nonce) = match chunk_size {
                    Some(chunk) => e2ee::seal_file_chunked(&shrunk.bytes, chunk)?,
                    None => e2ee::seal_file(&shrunk.bytes)?,
                };
                Ok::<_, E2eeError>((
                    sealed,
                    key,
                    nonce,
                    shrunk.plain_size,
                    shrunk.compression,
                    preview,
                    chunk_size,
                ))
            })
            .await
            .map_err(|e| CoreError::Io(e.to_string()))?
            .map_err(|e| CoreError::Io(e.to_string()))?;
        // Sealed, it is a little larger: that is what the server counts.
        refusal(sealed.len() as u64)?;
        let stored = self
            .rest(inst)?
            .upload(STORED_NAME, "application/octet-stream", sealed)
            .await?;
        let thumb = match preview {
            Some((sealed, key, nonce)) => {
                let stored = self
                    .rest(inst)?
                    .upload(STORED_NAME, "application/octet-stream", sealed)
                    .await?;
                Some(SealedThumb {
                    id: stored.id,
                    key,
                    nonce,
                    stored_name: stored.filename,
                })
            }
            None => None,
        };
        let filename = path
            .file_name()
            .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
        Ok(Attachment {
            id: stored.id,
            content_type: content_type(&filename).to_owned(),
            filename,
            size: plain_size,
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
            has_thumb: thumb.is_some(),
            waveform: info.waveform,
            duration_ms: info.duration_ms,
            sealed: Some(SealedFile {
                key,
                nonce,
                stored_name: stored.filename,
                compression,
                thumb,
                chunk_size,
                spoiler: false,
                alt: None,
            }),
        })
    }

    /// The small preview of a picture. Only encrypted ones with a preview of their own, or plain
    /// ones the server made one of.
    pub async fn thumbnail(&self, inst: &str, attachment: &Attachment) -> Result<Vec<u8>> {
        let rest = self.rest(inst)?;
        let Some(thumb) = attachment.sealed.as_ref().and_then(|s| s.thumb.clone()) else {
            let load = async { Ok(rest.thumbnail(attachment.id).await?) };
            return (self.kept_picture(inst, attachment.id, Form::Small, load)).await;
        };
        // Kept as it came: encrypted.
        let load = async { Ok(rest.download(thumb.id, &thumb.stored_name).await?) };
        let bytes = (self.kept_picture(inst, thumb.id, Form::File, load)).await?;
        let id = thumb.id;
        tokio::task::spawn_blocking(move || e2ee::open_file(&bytes, &thumb.key, &thumb.nonce))
            .await
            .map_err(|e| CoreError::Io(e.to_string()))?
            .inspect_err(|_| self.forget_picture(inst, id))
            .map_err(|e| CoreError::Encryption(format!("The file could not be decrypted: {e}")))
    }

    /// An attachment that can be read in parts while it downloads (media plays from it). `None`
    /// when it can only be opened whole: sealed as one block, or compressed.
    pub fn remote_file(
        &self,
        inst: &str,
        attachment: &Attachment,
    ) -> Result<Option<crate::remote_file::RemoteFile>> {
        Ok(crate::remote_file::RemoteFile::new(
            self.rest(inst)?,
            attachment,
        ))
    }

    /// Downloads an attachment, decrypting it if it is encrypted.
    pub async fn download(&self, inst: &str, attachment: &Attachment) -> Result<Vec<u8>> {
        let rest = self.rest(inst)?;
        let Some(sealed) = &attachment.sealed else {
            return Ok(rest.download(attachment.id, &attachment.filename).await?);
        };
        let bytes = rest.download(attachment.id, &sealed.stored_name).await?;
        let (key, nonce) = (sealed.key.clone(), sealed.nonce.clone());
        let (compression, plain_size) = (sealed.compression, attachment.size);
        let chunk_size = sealed.chunk_size;
        tokio::task::spawn_blocking(move || {
            let opened = match chunk_size {
                Some(chunk) => e2ee::open_file_chunked(&bytes, &key, &nonce, chunk, plain_size),
                None => e2ee::open_file(&bytes, &key, &nonce),
            }
            .map_err(|e| e.to_string())?;
            crate::compress::restore(opened, compression, plain_size)
        })
        .await
        .map_err(|e| CoreError::Io(e.to_string()))?
        .map_err(|e| CoreError::Encryption(format!("The file could not be decrypted: {e}")))
    }

    /// The safety number and devices of a conversation, asking the server for the latest.
    pub async fn conversation_keys(&self, inst: &str, channel: Id) -> Result<ConversationKeys> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let users = self.recipients(inst, channel, keys.me);
        self.fetch_devices(inst, &keys, &users, 0).await?;
        Ok(keys_of(&keys, &users))
    }

    /// The people in a conversation who have a device I have not been told about yet.
    pub fn new_devices(&self, inst: &str, channel: Id) -> Vec<Id> {
        let Some(keys) = self.account_keys(inst) else {
            return Vec::new();
        };
        let users = self.recipients(inst, channel, keys.me);
        let (mine, others): (Vec<String>, Vec<Id>) = {
            let directory = keys.directory.lock_any();
            let others = users
                .iter()
                .copied()
                .filter(|user| *user != keys.me && directory.unseen(*user) > 0)
                .collect();
            (directory.unseen_ids(keys.me), others)
        };
        // One of mine whose secret keys are here is no stranger. Without them, I am the one who
        // can tell whether it is mine, whatever another device of mine says of it.
        let stranger = !mine.is_empty() && users.contains(&keys.me) && {
            let ring = keys.ring.lock_any();
            mine.iter()
                .any(|id| id != keys.identity.device_id() && !ring.holds_device(id))
        };
        others
            .into_iter()
            .chain(stranger.then_some(keys.me))
            .collect()
    }

    /// I have been told about the new devices in this conversation.
    pub fn acknowledge_devices(&self, inst: &str, channel: Id) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let users = self.recipients(inst, channel, keys.me);
        let mut directory = keys.directory.lock_any();
        for user in users {
            directory.acknowledge(user);
        }
    }

    /// I was asked about a new device of `user` and take it for theirs.
    pub fn acknowledge_user(&self, inst: &str, user: Id) {
        if let Some(keys) = self.account_keys(inst) {
            keys.directory.lock_any().acknowledge(user);
            self.changed(inst, [Changed::Users]);
        }
    }

    /// Whether I have compared numbers with everyone else in this conversation.
    pub fn conversation_verified(&self, inst: &str, channel: Id) -> bool {
        let Some(keys) = self.account_keys(inst) else {
            return false;
        };
        let users = self.recipients(inst, channel, keys.me);
        let directory = keys.directory.lock_any();
        let mut others = users.into_iter().filter(|user| *user != keys.me).peekable();
        others.peek().is_some() && others.all(|user| directory.is_verified(user))
    }

    /// Remembers that the numbers of this conversation were compared, or forgets it.
    pub fn set_conversation_verified(&self, inst: &str, channel: Id, verified: bool) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let users = self.recipients(inst, channel, keys.me);
        let mut directory = keys.directory.lock_any();
        for user in users.into_iter().filter(|user| *user != keys.me) {
            directory.set_verified(user, verified);
        }
    }

    /// Forgets everything this device keeps for an instance's accounts: its keys, the channels'
    /// keys, the search index and whom it has seen.
    pub(crate) fn wipe_local_keys(&self, inst: &str) {
        let removed = self.inner.accounts.lock_any().remove(inst);
        // Its file is saved on a thread of its own: a write under way would bring it back.
        if let Some(keys) = removed {
            keys.directory.lock_any().flush();
        }
        let Some(paths) = self.paths() else {
            return;
        };
        let dir = paths.dir.join("e2ee");
        let prefix = format!("{}-", safe_file_name(inst));
        let Ok(files) = std::fs::read_dir(&dir) else {
            return;
        };
        let tokens = self.tokens();
        for file in files.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            // `<instance>-<me>...`: an instance whose name goes on after a dash has no number here.
            let number = rest.split(['-', '.']).next().unwrap_or_default();
            let Ok(me) = number.parse::<u64>().map(Id) else {
                continue;
            };
            for slot in [
                Self::secret_slot(me),
                format!("e2ee-ring-{me}"),
                format!("e2ee-index-{me}"),
            ] {
                if let Err(err) = tokens.delete(inst, &slot) {
                    tracing::warn!("could not delete a key of {inst}: {err}");
                }
            }
            self.drop_backup_slots(inst, me);
            if let Err(err) = std::fs::remove_file(file.path()) {
                tracing::warn!("could not delete {name}: {err}");
            }
        }
    }

    /// This device's ID on `inst`.
    pub fn my_device_id(&self, inst: &str) -> Option<String> {
        Some(self.account_keys(inst)?.identity.device_id().to_owned())
    }
}

/// The safety number and devices of these people.
pub(crate) fn keys_of(keys: &AccountKeys, users: &[Id]) -> ConversationKeys {
    let directory = keys.directory.lock_any();
    let all: Vec<(Id, Vec<DeviceKeys>)> = users
        .iter()
        .map(|user| {
            let mut live = directory.live_devices(*user);
            if *user == keys.me {
                let mine = keys.identity.public(keys.me);
                if !live.iter().any(|d| d.device_id == mine.device_id) {
                    live.push(mine);
                }
            }
            (*user, live)
        })
        .collect();
    ConversationKeys {
        safety_number: e2ee::safety_number(&all),
        devices: all
            .into_iter()
            .map(|(user, devices)| (user, devices.into_iter().map(|d| d.device_id).collect()))
            .collect(),
    }
}

/// The longest description of a picture.
pub const ALT_MAX_CHARS: usize = 1000;

/// What the uploader knows of a file beyond its bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileInfo {
    /// Its pixels, if it is a picture or a video.
    pub size: Option<(u32, u32)>,
    /// A video's poster: one of its pictures as a PNG, shown before it loads (#8).
    pub poster: Option<Vec<u8>>,
    /// A sound's loudness, a byte per bar, and how long a sound or video lasts.
    pub waveform: Option<Vec<u8>>,
    pub duration_ms: Option<u64>,
}

fn inner_attachment(attachment: &Attachment) -> Option<InnerAttachment> {
    let sealed = attachment.sealed.as_ref()?;
    Some(InnerAttachment {
        id: attachment.id,
        filename: attachment.filename.clone(),
        content_type: attachment.content_type.clone(),
        size: attachment.size,
        width: attachment.width,
        height: attachment.height,
        waveform: attachment.waveform.clone(),
        duration_ms: attachment.duration_ms,
        key: sealed.key.clone(),
        nonce: sealed.nonce.clone(),
        compression: sealed.compression,
        thumb: sealed.thumb.clone(),
        chunk_size: sealed.chunk_size,
        spoiler: sealed.spoiler,
        alt: sealed.alt.clone(),
    })
}

/// Replaces sealed reactions by their emoji; ones this message's key did not seal are dropped.
fn open_reactions(message: &mut Message, key: &str) {
    message.reactions.retain_mut(|reaction| {
        match e2ee::open_reaction(key, &reaction.emoji) {
            Some(emoji) => {
                reaction.emoji = emoji;
                true
            }
            // From before reactions were sealed.
            None => !reaction.emoji.starts_with(e2ee::REACTION_PREFIX),
        }
    });
}

fn refuse(message: &mut Message, lock: MessageLock, text: &str) {
    message.lock = lock;
    message.content = text.to_owned();
    message.attachments.clear();
    message.poll = None;
    message.controls.clear();
    if let Some(reply) = &mut message.reply_to {
        reply.excerpt.clear();
    }
    message.kind = MessageKind::Default;
}

/// Fills a message in from what its envelope says. Only attachments named inside it stay: the
/// server could add others, but it cannot have made them belong.
fn apply_inner(message: &mut Message, inner: Inner) {
    message.lock = MessageLock::Sealed;
    message.content = inner.content;
    let stored = std::mem::take(&mut message.attachments);
    for attachment in inner.attachments {
        let Some(on_server) = stored.iter().find(|a| a.id == attachment.id) else {
            continue;
        };
        message.attachments.push(Attachment {
            id: attachment.id,
            filename: attachment.filename,
            content_type: attachment.content_type,
            size: attachment.size,
            width: attachment.width,
            height: attachment.height,
            has_thumb: attachment.thumb.is_some(),
            waveform: attachment.waveform,
            duration_ms: attachment.duration_ms,
            sealed: Some(SealedFile {
                key: attachment.key,
                nonce: attachment.nonce,
                stored_name: on_server.filename.clone(),
                compression: attachment.compression,
                thumb: attachment.thumb,
                chunk_size: attachment.chunk_size,
                spoiler: attachment.spoiler,
                // Anyone can write it, so it is as long as it may be.
                alt: (attachment.alt).map(|alt| alt.chars().take(ALT_MAX_CHARS).collect()),
            }),
        });
    }
    // Only the author says what can be voted on.
    message.poll = message.poll.take().filter(|poll| {
        !inner.poll_options.is_empty() && poll.votes.len() == inner.poll_options.len()
    });
    if let Some(poll) = &mut message.poll {
        poll.options = inner.poll_options;
    }
    // Only bots have them, and one that is wrong takes the others with it.
    message.controls = inner.controls;
    if message.author.bot.is_none()
        || hermes_proto::bots::check_controls(&message.controls).is_err()
    {
        message.controls.clear();
    }
    match (&mut message.reply_to, inner.reply_to) {
        (Some(reply), Some(id)) if reply.id == id => {
            reply.excerpt = inner.reply_excerpt.unwrap_or_default();
        }
        // The server pointed it at something the author did not answer.
        (reply @ Some(_), _) => *reply = None,
        _ => {}
    }
}

#[cfg(test)]
mod kept_secret_tests {
    use super::*;

    #[test]
    fn keys_are_never_made_anew_when_the_old_ones_cannot_be_read() {
        let store = TokenStore::Failing;
        assert!(kept_secret(&store, "i", "slot", true).is_err());
        // Nothing to lose yet: a system with no credential store still gets keys.
        assert_eq!(kept_secret(&store, "i", "slot", false), Ok(None));
    }
}
