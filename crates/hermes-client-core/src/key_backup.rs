//! The sealed copy of an account's keys that its server keeps (docs/e2ee.md, "Keeping your
//! keys"): following new keys, and what opens it, the password (easy sign-in) and the recovery
//! key. The cryptography is in [`crate::key_transfer`].

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use hermes_proto::ErrorCode;
use hermes_proto::api::{ChangePasswordRequest, PasswordKdf};
use hermes_proto::compat::features;
use hermes_proto::e2ee::{KeyBackup, KeyLocks, PutKeyBackup};
use hermes_proto::id::Id;
use zeroize::Zeroizing;

use crate::core::{Core, CoreError, CoreEvent, InstanceId, Result, now_ms};
use crate::key_transfer::{AccountKey, KeyBundle, LockKey, RecoveryKey};
use crate::password::{self, Strength, UnlockSecret};
use crate::secure::AccountKeys;
use crate::store::Changed;
use crate::sync::LockAny;

/// How long changes gather before the backup is sealed and sent again.
const BACKUP_AFTER: Duration = Duration::from_secs(5);
/// A backup that failed is tried again after this long, then twice as long, up to the longest.
const BACKUP_RETRY: Duration = Duration::from_secs(30);
const BACKUP_RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// How often another device may be quicker before a backup is left for later.
const BACKUP_RACES: usize = 5;

/// What the backup is sealed with.
#[derive(Clone)]
enum BackupKey {
    /// The account key, which the password and the recovery key each unlock.
    Account(AccountKey),
    /// The recovery key itself: backups from before easy sign-in, and on servers without it.
    Recovery(RecoveryKey),
}

/// What a backup is sent for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Keeping the one there is up to date.
    Follow,
    /// Turning a way to open it on: there may be none yet.
    SetUp,
    /// Putting it in place of one this device cannot open, on purpose.
    Replace,
}

/// What becomes of one lock.
#[derive(Clone, Copy)]
enum Lock<'a, T> {
    Keep,
    Set(&'a T),
    Remove,
}

/// What changes with a backup, besides its keys being brought up to date.
struct Change<'a> {
    purpose: Purpose,
    password: Lock<'a, UnlockSecret>,
    recovery: Lock<'a, RecoveryKey>,
    /// Also a new key pair for the account itself: someone may have had the old backup open.
    new_inbox: bool,
    /// Saved together with this change of password.
    with_password: Option<&'a ChangePasswordRequest>,
}

impl Change<'_> {
    fn of(purpose: Purpose) -> Self {
        Change {
            purpose,
            password: Lock::Keep,
            recovery: Lock::Keep,
            new_inbox: false,
            with_password: None,
        }
    }
}

/// What may open the backup there is.
#[derive(Default)]
struct Openers<'a> {
    kept: Option<BackupKey>,
    unlock: Option<&'a UnlockSecret>,
    recovery: Option<&'a RecoveryKey>,
}

/// How sending a backup went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    UpToDate,
    /// There is none to follow: it was turned off on another device.
    Gone,
    /// Nothing at hand opens it: another device changed what does.
    Locked,
}

/// What the server said about the backup last.
#[derive(Debug, Clone, Copy, Default)]
struct OnServer {
    there: bool,
    easy: bool,
    recovery: bool,
    relock: bool,
}

/// By account and slot name; `None` for a slot known to be empty.
type Slots = HashMap<(InstanceId, String), Option<Zeroizing<String>>>;

/// What this keeps while Hermes runs, per instance.
#[derive(Default)]
pub(crate) struct Backups {
    /// The last backup this device sent, unix ms.
    sent_at: Mutex<HashMap<InstanceId, i64>>,
    /// Since when backups have failed, unix ms.
    failing: Mutex<HashMap<InstanceId, i64>>,
    on_server: Mutex<HashMap<InstanceId, OnServer>>,
    /// From the password just typed, until the backup is open.
    unlock: Mutex<HashMap<InstanceId, UnlockSecret>>,
    /// What the credential store holds for each account and slot. The windows ask while they
    /// draw, and that store can take milliseconds to answer (a D-Bus call on Linux).
    slots: Mutex<Slots>,
    /// One change of a backup at a time on this device.
    changing: tokio::sync::Mutex<()>,
    /// Counts the changes waiting for a backup, so only the last of several sends it.
    serial: Mutex<HashMap<InstanceId, u64>>,
}

/// How an account's keys are kept, for the front ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyStatus {
    /// The server keeps a sealed copy. `None` until it said.
    pub backup: Option<bool>,
    /// The password opens it.
    pub easy: bool,
    /// A recovery key opens it.
    pub recovery: bool,
    /// This device can open it, so it follows this device's keys.
    pub here: bool,
    /// The password was reset by an administrator: typing it once locks the copy with it again.
    pub needs_password: bool,
}

fn recovery_slot(me: Id) -> String {
    format!("e2ee-recovery-{me}")
}

fn check_slot(me: Id) -> String {
    format!("recovery-check-{me}")
}

/// How often to ask whether I still have my recovery key, and how soon after "not now".
const RECOVERY_CHECK_EVERY_MS: i64 = 180 * 24 * 3600 * 1000;
const RECOVERY_CHECK_LATER_MS: i64 = 30 * 24 * 3600 * 1000;

/// How the recovery key in use ends, and when to ask for it next.
struct RecoveryCheck {
    /// The key's public half: which key this is about.
    lock: String,
    end: String,
    ask_at: i64,
}

impl RecoveryCheck {
    fn parse(kept: &str) -> Option<Self> {
        let mut parts = kept.split(' ');
        Some(RecoveryCheck {
            lock: parts.next()?.to_owned(),
            end: parts.next()?.to_owned(),
            ask_at: parts.next()?.parse().ok()?,
        })
    }
}

fn account_slot(me: Id) -> String {
    format!("e2ee-account-{me}")
}

fn encryption(err: impl std::fmt::Display) -> CoreError {
    CoreError::Encryption(err.to_string())
}

/// Opens the backup with whatever at hand does: with what key, and what is inside (nothing in
/// one just started).
fn open_backup(
    kept: &KeyBackup,
    openers: &Openers<'_>,
    me: Id,
) -> Option<(BackupKey, Option<KeyBundle>)> {
    let kept_recovery = match &openers.kept {
        Some(BackupKey::Recovery(key)) => Some(key),
        _ => None,
    };
    let recovery_keys = openers.recovery.into_iter().chain(kept_recovery);
    let Some(locks) = &kept.locks else {
        return recovery_keys
            .into_iter()
            .find_map(|key| Some((key.clone(), key.open(me, &kept.data).ok()?)))
            .map(|(key, bundle)| (BackupKey::Recovery(key), Some(bundle)));
    };
    let mut keys = Vec::new();
    if let Some(BackupKey::Account(key)) = &openers.kept {
        keys.push(key.clone());
    }
    if let (Some(unlock), Some(lock)) = (openers.unlock, &locks.password) {
        keys.extend(LockKey::of_password(unlock).open(lock).ok());
    }
    if let Some(lock) = &locks.recovery {
        keys.extend(recovery_keys.filter_map(|key| LockKey::of_recovery(key, me).open(lock).ok()));
    }
    keys.into_iter().find_map(|key| {
        let bundle = if kept.data.is_empty() {
            None
        } else {
            Some(key.open(me, &kept.data).ok()?)
        };
        Some((BackupKey::Account(key), bundle))
    })
}

impl Core {
    fn backups(&self) -> &Backups {
        &self.inner.backups
    }

    /// Whether `inst`'s server keeps recovery backups and device links.
    pub fn can_recover_keys(&self, inst: &str) -> bool {
        self.has_server_feature(inst, features::KEY_RECOVERY)
    }

    /// Whether `inst`'s server can do without the password itself.
    pub fn has_easy_sign_in(&self, inst: &str) -> bool {
        self.has_server_feature(inst, features::EASY_SIGN_IN)
    }

    fn has_server_feature(&self, inst: &str, feature: &str) -> bool {
        self.store()
            .instance(inst)
            .is_some_and(|s| s.has_feature(feature))
    }

    /// What is kept in a slot; a store that cannot answer now is asked again next time.
    fn slot(&self, inst: &str, slot: String) -> Option<Zeroizing<String>> {
        let at = (inst.to_owned(), slot);
        if let Some(known) = self.backups().slots.lock_any().get(&at) {
            return known.clone();
        }
        let found = self.tokens().read(inst, &at.1).ok()?.map(Zeroizing::new);
        self.backups().slots.lock_any().insert(at, found.clone());
        found
    }

    fn set_slot(&self, inst: &str, slot: String, secret: &str) -> std::io::Result<()> {
        self.tokens().set(inst, &slot, secret)?;
        let kept = Some(Zeroizing::new(secret.to_owned()));
        self.backups()
            .slots
            .lock_any()
            .insert((inst.to_owned(), slot), kept);
        Ok(())
    }

    fn clear_slot(&self, inst: &str, slot: String) {
        let _ = self.tokens().delete(inst, &slot);
        self.backups()
            .slots
            .lock_any()
            .insert((inst.to_owned(), slot), None);
    }

    /// Forgets everything of an account that is removed from this device.
    pub(crate) fn drop_backup_slots(&self, inst: &str, me: Id) {
        for slot in [recovery_slot(me), account_slot(me), check_slot(me)] {
            self.clear_slot(inst, slot);
        }
    }

    fn kept_key(&self, inst: &str, me: Id) -> Option<BackupKey> {
        if let Some(secret) = self.slot(inst, account_slot(me)) {
            return AccountKey::from_secret(&secret).map(BackupKey::Account);
        }
        let text = self.slot(inst, recovery_slot(me))?;
        RecoveryKey::parse(&text).map(BackupKey::Recovery)
    }

    /// Keeps what opens the backup on this device. The recovery key goes once the account key
    /// takes its place.
    fn keep_key(&self, inst: &str, me: Id, key: &BackupKey) -> Result<()> {
        let kept = match key {
            BackupKey::Account(key) => self
                .set_slot(inst, account_slot(me), &key.to_secret())
                .map(|()| self.clear_slot(inst, recovery_slot(me))),
            BackupKey::Recovery(key) => self.set_slot(inst, recovery_slot(me), &key.to_text()),
        };
        kept.map_err(|err| encryption(format!("could not keep the key of your backup: {err}")))
    }

    fn forget_key(&self, inst: &str, me: Id) {
        self.drop_backup_slots(inst, me);
        let backups = self.backups();
        backups.sent_at.lock_any().remove(inst);
        backups.failing.lock_any().remove(inst);
        self.changed(inst, [Changed::Me]);
    }

    /// The account key, to give to another of my devices over a link.
    pub(crate) fn account_key_secret(&self, inst: &str, me: Id) -> Option<String> {
        match self.kept_key(inst, me)? {
            BackupKey::Account(key) => Some(key.to_secret().to_string()),
            BackupKey::Recovery(_) => None,
        }
    }

    /// Another of my devices gave this one the account key.
    pub(crate) fn take_account_key(&self, inst: &str, me: Id, secret: &str) {
        if let Some(key) = AccountKey::from_secret(secret)
            && let Err(err) = self.keep_key(inst, me, &BackupKey::Account(key))
        {
            tracing::warn!("{err}");
        }
    }

    /// How my keys on `inst` are kept.
    pub fn key_status(&self, inst: &str) -> KeyStatus {
        let me = self.store().instance(inst).and_then(|s| s.me_id());
        let kept = me.and_then(|me| self.kept_key(inst, me));
        let said = self.backups().on_server.lock_any().get(inst).copied();
        let mut status = KeyStatus {
            here: kept.is_some(),
            ..KeyStatus::default()
        };
        if let Some(said) = said {
            status.backup = Some(said.there);
            status.easy = said.easy;
            status.recovery = said.recovery;
            status.needs_password = said.relock;
        } else if let Some(kept) = kept {
            // The server has not said yet: what this device saw last.
            let part = self
                .account_keys(inst)
                .and_then(|keys| keys.ring.lock_any().account().cloned())
                .unwrap_or_default();
            status.easy = part.password.is_some();
            status.recovery = part.recovery.is_some() || matches!(kept, BackupKey::Recovery(_));
        }
        status
    }

    /// Whether my account has a recovery key and this device's keys are in its backup.
    pub fn recovery_key_on(&self, inst: &str) -> bool {
        let status = self.key_status(inst);
        status.here && status.recovery
    }

    /// When this device last sent my backup, unix ms (this run of Hermes only).
    pub fn backed_up_at(&self, inst: &str) -> Option<i64> {
        self.backups().sent_at.lock_any().get(inst).copied()
    }

    /// Since when this device could not update my backup, unix ms; `None` while all is well.
    pub fn backup_failing_since(&self, inst: &str) -> Option<i64> {
        self.backups().failing.lock_any().get(inst).copied()
    }

    /// Whether my account has a backup on the server, whichever device made it. `None` until
    /// the server said.
    pub fn has_key_backup(&self, inst: &str) -> Option<bool> {
        self.key_status(inst).backup
    }

    fn note_backup(&self, inst: &str, locks: Option<&KeyLocks>, there: bool) {
        let said = OnServer {
            there,
            easy: locks.is_some_and(|l| l.password.is_some()),
            recovery: there && locks.is_none_or(|l| l.recovery.is_some()),
            relock: locks.is_some_and(|l| l.relock),
        };
        self.backups()
            .on_server
            .lock_any()
            .insert(inst.to_owned(), said);
        self.changed(inst, [Changed::Me]);
    }

    /// The password just typed at sign-in: opens the backup once connected.
    pub(crate) fn note_unlock(&self, inst: &str, unlock: UnlockSecret) {
        self.backups()
            .unlock
            .lock_any()
            .insert(inst.to_owned(), unlock);
    }

    fn unlock_secret(&self, inst: &str) -> Option<UnlockSecret> {
        self.backups().unlock.lock_any().get(inst).cloned()
    }

    /// A new recovery key, as shown: nothing is kept until [`Self::turn_on_recovery_key`].
    pub fn new_recovery_key() -> String {
        RecoveryKey::generate().to_text().to_string()
    }

    /// Lets `text` (from [`Self::new_recovery_key`]) open my backup, in place of the recovery key
    /// before it. A backup there already is taken in first; one this device cannot open is left
    /// alone ([`CoreError::BackupExists`]).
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
        let change = Change {
            recovery: Lock::Set(&key),
            ..Change::of(purpose)
        };
        self.change_backup(inst, Some(&key), change).await?;
        self.note_recovery_end(inst, &key);
        Ok(())
    }

    /// Remembers how my recovery key ends, to ask for it now and then: a key that got lost
    /// should be noticed while a device can still make a new one. Its last four characters say
    /// next to nothing about the other 48.
    fn note_recovery_end(&self, inst: &str, key: &RecoveryKey) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let part = keys.ring.lock_any().account().cloned().unwrap_or_default();
        let Some(lock) = part.recovery else {
            return;
        };
        let text = key.to_text();
        let end = text.rsplit('-').next().unwrap_or_default().to_owned();
        self.keep_recovery_check(
            inst,
            keys.me,
            &RecoveryCheck {
                lock,
                end,
                ask_at: now_ms() + RECOVERY_CHECK_EVERY_MS,
            },
        );
    }

    fn keep_recovery_check(&self, inst: &str, me: Id, check: &RecoveryCheck) {
        let kept = format!("{} {} {}", check.lock, check.end, check.ask_at);
        if let Err(err) = self.set_slot(inst, check_slot(me), &kept) {
            tracing::warn!("could not keep how the recovery key ends: {err}");
        }
    }

    /// What this device knows of the recovery key in use; `None` for one made elsewhere.
    fn recovery_check(&self, inst: &str) -> Option<(Id, RecoveryCheck)> {
        let keys = self.account_keys(inst)?;
        let check = RecoveryCheck::parse(&self.slot(inst, check_slot(keys.me))?)?;
        let ring = keys.ring.lock_any();
        // Replaced on another device: this one no longer knows how it ends.
        let same = ring.account()?.recovery.as_deref() == Some(check.lock.as_str());
        same.then_some((keys.me, check))
    }

    /// Whether it is time to ask if I still have my recovery key.
    pub fn recovery_check_due(&self, inst: &str) -> bool {
        self.key_status(inst).recovery
            && self
                .recovery_check(inst)
                .is_some_and(|(_, check)| check.ask_at <= now_ms())
    }

    /// Whether `typed` is how my recovery key ends. Either answer to the question, also "not
    /// now" (`None`), puts the next one off; a wrong one does not.
    pub fn check_recovery_end(&self, inst: &str, typed: Option<&str>) -> bool {
        let Some((me, mut check)) = self.recovery_check(inst) else {
            return false;
        };
        let right = typed.is_some_and(|t| t.trim().to_uppercase() == check.end);
        if right || typed.is_none() {
            let wait = if right {
                RECOVERY_CHECK_EVERY_MS
            } else {
                RECOVERY_CHECK_LATER_MS
            };
            check.ask_at = now_ms() + wait;
            self.keep_recovery_check(inst, me, &check);
        }
        right
    }

    /// Whether my older messages can be read on this device only: nothing on the server opens
    /// them with what I have, and no other device of mine is signed in. `None` until the server
    /// said.
    pub fn only_copy_here(&self, inst: &str) -> Option<bool> {
        let status = self.key_status(inst);
        if status.backup? && status.here && (status.easy || status.recovery) {
            return Some(false);
        }
        let keys = self.account_keys(inst)?;
        let inbox = keys
            .ring
            .lock_any()
            .account()
            .and_then(|part| part.inbox.clone());
        let others = keys
            .directory
            .lock_any()
            .live_devices(keys.me)
            .iter()
            // The account's own key pair is no device, also just after it was deleted.
            .any(|d| {
                d.device_id != keys.identity.device_id()
                    && d.vouch.is_none()
                    && Some(&d.device_id) != inbox.as_ref()
            });
        Some(!others)
    }

    /// Makes a change the person asked for. [`CoreError::BackupExists`] if this device cannot
    /// open the backup there is.
    async fn change_backup(
        &self,
        inst: &str,
        recovery: Option<&RecoveryKey>,
        change: Change<'_>,
    ) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let _one = self.backups().changing.lock().await;
        let unlock = self.unlock_secret(inst);
        let openers = Openers {
            kept: self.kept_key(inst, keys.me),
            unlock: unlock.as_ref(),
            recovery,
        };
        match self
            .send_backup(inst, &keys, openers, change, &mut 0)
            .await?
        {
            Sent::UpToDate => Ok(()),
            Sent::Gone | Sent::Locked => Err(CoreError::BackupExists),
        }
    }

    /// The recovery key no longer opens my backup. Without easy sign-in nothing else does, so
    /// the backup is deleted.
    pub async fn turn_off_recovery_key(&self, inst: &str) -> Result<()> {
        if !self.key_status(inst).easy {
            return self.delete_backup(inst).await;
        }
        let change = Change {
            recovery: Lock::Remove,
            ..Change::of(Purpose::Follow)
        };
        self.change_backup(inst, None, change).await
    }

    /// The password no longer opens my backup ("Recovery key only"). Without a recovery key
    /// nothing else does, so the backup is deleted.
    pub async fn turn_off_easy_sign_in(&self, inst: &str) -> Result<()> {
        if !self.key_status(inst).recovery {
            return self.delete_backup(inst).await;
        }
        let change = Change {
            password: Lock::Remove,
            ..Change::of(Purpose::Follow)
        };
        self.change_backup(inst, None, change).await
    }

    async fn delete_backup(&self, inst: &str) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let _one = self.backups().changing.lock().await;
        self.rest(inst)?.delete_key_backup().await?;
        keys.ring.lock_any().set_account(None);
        self.backups().unlock.lock_any().remove(inst);
        self.forget_key(inst, keys.me);
        self.note_backup(inst, None, false);
        Ok(())
    }

    /// Lets my password open my backup, also moving an account from before to it. The password
    /// stays the same for me, and other devices stay signed in. [`CoreError::BackupExists`] when
    /// the recovery key has to be entered here first.
    pub async fn turn_on_easy_sign_in(&self, inst: &str, password: &str) -> Result<()> {
        if self.key_status(inst).easy {
            return self.unlock_with_password(inst, password).await;
        }
        self.set_password(inst, password, password, true, false)
            .await
    }

    /// Opens my backup with my password on a device that could not open it any more.
    async fn unlock_with_password(&self, inst: &str, password: &str) -> Result<()> {
        let rest = self.rest(inst)?;
        let (_, handle) = self.my_names(inst).ok_or(CoreError::NotSignedIn)?;
        let kdf = self
            .kdf_of(inst, &rest, &handle)
            .await?
            .ok_or(CoreError::NotSignedIn)?;
        self.note_unlock(inst, derive(password, &kdf).await?.unlock);
        let opened = self
            .change_backup(inst, None, Change::of(Purpose::Follow))
            .await;
        if let Err(CoreError::BackupExists) = opened {
            self.backups().unlock.lock_any().remove(inst);
            return Err(encryption("That password does not open your messages"));
        }
        opened
    }

    /// Changes my password; my other sessions end. With `someone_knew`, whoever knew the old one
    /// and has the server's data reads nothing written from now on.
    pub async fn change_password(
        &self,
        inst: &str,
        current: &str,
        new: &str,
        someone_knew: bool,
    ) -> Result<()> {
        self.set_password(inst, current, new, false, someone_knew)
            .await
    }

    async fn set_password(
        &self,
        inst: &str,
        current: &str,
        new: &str,
        turn_on: bool,
        someone_knew: bool,
    ) -> Result<()> {
        let rest = self.rest(inst)?;
        if !self.has_easy_sign_in(inst) {
            return Ok(rest
                .change_password(&ChangePasswordRequest {
                    current_password: current.to_owned(),
                    new_password: new.to_owned(),
                    ..ChangePasswordRequest::default()
                })
                .await?);
        }
        let (name, handle) = self.my_names(inst).ok_or(CoreError::NotSignedIn)?;
        let old_kdf = self.kdf_of(inst, &rest, &handle).await?;
        let status = self.key_status(inst);
        // An account from before moves now; one on "Recovery key only" stays there.
        let easy = turn_on || status.easy || status.needs_password || old_kdf.is_none();
        if easy && password::strength(new, &name) == Strength::Weak {
            return Err(CoreError::Refused(password::TOO_WEAK.to_owned()));
        }
        let current_password = match &old_kdf {
            Some(kdf) => derive(current, kdf).await?.sign_in.to_string(),
            None => current.to_owned(),
        };
        let kdf = password::new_kdf();
        let secrets = derive(new, &kdf).await?;
        let request = ChangePasswordRequest {
            current_password,
            new_password: secrets.sign_in.to_string(),
            kdf: Some(kdf),
            backup: None,
            keep_sessions: turn_on,
        };
        let change = Change {
            password: if easy {
                Lock::Set(&secrets.unlock)
            } else {
                Lock::Keep
            },
            new_inbox: someone_knew,
            with_password: Some(&request),
            ..Change::of(if easy {
                Purpose::SetUp
            } else {
                Purpose::Follow
            })
        };
        match self.change_backup(inst, None, change).await {
            // The password changes even if this device cannot open the backup.
            Err(CoreError::BackupExists) if !turn_on => rest.change_password(&request).await?,
            other => other?,
        }
        self.mark_derived(inst);
        Ok(())
    }

    /// My name and my handle (`name#1234`) on `inst`.
    fn my_names(&self, inst: &str) -> Option<(String, String)> {
        let store = self.store();
        let me = store.instance(inst)?.me.as_ref()?;
        Some((me.user.username.clone(), me.user.handle()))
    }

    /// From now on this device never sends this account's password itself.
    fn mark_derived(&self, inst: &str) {
        let saved = self.update_config(|config| {
            if let Some(entry) = config.instances.iter_mut().find(|i| i.id == inst) {
                entry.password_stays_here = true;
            }
        });
        if let Err(err) = saved {
            tracing::warn!("could not note that the password stays on this device: {err}");
        }
    }

    /// How my password is turned into what the server gets. Refuses a server that wants the
    /// password itself of an account that stopped sending it.
    async fn kdf_of(
        &self,
        inst: &str,
        rest: &crate::rest::Rest,
        handle: &str,
    ) -> Result<Option<PasswordKdf>> {
        let kdf = rest.prelogin(handle).await?.kdf;
        let stays = self
            .config()
            .instance(inst)
            .is_some_and(|e| e.password_stays_here);
        if kdf.is_none() && stays {
            return Err(CoreError::Refused(PASSWORD_ASKED.to_owned()));
        }
        Ok(kdf)
    }

    /// What to send where `inst`'s server asks for my password: the sign-in secret made from it.
    pub async fn sign_in_secret(&self, inst: &str, password: &str) -> Result<String> {
        let rest = self.rest(inst)?;
        if !self.has_easy_sign_in(inst) {
            return Ok(password.to_owned());
        }
        let (_, handle) = self.my_names(inst).ok_or(CoreError::NotSignedIn)?;
        match self.kdf_of(inst, &rest, &handle).await? {
            Some(kdf) => Ok(derive(password, &kdf).await?.sign_in.to_string()),
            None => Ok(password.to_owned()),
        }
    }

    /// Opens my backup with `text`, takes its keys and opens what could not be read, and keeps
    /// what opens it here, so it follows this device too. How many keys were new.
    pub async fn restore_with_recovery_key(&self, inst: &str, text: &str) -> Result<usize> {
        let key = RecoveryKey::parse(text).ok_or_else(|| {
            encryption("That is not a whole recovery key: it has 52 letters and digits")
        })?;
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let _one = self.backups().changing.lock().await;
        let unlock = self.unlock_secret(inst);
        let openers = Openers {
            kept: None,
            unlock: unlock.as_ref(),
            recovery: Some(&key),
        };
        let mut new = 0;
        let sent = self
            .send_backup(inst, &keys, openers, Change::of(Purpose::Follow), &mut new)
            .await;
        match sent {
            Ok(Sent::UpToDate) => {
                self.note_recovery_end(inst, &key);
                Ok(new)
            }
            Ok(Sent::Gone) => Err(encryption("There is no backup of your keys on this server")),
            Ok(Sent::Locked) => Err(encryption("That recovery key does not open your backup")),
            // The keys came; this device's own join the backup later.
            Err(_) if self.kept_key(inst, keys.me).is_some() => {
                self.backup_soon(inst);
                Ok(new)
            }
            Err(err) => Err(err),
        }
    }

    /// Brings the backup on the server and this device's keys together: takes in what the backup
    /// has, makes `change`, then sends everything, unless nothing would change. The server takes
    /// it only if no other device was quicker; then this starts over. Adds how many keys were new
    /// here to `new`.
    async fn send_backup(
        &self,
        inst: &str,
        keys: &AccountKeys,
        mut openers: Openers<'_>,
        change: Change<'_>,
        new: &mut usize,
    ) -> Result<Sent> {
        let rest = self.rest(inst)?;
        for _ in 0..BACKUP_RACES {
            let kept = rest.key_backup().await?;
            self.note_backup(
                inst,
                kept.as_ref().and_then(|k| k.locks.as_ref()),
                kept.is_some(),
            );
            let mut opened = None;
            match &kept {
                None if change.purpose == Purpose::Follow => return Ok(Sent::Gone),
                Some(kept) => match open_backup(kept, &openers, keys.me) {
                    Some(found) => opened = Some(found),
                    None if change.purpose == Purpose::Replace => {}
                    None => return Ok(Sent::Locked),
                },
                None => {}
            }
            if let Some((key, bundle)) = &opened {
                if let Some(bundle) = bundle {
                    let mut ring = keys.ring.lock_any();
                    let found = ring.import(bundle, &keys.identity);
                    ring.set_account(bundle.account.clone());
                    drop(ring);
                    *new += found;
                    if found > 0 {
                        self.reopen_unreadable(inst);
                    }
                }
                // Kept at once, so what follows can be tried again without asking.
                self.keep_key(inst, keys.me, key)?;
                openers.kept = Some(key.clone());
            } else {
                keys.ring.lock_any().set_account(None);
            }
            let next = if self.has_easy_sign_in(inst) {
                self.next_backup(keys, kept.as_ref(), opened, &openers, &change)?
            } else {
                legacy_backup(keys, opened, &change)?
            };
            let base = kept.as_ref().map_or(0, |k| k.version);
            let sent = match next.data {
                None => Ok(kept.as_ref().map_or_else(now_ms, |k| k.updated_at)),
                Some(data) => {
                    let backup = PutKeyBackup {
                        data,
                        base_version: Some(base),
                        locks: next.locks.clone(),
                    };
                    match change.with_password {
                        None => rest.put_key_backup(&backup).await.map(|b| b.updated_at),
                        Some(request) => rest
                            .change_password(&ChangePasswordRequest {
                                backup: Some(backup),
                                ..request.clone()
                            })
                            .await
                            .map(|()| now_ms()),
                    }
                }
            };
            match sent {
                Ok(at) => {
                    self.keep_key(inst, keys.me, &next.key)?;
                    self.note_backup(inst, next.locks.as_ref(), true);
                    let backups = self.backups();
                    backups.sent_at.lock_any().insert(inst.to_owned(), at);
                    backups.failing.lock_any().remove(inst);
                    if !next.locks.as_ref().is_some_and(|l| l.relock) {
                        backups.unlock.lock_any().remove(inst);
                    }
                    self.publish_inbox(inst, keys).await;
                    return Ok(Sent::UpToDate);
                }
                Err(err) if err.code() == Some(ErrorCode::Conflict) => {}
                Err(err) => return Err(err.into()),
            }
        }
        Err(encryption("your other devices are changing the backup"))
    }

    /// What the backup becomes. `data` is `None` when it already is.
    fn next_backup(
        &self,
        keys: &AccountKeys,
        kept: Option<&KeyBackup>,
        opened: Option<(BackupKey, Option<KeyBundle>)>,
        openers: &Openers<'_>,
        change: &Change<'_>,
    ) -> Result<Next> {
        let no_locks = KeyLocks::default();
        let old_locks = kept
            .filter(|_| opened.is_some())
            .and_then(|k| k.locks.as_ref())
            .unwrap_or(&no_locks);
        let (old_key, bundle) = opened.map_or((None, None), |(key, bundle)| (Some(key), bundle));
        let mut ring = keys.ring.lock_any();
        let mut part = ring.account().cloned().unwrap_or_default();
        let before = part.clone();
        // A backup from before is locked with the recovery key it was sealed with; one just
        // started at registration knows its password lock only from the outside.
        if let Some(BackupKey::Recovery(key)) = &old_key {
            part.recovery = Some(LockKey::of_recovery(key, keys.me).public());
        }
        let typed = openers.unlock.map(|u| LockKey::of_password(u).public());
        let just_started = bundle.is_none() && old_locks.password.is_some();
        if old_locks.relock || (just_started && typed.is_some()) {
            part.password = typed;
        }
        match change.password {
            Lock::Keep => {}
            Lock::Set(unlock) => part.password = Some(LockKey::of_password(unlock).public()),
            Lock::Remove => part.password = None,
        }
        match change.recovery {
            Lock::Keep => {}
            Lock::Set(key) => {
                part.recovery = Some(LockKey::of_recovery(key, keys.me).public());
            }
            Lock::Remove => part.recovery = None,
        }
        if change.new_inbox || !ring.has_inbox(&part) {
            part.inbox = Some(ring.new_inbox());
        }
        // Whoever can open an old lock must not be able to read what comes from now on.
        let dropped = |old: &Option<String>, new: &Option<String>| old.is_some() && old != new;
        let account_key = match old_key {
            Some(BackupKey::Account(key))
                if change.with_password.is_none_or(|p| p.keep_sessions)
                    && !change.new_inbox
                    && !dropped(&before.password, &part.password)
                    && !dropped(&before.recovery, &part.recovery) =>
            {
                Some(key)
            }
            _ => None,
        };
        let fresh = account_key.is_none();
        let account_key = account_key.unwrap_or_else(AccountKey::generate);
        let lock = |public: &Option<String>, old: &Option<String>| match (public, old) {
            // Started here, but this device forgot what locks it: the lock itself still works.
            (None, Some(old)) if !fresh && just_started => Ok(Some(old.clone())),
            (None, _) => Ok(None),
            (Some(_), Some(old)) if !fresh => Ok(Some(old.clone())),
            (Some(public), _) => LockKey::seal(public, &account_key).map(Some),
        };
        let locks = KeyLocks {
            password: lock(&part.password, &old_locks.password).map_err(encryption)?,
            recovery: lock(&part.recovery, &old_locks.recovery).map_err(encryption)?,
            relock: old_locks.relock && part.password.is_none(),
        };
        ring.set_account(Some(part));
        let mine = ring.export(&keys.identity, keys.me);
        drop(ring);
        let same = !fresh && locks == *old_locks && bundle.is_some_and(|b| b.covers(&mine));
        let data = if same {
            None
        } else {
            Some(account_key.seal(&mine).map_err(encryption)?)
        };
        Ok(Next {
            key: BackupKey::Account(account_key),
            locks: Some(locks),
            data,
        })
    }

    /// Lists the account's own key pair among my devices, so what is written while all of them
    /// are signed out is sealed for it.
    async fn publish_inbox(&self, inst: &str, keys: &AccountKeys) {
        if !self.has_easy_sign_in(inst) {
            return;
        }
        let request = {
            let ring = keys.ring.lock_any();
            ring.inbox().map(|inbox| inbox.registration(keys.me))
        };
        let Some(mut request) = request else {
            return;
        };
        request.account = true;
        request.vouch = Some(keys.identity.vouch(keys.me, &request.device_id));
        if let Ok(rest) = self.rest(inst)
            && let Err(err) = rest.register_device(&request).await
        {
            tracing::warn!("could not publish the account's own keys: {err}");
        }
    }

    /// The keys changed: the backup, if there is one, follows a few seconds later.
    pub(crate) fn backup_soon(&self, inst: &str) {
        self.backup_after(inst, BACKUP_AFTER, 0);
    }

    fn backup_after(&self, inst: &str, wait: Duration, failures: u32) {
        let serial = {
            let mut serials = self.backups().serial.lock_any();
            let serial = serials.entry(inst.to_owned()).or_default();
            *serial += 1;
            *serial
        };
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if core.backups().serial.lock_any().get(&inst) == Some(&serial) {
                core.follow_backup(&inst, failures).await;
            }
        });
    }

    /// Brings the backup up to date if this device can open it, and tries again later if that
    /// fails. A key that is no longer the account's is dropped, never used to write.
    async fn follow_backup(&self, inst: &str, failures: u32) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let _one = self.backups().changing.lock().await;
        let kept = self.kept_key(inst, keys.me);
        let unlock = self.unlock_secret(inst);
        if kept.is_none() && unlock.is_none() {
            return;
        }
        let had_key = kept.is_some();
        let openers = Openers {
            kept,
            unlock: unlock.as_ref(),
            recovery: None,
        };
        let dropped = match self
            .send_backup(inst, &keys, openers, Change::of(Purpose::Follow), &mut 0)
            .await
        {
            Ok(Sent::UpToDate) => return,
            Ok(Sent::Gone) => {
                "The backup of your keys is no longer on the server: it was turned off on another \
                 device. Settings, Privacy can set it up again."
            }
            Ok(Sent::Locked) => {
                "The backup of your keys was locked anew on another device. Enter your password or \
                 the new recovery key in Settings, Privacy to keep backing up from this device."
            }
            Err(err) => {
                tracing::warn!("could not update the key backup: {err}");
                self.backups()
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
        // A device that never had it has nothing to be told: the front end offers to bring keys.
        if had_key {
            self.forget_key(inst, keys.me);
            self.emit(CoreEvent::Error(dropped.to_owned()));
        }
    }

    /// After `ready`: opens the backup with the password just typed, sends what an earlier run
    /// could not, or learns whether there is a backup.
    pub(crate) async fn catch_up_backup(&self, inst: &str) {
        if !self.can_recover_keys(inst) {
            return;
        }
        if self.key_status(inst).here || self.unlock_secret(inst).is_some() {
            self.follow_backup(inst, 0).await;
        } else if let Ok(rest) = self.rest(inst)
            && let Ok(backup) = rest.key_backup().await
        {
            let locks = backup.as_ref().and_then(|b| b.locks.as_ref());
            self.note_backup(inst, locks, backup.is_some());
        }
    }
}

/// Why a password is not sent to a server that asks for it.
pub(crate) const PASSWORD_ASKED: &str = "This server asks for your password itself, although your account stopped sending it. That is \
     what a server would do to read your messages, so nothing was sent. Ask whoever runs it.";

pub(crate) async fn derive(password: &str, kdf: &PasswordKdf) -> Result<password::Secrets> {
    password::derive(password, kdf)
        .await
        .map_err(CoreError::Refused)
}

/// What the backup becomes.
struct Next {
    key: BackupKey,
    locks: Option<KeyLocks>,
    data: Option<String>,
}

/// The backup on a server from before easy sign-in: sealed with the recovery key itself.
fn legacy_backup(
    keys: &AccountKeys,
    opened: Option<(BackupKey, Option<KeyBundle>)>,
    change: &Change<'_>,
) -> Result<Next> {
    let (old, bundle) = opened.map_or((None, None), |(key, bundle)| (Some(key), bundle));
    let set = match change.recovery {
        Lock::Set(key) => Some(key.clone()),
        _ => None,
    };
    let (key, same_key) = match (set, old) {
        (Some(key), Some(BackupKey::Recovery(old))) => {
            let same = *key.to_text() == *old.to_text();
            (key, same)
        }
        (Some(key), _) => (key, false),
        (None, Some(BackupKey::Recovery(old))) => (old, true),
        _ => return Err(encryption("this server needs an update for that")),
    };
    let mine = keys.ring.lock_any().export(&keys.identity, keys.me);
    let data = if same_key && bundle.is_some_and(|b| b.covers(&mine)) {
        None
    } else {
        Some(key.seal(&mine).map_err(encryption)?)
    };
    Ok(Next {
        key: BackupKey::Recovery(key),
        locks: None,
        data,
    })
}
