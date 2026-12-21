//! Keeping an account's keys when a device is lost (docs/e2ee.md, "Keeping your keys"): an
//! optional recovery key, whose sealed backup the server keeps, and links that move the keys
//! from a device I still have. The cryptography is in [`crate::key_transfer`].

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use hermes_proto::ErrorCode;
use hermes_proto::compat::features;
use hermes_proto::e2ee::{KEY_LINK_TTL_MS, KeyLink, KeyLinkStep, StartKeyLink};
use hermes_proto::id::Id;

use crate::core::{Core, CoreError, CoreEvent, InstanceId, Result, now_ms};
use crate::key_transfer::{LinkAgreement, LinkSide, RecoveryKey, keeps_commitment};
use crate::secure::AccountKeys;
use crate::store::{Changed, HistoryAnchor};
use crate::sync::LockAny;

/// How long changes gather before the backup is sealed and sent again.
const BACKUP_AFTER: Duration = Duration::from_secs(5);
/// A backup that failed is tried again after this long, then twice as long, up to the longest.
const BACKUP_RETRY: Duration = Duration::from_secs(30);
const BACKUP_RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// How often another device may be quicker before a backup is left for later.
const BACKUP_RACES: usize = 5;

/// What a backup is sent for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Keeping the one there is up to date.
    Follow,
    /// Turning a recovery key on: there may be none yet.
    SetUp,
    /// Putting it in place of one this device cannot open, on purpose.
    Replace,
}

/// How sending a backup went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backup {
    UpToDate,
    /// There is none to follow: it was turned off on another device.
    Gone,
    /// None of the keys at hand opens it: another device made a new recovery key.
    Locked,
}

/// Where a device link stands, as the person sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkStage {
    /// Asking: no device has answered yet. Answering: another device asks; nothing sent yet.
    Waiting,
    /// Answered: waiting for the other device's next step.
    Working,
    /// Both devices show `number`; the one with the keys sends them once the person says they
    /// match.
    Compare { number: String },
    /// The keys arrived (asking) or went (answering).
    Done,
    /// It ended without keys: why.
    Failed(String),
}

/// A device link of mine, for the front ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyLinkView {
    pub id: Id,
    /// This device asked; otherwise it holds the keys and another device asked.
    pub asking: bool,
    pub stage: LinkStage,
}

struct LinkState {
    link: KeyLink,
    asking: bool,
    /// This side's one-time key, once it has one.
    side: Option<LinkSide>,
    agreement: Option<LinkAgreement>,
    stage: LinkStage,
    started: i64,
}

/// What the recovery features keep while Hermes runs, per instance.
#[derive(Default)]
pub(crate) struct Recovery {
    links: Mutex<HashMap<InstanceId, HashMap<Id, LinkState>>>,
    /// The last backup this device sent, unix ms.
    backed_up: Mutex<HashMap<InstanceId, i64>>,
    /// Since when backups have failed, unix ms.
    failing: Mutex<HashMap<InstanceId, i64>>,
    /// Whether the server keeps a backup of my account, once known.
    on_server: Mutex<HashMap<InstanceId, bool>>,
    /// One change of a backup at a time on this device.
    changing: tokio::sync::Mutex<()>,
    /// Counts the changes waiting for a backup, so only the last of several sends it.
    backup_serial: Mutex<HashMap<InstanceId, u64>>,
}

fn slot(me: Id) -> String {
    format!("e2ee-recovery-{me}")
}

fn encryption(err: impl std::fmt::Display) -> CoreError {
    CoreError::Encryption(err.to_string())
}

impl Core {
    /// Whether `inst`'s server keeps recovery backups and device links.
    pub fn can_recover_keys(&self, inst: &str) -> bool {
        self.store()
            .instance(inst)
            .is_some_and(|s| s.has_feature(features::KEY_RECOVERY))
    }

    fn recovery_key(&self, inst: &str, me: Id) -> Option<RecoveryKey> {
        let text = self.tokens().get(inst, &slot(me))?;
        RecoveryKey::parse(&text)
    }

    /// Whether this device keeps my recovery key here, so my backup follows new keys.
    pub fn recovery_key_on(&self, inst: &str) -> bool {
        let me = self.store().instance(inst).and_then(|s| s.me_id());
        me.is_some_and(|me| self.recovery_key(inst, me).is_some())
    }

    /// When this device last sent my backup, unix ms (this run of Hermes only).
    pub fn backed_up_at(&self, inst: &str) -> Option<i64> {
        self.inner.recovery.backed_up.lock_any().get(inst).copied()
    }

    /// Since when this device could not update my backup, unix ms; `None` while all is well.
    pub fn backup_failing_since(&self, inst: &str) -> Option<i64> {
        self.inner.recovery.failing.lock_any().get(inst).copied()
    }

    /// Whether my account has a backup on the server, whichever device made it. `None` until
    /// the server said.
    pub fn has_key_backup(&self, inst: &str) -> Option<bool> {
        self.inner.recovery.on_server.lock_any().get(inst).copied()
    }

    fn set_on_server(&self, inst: &str, there: bool) {
        self.inner
            .recovery
            .on_server
            .lock_any()
            .insert(inst.to_owned(), there);
        self.changed(inst, [Changed::Me]);
    }

    /// A new recovery key, as shown: nothing is kept until [`Self::turn_on_recovery_key`].
    pub fn new_recovery_key() -> String {
        RecoveryKey::generate().to_text().to_string()
    }

    /// Sends the backup sealed with `text` (from [`Self::new_recovery_key`]) and keeps the key on
    /// this device. A backup there already is taken in first; one this device cannot open is
    /// left alone ([`CoreError::BackupExists`]).
    pub async fn turn_on_recovery_key(&self, inst: &str, text: &str) -> Result<()> {
        self.set_recovery_key(inst, text, Purpose::SetUp).await
    }

    /// Puts a backup of this device's keys in place of one it cannot open: whatever only that
    /// one held is lost. Only after the person said so.
    pub async fn replace_recovery_key(&self, inst: &str, text: &str) -> Result<()> {
        self.set_recovery_key(inst, text, Purpose::Replace).await
    }

    async fn set_recovery_key(&self, inst: &str, text: &str, purpose: Purpose) -> Result<()> {
        let key = RecoveryKey::parse(text).ok_or_else(|| encryption("not a recovery key"))?;
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let _one = self.inner.recovery.changing.lock().await;
        let old = self.recovery_key(inst, keys.me);
        match self
            .send_backup(inst, &keys, &key, old.as_ref(), purpose)
            .await?
        {
            Backup::UpToDate => {}
            Backup::Gone | Backup::Locked => return Err(CoreError::BackupExists),
        }
        self.tokens()
            .set(inst, &slot(keys.me), &key.to_text())
            .map_err(|err| encryption(format!("could not keep the recovery key: {err}")))
    }

    /// Forgets the recovery key here and deletes the backup on the server.
    pub async fn turn_off_recovery_key(&self, inst: &str) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let _one = self.inner.recovery.changing.lock().await;
        self.rest(inst)?.delete_key_backup().await?;
        self.forget_recovery_key(inst, keys.me);
        self.set_on_server(inst, false);
        Ok(())
    }

    fn forget_recovery_key(&self, inst: &str, me: Id) {
        let _ = self.tokens().delete(inst, &slot(me));
        self.inner.recovery.backed_up.lock_any().remove(inst);
        self.inner.recovery.failing.lock_any().remove(inst);
        self.changed(inst, [Changed::Me]);
    }

    /// Opens my backup with `text`, takes its keys and opens what could not be read. Keeps the
    /// key here, so the backup follows this device too. How many keys were new.
    pub async fn restore_with_recovery_key(&self, inst: &str, text: &str) -> Result<usize> {
        let key = RecoveryKey::parse(text).ok_or_else(|| {
            encryption("That is not a whole recovery key: it has 52 letters and digits")
        })?;
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let _one = self.inner.recovery.changing.lock().await;
        let backup = self.rest(inst)?.key_backup().await?;
        self.set_on_server(inst, backup.is_some());
        let backup =
            backup.ok_or_else(|| encryption("There is no backup of your keys on this server"))?;
        let bundle = key
            .open(keys.me, &backup.data)
            .map_err(|_| encryption("That recovery key does not open your backup"))?;
        let new = keys.ring.lock_any().import(&bundle, &keys.identity);
        drop(bundle);
        let _ = self.tokens().set(inst, &slot(keys.me), &key.to_text());
        // This device's own keys join the backup; if that fails now, it is tried again.
        if self
            .send_backup(inst, &keys, &key, None, Purpose::Follow)
            .await
            .is_err()
        {
            self.backup_soon(inst);
        }
        self.reopen_unreadable(inst);
        Ok(new)
    }

    /// Brings the backup on the server and this device's keys together: takes in what the backup
    /// has, then sends everything sealed with `key`, unless nothing would change. `old` may open
    /// it too. The server takes it only if no other device was quicker; then this starts over.
    async fn send_backup(
        &self,
        inst: &str,
        keys: &AccountKeys,
        key: &RecoveryKey,
        old: Option<&RecoveryKey>,
        purpose: Purpose,
    ) -> Result<Backup> {
        let rest = self.rest(inst)?;
        for _ in 0..BACKUP_RACES {
            let kept = rest.key_backup().await?;
            self.set_on_server(inst, kept.is_some());
            let base = kept.as_ref().map_or(0, |b| b.version);
            let mut there = None;
            match &kept {
                None if purpose == Purpose::Follow => return Ok(Backup::Gone),
                Some(kept) if purpose != Purpose::Replace => {
                    let with_key = key.open(keys.me, &kept.data).ok();
                    let current = with_key.is_some();
                    let Some(bundle) =
                        with_key.or_else(|| old.and_then(|old| old.open(keys.me, &kept.data).ok()))
                    else {
                        return Ok(Backup::Locked);
                    };
                    if keys.ring.lock_any().import(&bundle, &keys.identity) > 0 {
                        self.reopen_unreadable(inst);
                    }
                    there = current.then_some((bundle, kept.updated_at));
                }
                _ => {}
            }
            let mine = keys.ring.lock_any().export(&keys.identity, keys.me);
            let sent = match there {
                Some((bundle, at)) if bundle.covers(&mine) => Ok(at),
                _ => rest
                    .put_key_backup(key.seal(&mine).map_err(encryption)?, base)
                    .await
                    .map(|stored| stored.updated_at),
            };
            match sent {
                Ok(at) => {
                    let recovery = &self.inner.recovery;
                    recovery.backed_up.lock_any().insert(inst.to_owned(), at);
                    recovery.failing.lock_any().remove(inst);
                    self.set_on_server(inst, true);
                    return Ok(Backup::UpToDate);
                }
                Err(err) if err.code() == Some(ErrorCode::Conflict) => {}
                Err(err) => return Err(err.into()),
            }
        }
        Err(encryption("your other devices are changing the backup"))
    }

    /// The keys changed: with a recovery key on, the backup follows a few seconds later.
    pub(crate) fn backup_soon(&self, inst: &str) {
        self.backup_after(inst, BACKUP_AFTER, 0);
    }

    fn backup_after(&self, inst: &str, wait: Duration, failures: u32) {
        let serial = {
            let mut serials = self.inner.recovery.backup_serial.lock_any();
            let serial = serials.entry(inst.to_owned()).or_default();
            *serial += 1;
            *serial
        };
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if core.inner.recovery.backup_serial.lock_any().get(&inst) == Some(&serial) {
                core.follow_backup(&inst, failures).await;
            }
        });
    }

    /// Brings the backup up to date if my recovery key is on here, and tries again later if that
    /// fails. A key that is no longer the account's is dropped, never used to write.
    async fn follow_backup(&self, inst: &str, failures: u32) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let _one = self.inner.recovery.changing.lock().await;
        let Some(key) = self.recovery_key(inst, keys.me) else {
            return;
        };
        let dropped = match self
            .send_backup(inst, &keys, &key, None, Purpose::Follow)
            .await
        {
            Ok(Backup::UpToDate) => return,
            Ok(Backup::Gone) => {
                "The backup of your keys is no longer on the server, so your recovery key was \
                 turned off here. Settings, Privacy can set up a new one."
            }
            Ok(Backup::Locked) => {
                "Another of your devices made a new recovery key, so the old one was turned off \
                 here. Enter the new one in Settings, Privacy to keep backing up from this device."
            }
            Err(err) => {
                tracing::warn!("could not update the key backup: {err}");
                self.inner
                    .recovery
                    .failing
                    .lock_any()
                    .entry(inst.to_owned())
                    .or_insert_with(now_ms);
                self.changed(inst, [Changed::Me]);
                let wait = BACKUP_RETRY
                    .saturating_mul(1 << failures.min(10))
                    .min(BACKUP_RETRY_MAX);
                self.backup_after(inst, wait, failures + 1);
                return;
            }
        };
        self.forget_recovery_key(inst, keys.me);
        self.emit(CoreEvent::Error(dropped.to_owned()));
    }

    /// After `ready`: sends what an earlier run could not, or learns whether there is a backup.
    pub(crate) async fn catch_up_backup(&self, inst: &str) {
        if !self.can_recover_keys(inst) {
            return;
        }
        if self.recovery_key_on(inst) {
            self.backup_soon(inst);
        } else if let Ok(rest) = self.rest(inst)
            && let Ok(backup) = rest.key_backup().await
        {
            self.set_on_server(inst, backup.is_some());
        }
    }

    /// New keys arrived: loads the open channels again, so what they couldn't show opens.
    fn reopen_unreadable(&self, inst: &str) {
        let open: Vec<Id> = self
            .store()
            .instance(inst)
            .map(|s| s.windows.keys().copied().collect())
            .unwrap_or_default();
        for channel in open {
            let (core, inst) = (self.clone(), inst.to_owned());
            tokio::spawn(async move {
                let _ = core
                    .load_history(&inst, channel, HistoryAnchor::Latest)
                    .await;
            });
        }
    }

    // ---- device links -------------------------------------------------------------------------

    /// My device links that are still going, or ended a moment ago.
    pub fn key_links(&self, inst: &str) -> Vec<KeyLinkView> {
        let now = now_ms();
        let mut links = self.inner.recovery.links.lock_any();
        let Some(mine) = links.get_mut(inst) else {
            return Vec::new();
        };
        mine.retain(|_, s| now - s.started < KEY_LINK_TTL_MS);
        let mut out: Vec<KeyLinkView> = mine
            .values()
            .map(|s| KeyLinkView {
                id: s.link.id,
                asking: s.asking,
                stage: s.stage.clone(),
            })
            .collect();
        out.sort_by_key(|l| l.id);
        out
    }

    fn set_link(&self, inst: &str, id: Id, change: impl FnOnce(&mut LinkState)) {
        if let Some(state) = self
            .inner
            .recovery
            .links
            .lock_any()
            .get_mut(inst)
            .and_then(|links| links.get_mut(&id))
        {
            change(state);
        }
        self.changed(inst, [Changed::Me]);
    }

    /// Asks my other devices, those online now, for my keys.
    pub async fn ask_for_keys(&self, inst: &str) -> Result<Id> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let side = LinkSide::default();
        let link = self
            .rest(inst)?
            .start_key_link(&StartKeyLink {
                device: keys.identity.device_id().to_owned(),
                commit: side.commitment(),
            })
            .await?;
        let id = link.id;
        self.inner
            .recovery
            .links
            .lock_any()
            .entry(inst.to_owned())
            .or_default()
            .insert(
                id,
                LinkState {
                    link,
                    asking: true,
                    side: Some(side),
                    agreement: None,
                    stage: LinkStage::Waiting,
                    started: now_ms(),
                },
            );
        self.changed(inst, [Changed::Me]);
        Ok(id)
    }

    /// Answers another device's link: this one has the keys. The person compares numbers next.
    pub async fn answer_key_link(&self, inst: &str, id: Id) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let side = LinkSide::default();
        let step = KeyLinkStep::Answer {
            device: keys.identity.device_id().to_owned(),
            key: side.public(),
        };
        self.set_link(inst, id, |s| {
            s.side = Some(side);
            s.stage = LinkStage::Working;
        });
        if let Err(err) = self.rest(inst)?.step_key_link(id, &step).await {
            self.set_link(inst, id, |s| s.stage = LinkStage::Failed(err.to_string()));
            return Err(err.into());
        }
        Ok(())
    }

    /// The person saw the same number on both devices: the keys go.
    pub async fn confirm_key_link(&self, inst: &str, id: Id) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let sealed = {
            let links = self.inner.recovery.links.lock_any();
            let state = links
                .get(inst)
                .and_then(|l| l.get(&id))
                .filter(|s| !s.asking)
                .ok_or_else(|| encryption("that request is gone"))?;
            let agreement = state
                .agreement
                .as_ref()
                .ok_or_else(|| encryption("the other device has not answered yet"))?;
            let bundle = keys.ring.lock_any().export(&keys.identity, keys.me);
            agreement.seal(id, &bundle).map_err(encryption)?
        };
        self.set_link(inst, id, |s| s.stage = LinkStage::Working);
        self.rest(inst)?
            .step_key_link(id, &KeyLinkStep::Data { data: sealed })
            .await?;
        self.set_link(inst, id, |s| s.stage = LinkStage::Done);
        Ok(())
    }

    /// Ends a link from this side: cancelled, or the numbers did not match.
    pub async fn cancel_key_link(&self, inst: &str, id: Id) -> Result<()> {
        self.inner
            .recovery
            .links
            .lock_any()
            .get_mut(inst)
            .map(|l| l.remove(&id));
        self.changed(inst, [Changed::Me]);
        match self.rest(inst)?.end_key_link(id).await {
            Err(err) if err.code() != Some(ErrorCode::NotFound) => Err(err.into()),
            _ => Ok(()),
        }
    }

    /// After `ready`: links that started while I was away.
    pub(crate) async fn catch_up_key_links(&self, inst: &str) {
        if !self.can_recover_keys(inst) {
            return;
        }
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        if let Ok(links) = rest.key_links().await {
            for link in links {
                self.key_link_update(inst, link, false);
            }
        }
    }

    /// A link moved on (`key_link_update`), or ended (`gone`).
    pub(crate) fn key_link_update(&self, inst: &str, link: KeyLink, gone: bool) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let mine = keys.identity.device_id().to_owned();
        let id = link.id;
        let mut next: Option<KeyLinkStep> = None;
        let mut arrived = None;
        let mut end = false;
        {
            let mut all = self.inner.recovery.links.lock_any();
            let links = all.entry(inst.to_owned()).or_default();
            if gone {
                if let Some(state) = links.get_mut(&id)
                    && state.stage != LinkStage::Done
                {
                    state.stage = LinkStage::Failed("Cancelled on the other device".to_owned());
                }
            } else {
                match links.entry(id) {
                    // Another device asks; a link I started knows itself already.
                    std::collections::hash_map::Entry::Vacant(free) => {
                        if link.device != mine && link.answer.is_none() {
                            free.insert(LinkState {
                                link: link.clone(),
                                asking: false,
                                side: None,
                                agreement: None,
                                stage: LinkStage::Waiting,
                                started: now_ms(),
                            });
                        }
                    }
                    std::collections::hash_map::Entry::Occupied(mut known) => {
                        let state = known.get_mut();
                        let answered_elsewhere = !state.asking
                            && link
                                .answer_device
                                .as_ref()
                                .is_some_and(|device| *device != mine);
                        if answered_elsewhere {
                            // Another of my devices took it.
                            known.remove();
                        } else {
                            step(state, &link, keys.me, &mut next, &mut arrived, &mut end);
                        }
                    }
                }
            }
        }
        if let Some(bundle) = arrived {
            let new = keys.ring.lock_any().import(&bundle, &keys.identity);
            drop(bundle);
            self.emit(CoreEvent::Info(if new > 0 {
                "Your keys arrived from your other device: older messages open here now".to_owned()
            } else {
                "Your other device sent its keys; this device already had them".to_owned()
            }));
            self.reopen_unreadable(inst);
            self.backup_soon(inst);
        }
        self.changed(inst, [Changed::Me]);
        let (core, inst) = (self.clone(), inst.to_owned());
        if next.is_some() || end {
            tokio::spawn(async move {
                let Ok(rest) = core.rest(&inst) else {
                    return;
                };
                if let Some(step) = next
                    && let Err(err) = rest.step_key_link(id, &step).await
                {
                    core.set_link(&inst, id, |s| s.stage = LinkStage::Failed(err.to_string()));
                }
                if end {
                    let _ = rest.end_key_link(id).await;
                }
            });
        }
    }
}

/// Moves one of my links on with what the server says it holds now: the next step to send, the
/// keys that arrived, and whether to end it.
fn step(
    state: &mut LinkState,
    link: &KeyLink,
    me: Id,
    next: &mut Option<KeyLinkStep>,
    arrived: &mut Option<crate::key_transfer::KeyBundle>,
    end: &mut bool,
) {
    state.link = link.clone();
    let fail = |state: &mut LinkState, why: &str, end: &mut bool| {
        state.stage = LinkStage::Failed(why.to_owned());
        *end = true;
    };
    if state.asking {
        if let (Some(answer), None, Some(side)) = (&link.answer, &state.agreement, &state.side) {
            match side.agree(answer, true, link.id) {
                Ok(agreement) => {
                    state.stage = LinkStage::Compare {
                        number: agreement.number.clone(),
                    };
                    state.agreement = Some(agreement);
                    *next = Some(KeyLinkStep::Reveal { key: side.public() });
                }
                Err(_) => fail(state, "The other device's answer was not valid", end),
            }
        }
        if let (Some(data), Some(agreement)) = (&link.data, &state.agreement) {
            match agreement.open(link.id, me, data) {
                Ok(bundle) => {
                    *arrived = Some(bundle);
                    state.stage = LinkStage::Done;
                    *end = true;
                }
                Err(_) => fail(state, "The keys that came could not be opened", end),
            }
        }
    } else if let (Some(reveal), None, Some(side)) = (&link.reveal, &state.agreement, &state.side) {
        if !keeps_commitment(reveal, &link.commit) {
            fail(
                state,
                "The asking device's key changed on the way: nothing was sent",
                end,
            );
            return;
        }
        match side.agree(reveal, false, link.id) {
            Ok(agreement) => {
                state.stage = LinkStage::Compare {
                    number: agreement.number.clone(),
                };
                state.agreement = Some(agreement);
            }
            Err(_) => fail(state, "The asking device's key was not valid", end),
        }
    }
}
