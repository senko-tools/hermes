//! Keeping an account's keys when a device is lost (docs/e2ee.md, "Keeping your keys"): an
//! optional recovery key, whose sealed backup the server keeps, and links that move the keys
//! from a device I still have. The cryptography is in [`crate::key_transfer`].

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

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

    /// A new recovery key, as shown: nothing is kept until [`Self::turn_on_recovery_key`].
    pub fn new_recovery_key() -> String {
        RecoveryKey::generate().to_text().to_string()
    }

    /// Keeps `text` (from [`Self::new_recovery_key`]) on this device and sends the backup.
    pub async fn turn_on_recovery_key(&self, inst: &str, text: &str) -> Result<()> {
        let key = RecoveryKey::parse(text).ok_or_else(|| encryption("not a recovery key"))?;
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        self.tokens()
            .set(inst, &slot(keys.me), &key.to_text())
            .map_err(|err| encryption(format!("could not keep the recovery key: {err}")))?;
        self.send_backup(inst, &keys, &key).await
    }

    /// Forgets the recovery key here and deletes the backup on the server.
    pub async fn turn_off_recovery_key(&self, inst: &str) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        self.rest(inst)?.delete_key_backup().await?;
        let _ = self.tokens().delete(inst, &slot(keys.me));
        self.inner.recovery.backed_up.lock_any().remove(inst);
        self.changed(inst, [Changed::Me]);
        Ok(())
    }

    /// Opens my backup with `text`, takes its keys and opens what could not be read. Keeps the
    /// key here, so the backup follows this device too. How many keys were new.
    pub async fn restore_with_recovery_key(&self, inst: &str, text: &str) -> Result<usize> {
        let key = RecoveryKey::parse(text).ok_or_else(|| {
            encryption("That is not a whole recovery key: it has 52 letters and digits")
        })?;
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let backup = self
            .rest(inst)?
            .key_backup()
            .await?
            .ok_or_else(|| encryption("There is no backup of your keys on this server"))?;
        let bundle = key
            .open(keys.me, &backup.data)
            .map_err(|_| encryption("That recovery key does not open your backup"))?;
        let new = keys.ring.lock_any().import(&bundle, &keys.identity);
        drop(bundle);
        let _ = self.tokens().set(inst, &slot(keys.me), &key.to_text());
        self.send_backup(inst, &keys, &key).await?;
        self.reopen_unreadable(inst);
        Ok(new)
    }

    async fn send_backup(&self, inst: &str, keys: &AccountKeys, key: &RecoveryKey) -> Result<()> {
        let sealed = {
            let bundle = keys.ring.lock_any().export(&keys.identity, keys.me);
            key.seal(&bundle).map_err(encryption)?
        };
        let stored = self.rest(inst)?.put_key_backup(sealed).await?;
        self.inner
            .recovery
            .backed_up
            .lock_any()
            .insert(inst.to_owned(), stored.updated_at);
        self.changed(inst, [Changed::Me]);
        Ok(())
    }

    /// The keys changed: with a recovery key on, the backup follows a few seconds later.
    pub(crate) fn backup_soon(&self, inst: &str) {
        let serial = {
            let mut serials = self.inner.recovery.backup_serial.lock_any();
            let serial = serials.entry(inst.to_owned()).or_default();
            *serial += 1;
            *serial
        };
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(BACKUP_AFTER).await;
            let last = core.inner.recovery.backup_serial.lock_any().get(&inst) == Some(&serial);
            let Some(keys) = core.account_keys(&inst) else {
                return;
            };
            let Some(key) = core.recovery_key(&inst, keys.me) else {
                return;
            };
            if last && let Err(err) = core.send_backup(&inst, &keys, &key).await {
                tracing::warn!("could not update the key backup: {err}");
            }
        });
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
            Err(err) if err.code() != Some(hermes_proto::ErrorCode::NotFound) => Err(err.into()),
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
