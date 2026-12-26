//! Voice end-to-end encryption (docs/e2ee.md): handing my sender key to everyone in the room
//! and taking theirs, a new key whenever who is in the room changes.

use super::*;

/// How often who is in the room is compared with who has my sender key.
pub(super) const REKEY_CHECK: Duration = Duration::from_millis(250);
/// A new sender key goes around this long before it is used, so nobody misses packets.
pub(super) const REKEY_SWITCH: Duration = Duration::from_millis(300);
/// How long a failed key hand-out waits before trying again.
pub(super) const REKEY_RETRY: Duration = Duration::from_secs(2);

/// Which videos of a participant I receive.
fn watched_of(s: &Session, from: u16) -> Vec<VideoSource> {
    let screen = (s.watching.contains_key(&from)).then_some(VideoSource::Screen);
    let camera = (s.watching_cameras.contains_key(&from)).then_some(VideoSource::Camera);
    screen.into_iter().chain(camera).collect()
}

impl Core {
    /// Hands out a new sender key when who is in the room (or anyone's devices) changed. So someone
    /// who leaves cannot follow what comes after, and someone who joins cannot read what came before.
    /// Only people the gateway also shows in the room get it: a member the server invents on this
    /// stream alone gets nothing, and one it invents on both shows up in everyone's list.
    pub(super) fn check_voice_keys(&self, generation: u64) {
        let Some((inst, channel, epoch, participants, keyed_for)) = self
            .with_session(generation, |s| {
                (!s.rekeying).then(|| {
                    (
                        s.inst.clone(),
                        s.channel,
                        s.key_epoch,
                        s.participants.clone(),
                        s.keyed_for.clone(),
                    )
                })
            })
            .flatten()
        else {
            return;
        };
        let Some(keys) = self.account_keys(&inst) else {
            return;
        };
        let targets: Vec<(u16, Id)> = {
            let store = self.store();
            let Some(s) = store.instance(&inst) else {
                return;
            };
            let mut targets: Vec<(u16, Id)> = participants
                .into_iter()
                .filter(|(_, user)| {
                    s.voice_states
                        .get(user)
                        .is_some_and(|v| v.channel_id == channel)
                })
                .collect();
            targets.sort_unstable();
            targets
        };
        let revision = keys.directory.lock_any().revision();
        if keyed_for.as_ref() == Some(&(targets.clone(), revision)) {
            return;
        }
        self.with_session(generation, |s| s.rekeying = true);
        tokio::spawn(
            self.clone()
                .hand_out_voice_key(generation, epoch, inst, channel, keys, targets),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn hand_out_voice_key(
        self,
        generation: u64,
        epoch: u64,
        inst: InstanceId,
        channel: Id,
        keys: Arc<AccountKeys>,
        targets: Vec<(u16, Id)>,
    ) {
        let users: Vec<Id> = targets.iter().map(|(_, user)| *user).collect();
        if let Err(err) = self
            .fetch_devices(&inst, &keys, &users, DEVICES_MAX_AGE_MS)
            .await
        {
            tracing::warn!("could not ask for the voice room's encryption keys: {err}");
            tokio::time::sleep(REKEY_RETRY).await;
            self.with_session(generation, |s| {
                if s.key_epoch == epoch {
                    s.rekeying = false;
                }
            });
            return;
        }
        let revision = keys.directory.lock_any().revision();
        let (key_generation, seed, first) = {
            let mut crypto = self.voice().crypto.lock_any();
            let first = !crypto.has_key();
            let (key_generation, seed) = crypto.new_key();
            (key_generation, seed, first)
        };
        let mut no_keys = Vec::new();
        for (participant, user) in &targets {
            let devices = keys.directory.lock_any().live_devices(*user);
            if devices.is_empty() {
                no_keys.push(*user);
                continue;
            }
            let sealed = e2ee::seal_voice_key(
                &keys.identity,
                channel,
                keys.me,
                *user,
                &devices,
                key_generation,
                &seed,
            );
            let (Ok(sealed), control) = (
                sealed,
                self.with_session(generation, |s| {
                    (s.key_epoch == epoch).then(|| s.control.clone())
                })
                .flatten(),
            ) else {
                continue;
            };
            let (Some(control), Ok(key)) = (control, serde_json::to_string(&sealed)) else {
                return;
            };
            let _ = control.send(ClientControl::VoiceKey {
                to: *participant,
                key,
            });
        }
        // Those already in the room get a moment to receive it; the very first key has nothing
        // to wait for, since nobody could hear me before it anyway.
        if !first {
            tokio::time::sleep(REKEY_SWITCH).await;
        }
        let still_here = self.with_session(generation, |s| {
            if s.key_epoch != epoch {
                return false;
            }
            s.rekeying = false;
            s.keyed_for = Some((targets, revision));
            s.no_keys = no_keys;
            true
        });
        if still_here == Some(true) {
            self.voice()
                .crypto
                .lock_any()
                .use_key(key_generation, &seed);
            self.emit(CoreEvent::ScreenShares);
        }
    }

    /// Someone's sender key arrived: checked against the devices pinned for them.
    pub(super) async fn receive_voice_key(self, generation: u64, from: u16, key: String) {
        let Some((inst, channel, sender, watching)) = self
            .with_session(generation, |s| {
                s.participants
                    .get(&from)
                    .map(|user| (s.inst.clone(), s.channel, *user, watched_of(s, from)))
            })
            .flatten()
        else {
            return;
        };
        let Ok(key) = serde_json::from_str::<hermes_proto::e2ee::VoiceKey>(&key) else {
            return;
        };
        let Some(keys) = self.account_keys(&inst) else {
            return;
        };
        let known = keys
            .directory
            .lock_any()
            .device(sender, &key.device)
            .cloned();
        let device = match known {
            Some(device) => Some(device),
            None => {
                let _ = self.fetch_devices(&inst, &keys, &[sender], 0).await;
                keys.directory
                    .lock_any()
                    .device(sender, &key.device)
                    .cloned()
            }
        };
        let Some(device) = device else {
            tracing::warn!("a voice key from an unknown device of user {sender} was ignored");
            return;
        };
        match e2ee::open_voice_key(&keys.identity, channel, sender, keys.me, &device, &key) {
            Ok(seed) => {
                self.voice()
                    .crypto
                    .lock_any()
                    .add_received(from, key.generation, &seed);
                // The picture could not be read until now.
                for source in watching {
                    self.request_keyframe(sender, source);
                }
                self.emit(CoreEvent::ScreenShares);
            }
            Err(err) => tracing::warn!("a voice key from user {sender} was refused: {err}"),
        }
    }
}
