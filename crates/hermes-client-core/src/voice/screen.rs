//! Screen share transport: my encoded frames out, one QUIC stream each, and other people's in,
//! waiting for a keyframe after a lost frame. Capturing and coding is the UI's job.

use super::*;

/// Own screen share frames waiting to be sent; more are dropped (the next frame should then
/// be a keyframe).
pub(super) const SCREEN_QUEUE: usize = 8;
/// A screen share frame must arrive completely within this time.
pub(super) const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the screen share transport's numbers are logged.
pub(super) const SCREEN_STATS_EVERY: Duration = Duration::from_secs(10);
/// While a share waits for a keyframe here, how often to ask again (the server may have dropped
/// a request that came too soon after another).
pub(super) const KEYFRAME_ASK_GAP: Duration = Duration::from_millis(500);

/// One encoded frame of your own screen share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenFrame {
    pub keyframe: bool,
    pub width: u16,
    pub height: u16,
    /// Milliseconds since the share started.
    pub timestamp: u32,
    /// An H.264 access unit (Annex B).
    pub data: Vec<u8>,
}

/// A frame of someone else's screen share, for the UI's decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFrame {
    pub inst: InstanceId,
    pub user: Id,
    pub header: VideoHeader,
    /// The H.264 access unit.
    pub data: Vec<u8>,
    /// When the frame had arrived completely (to measure how long it waits for the decoder).
    pub received: Instant,
}

impl Core {
    /// Starts sharing my screen in my voice room; frames go in with [`Core::send_screen_frame`].
    /// The server refuses without `STREAM` (the error arrives as [`CoreEvent::Error`]).
    pub fn start_screen_share(&self) -> Result<()> {
        let control = {
            let mut state = self.voice().state();
            let session = state
                .session
                .as_mut()
                .filter(|s| s.connected_once)
                .ok_or_else(|| CoreError::Refused("Join a voice channel first".into()))?;
            session.my_share = true;
            session.my_watchers = None;
            session.control.clone()
        };
        let _ = control.send(ClientControl::ShareStart {});
        self.emit(CoreEvent::ScreenShares);
        Ok(())
    }

    pub fn stop_screen_share(&self) {
        let control = {
            let mut state = self.voice().state();
            state.session.as_mut().filter(|s| s.my_share).map(|s| {
                s.my_share = false;
                s.my_watchers = None;
                s.control.clone()
            })
        };
        if let Some(control) = control {
            let _ = control.send(ClientControl::ShareStop {});
            self.emit(CoreEvent::ScreenShares);
        }
    }

    /// Whether my own screen share runs.
    pub fn sharing_screen(&self) -> bool {
        self.voice()
            .state()
            .session
            .as_ref()
            .is_some_and(|s| s.my_share)
    }

    /// How many watch my screen share; `None` while not sharing or when the server does not
    /// tell (an older one: assume someone does).
    pub fn share_watchers(&self) -> Option<u16> {
        self.voice()
            .state()
            .session
            .as_ref()
            .filter(|s| s.my_share)
            .and_then(|s| s.my_watchers)
    }

    /// The others in my voice room who share their screen.
    pub fn screen_sharers(&self) -> Vec<(InstanceId, Id)> {
        let state = self.voice().state();
        let Some(s) = state.session.as_ref() else {
            return Vec::new();
        };
        let mut users: Vec<(InstanceId, Id)> = s
            .sharing
            .iter()
            .filter_map(|pid| s.participants.get(pid))
            .map(|&user| (s.inst.clone(), user))
            .collect();
        users.sort();
        users
    }

    /// Receives exactly these users' screen shares (others in my room); the rest are stopped.
    pub fn watch_screens(&self, users: &[Id]) {
        let mut state = self.voice().state();
        let Some(s) = state.session.as_mut() else {
            return;
        };
        let wanted: HashSet<u16> = s
            .participants
            .iter()
            .filter(|(pid, user)| users.contains(user) && s.sharing.contains(pid))
            .map(|(&pid, _)| pid)
            .collect();
        // Their share volumes are looked up after the state lock is released.
        let mut started = Vec::new();
        for &pid in wanted.difference(&s.watching) {
            let _ = s.control.send(ClientControl::Watch {
                participant_id: pid,
                watching: true,
            });
            if let Some(&user) = s.participants.get(&pid) {
                started.push((pid, user));
            }
        }
        for &pid in s.watching.difference(&wanted) {
            let _ = s.control.send(ClientControl::Watch {
                participant_id: pid,
                watching: false,
            });
            self.voice().engine.remove_share(pid);
        }
        s.watching = wanted;
        let inst = s.inst.clone();
        drop(state);
        let volumes = lock(&self.voice().volumes);
        for (pid, user) in started {
            self.voice()
                .engine
                .set_share_volume(pid, volumes.get_share(&inst, user));
        }
    }

    /// Whether the voice server forwards screen share sound (newer servers do).
    pub fn share_audio_supported(&self) -> bool {
        self.voice()
            .state()
            .session
            .as_ref()
            .is_some_and(|s| s.share_audio)
    }

    /// The volume of `user`'s screen share sound, 0–2.
    pub fn share_volume(&self, inst: &str, user: Id) -> f32 {
        lock(&self.voice().volumes).get_share(inst, user)
    }

    /// A slider position (see [`hermes_audio::volume_gain`]), saved in `user_volumes.toml` like
    /// [`Core::set_user_volume`].
    pub fn set_share_volume(&self, inst: &str, user: Id, volume: f32) -> Result<()> {
        let volume = lock(&self.voice().volumes).set_share_unsaved(inst, user, volume);
        if let Some(pid) = self.participant_of(inst, user) {
            self.voice().engine.set_share_volume(pid, volume);
        }
        Ok(self.voice().save_volumes()?)
    }

    /// The picture of `user`'s share broke (a lost frame): ask them for a keyframe.
    pub fn request_keyframe(&self, user: Id) {
        let state = self.voice().state();
        let Some(s) = state.session.as_ref() else {
            return;
        };
        if let Some((&pid, _)) = s.participants.iter().find(|(_, u)| **u == user) {
            let _ = s.control.send(ClientControl::RequestKeyframe {
                participant_id: pid,
            });
        }
    }

    /// Sends one 20 ms frame of my screen share's sound (already Opus, stereo). Dropped while not
    /// sharing, when the server does not forward share sound, or before there is a key.
    pub fn send_share_sound(&self, opus: &[u8], level: f32) {
        if !self.sharing_screen() || !self.share_audio_supported() {
            return;
        }
        let Some(conn) = lock(&self.voice().link).clone() else {
            return;
        };
        let (sequence, timestamp) = {
            let mut next = lock(&self.voice().share_sound);
            let now = *next;
            *next = (
                now.0.wrapping_add(1),
                now.1.wrapping_add(voice::FRAME_SAMPLES),
            );
            now
        };
        let header = hermes_proto::voice::AudioHeader {
            voice_active: true,
            sender_id: 0,
            timestamp,
            sequence,
            audio_level: voice::audio_level(level),
        };
        let datagram = header.encode_as(AudioKind::Share, opus);
        let sealed = self.voice().crypto.lock_any().seal_audio(&datagram);
        if let Some(sealed) = sealed {
            let _ = conn.send_datagram(sealed.into());
        }
    }

    /// Queues one frame of my screen share. `false` when it was dropped (no share, or the
    /// connection is behind): the next frame should be a keyframe.
    pub fn send_screen_frame(&self, frame: ScreenFrame) -> bool {
        if !self.sharing_screen()
            || frame.data.len() + voice::VIDEO_HEADER_LEN > voice::MAX_VIDEO_FRAME
        {
            return false;
        }
        let Some(out) = lock(&self.voice().screen_out).clone() else {
            return false;
        };
        let header = VideoHeader {
            keyframe: frame.keyframe,
            sender_id: 0,
            width: frame.width,
            height: frame.height,
            timestamp: frame.timestamp,
        };
        let sealed = self
            .voice()
            .crypto
            .lock_any()
            .seal_video(&header.encode(), &frame.data);
        // Nothing leaves in clear.
        let Some(data) = sealed else {
            return false;
        };
        if data.len() > voice::MAX_VIDEO_FRAME {
            return false;
        }
        out.try_send(data).is_ok()
    }

    /// Where others' screen share frames go (the UI's decoder). Frames are dropped while it is
    /// full.
    pub fn set_screen_sink(&self, sink: mpsc::Sender<RemoteFrame>) {
        *lock(&self.voice().screen_sink) = Some(sink);
    }

    /// Reads screen share frames from the server, one stream at a time (in order), and hands
    /// those of watched sharers to the sink.
    pub(super) async fn read_screen(self, conn: quinn::Connection, generation: u64) {
        let mut stats = TransportStats::new("received");
        let mut holes: HashMap<u16, Instant> = HashMap::new();
        loop {
            let Ok(mut stream) = conn.accept_uni().await else {
                return;
            };
            let begin = Instant::now();
            let read =
                tokio::time::timeout(FRAME_TIMEOUT, stream.read_to_end(voice::MAX_VIDEO_FRAME))
                    .await;
            let Ok(Ok(data)) = read else {
                stats.failed += 1;
                // Whose frame it was is unknown: every watched share may have a hole now.
                let watched = self.with_session(generation, |s| {
                    s.watching
                        .iter()
                        .filter_map(|id| Some((*id, *s.participants.get(id)?)))
                        .collect::<Vec<_>>()
                });
                for (sender, user) in watched.unwrap_or_default() {
                    holes.insert(sender, Instant::now());
                    self.request_keyframe(user);
                }
                continue;
            };
            let Ok(header) = VideoHeader::decode(&data) else {
                stats.failed += 1;
                continue;
            };
            stats.frame(data.len(), header.keyframe, begin.elapsed());
            let who = self.with_session(generation, |s| {
                s.watching
                    .contains(&header.sender_id)
                    .then(|| s.participants.get(&header.sender_id).copied())
                    .flatten()
                    .map(|user| (s.inst.clone(), user))
            });
            let Some(Some((inst, user))) = who else {
                stats.skipped += 1;
                continue;
            };
            // The server filled in the sender; that field is not part of what was sealed.
            let opened = data
                .first_chunk::<{ voice::VIDEO_HEADER_LEN }>()
                .and_then(|clear| {
                    self.voice().crypto.lock_any().open_video(
                        header.sender_id,
                        clear,
                        &data[voice::VIDEO_HEADER_LEN..],
                    )
                });
            let Some(opened) = opened else {
                stats.skipped += 1;
                continue;
            };
            match past_hole(
                &mut holes,
                header.sender_id,
                header.keyframe,
                Instant::now(),
            ) {
                PastHole::Pass => {}
                PastHole::Skip => {
                    stats.skipped += 1;
                    continue;
                }
                PastHole::SkipAndAsk => {
                    stats.skipped += 1;
                    self.request_keyframe(user);
                    continue;
                }
            }
            let sink = lock(&self.voice().screen_sink).clone();
            if let Some(sink) = sink {
                let frame = RemoteFrame {
                    inst,
                    user,
                    header,
                    data: opened,
                    received: Instant::now(),
                };
                if sink.try_send(frame).is_err() {
                    stats.skipped += 1;
                    holes.insert(header.sender_id, Instant::now());
                    self.request_keyframe(user);
                }
            }
            stats.maybe_log();
        }
    }
}

/// What to do with a frame of a share that may have lost frames here.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PastHole {
    /// Hand it to the decoder.
    Pass,
    /// A frame is missing before it, so it would only draw garbage.
    Skip,
    /// The same, and it is time to ask for a keyframe again.
    SkipAndAsk,
}

/// Decides for one frame of `sender`. `holes` holds the sharers who lost a frame here and when a
/// keyframe was last asked of them; their pictures wait for that keyframe, as the server's
/// `resync` does for frames lost before they get here.
pub(super) fn past_hole(
    holes: &mut HashMap<u16, Instant>,
    sender: u16,
    keyframe: bool,
    now: Instant,
) -> PastHole {
    if keyframe {
        holes.remove(&sender);
        return PastHole::Pass;
    }
    match holes.get_mut(&sender) {
        None => PastHole::Pass,
        Some(asked) if now.duration_since(*asked) >= KEYFRAME_ASK_GAP => {
            *asked = now;
            PastHole::SkipAndAsk
        }
        Some(_) => PastHole::Skip,
    }
}

/// The screen share transport's numbers in one direction, logged every [`SCREEN_STATS_EVERY`]
/// while frames flow: together with the server's and the encoder's lines they show where a
/// share loses time.
pub(super) struct TransportStats {
    what: &'static str,
    since: Instant,
    frames: u32,
    keyframes: u32,
    bytes: u64,
    /// Time from a frame's stream being opened (or accepted) to its last byte.
    total: Duration,
    slowest: Duration,
    /// Received but not handed on (not watched, or the decoder's queue was full).
    skipped: u32,
    /// Streams that failed, timed out or carried an invalid header.
    failed: u32,
}

impl TransportStats {
    pub(super) fn new(what: &'static str) -> Self {
        TransportStats {
            what,
            since: Instant::now(),
            frames: 0,
            keyframes: 0,
            bytes: 0,
            total: Duration::ZERO,
            slowest: Duration::ZERO,
            skipped: 0,
            failed: 0,
        }
    }

    pub(super) fn frame(&mut self, bytes: usize, keyframe: bool, took: Duration) {
        self.frames += 1;
        self.keyframes += u32::from(keyframe);
        self.bytes += bytes as u64;
        self.total += took;
        self.slowest = self.slowest.max(took);
    }

    pub(super) fn maybe_log(&mut self) {
        let elapsed = self.since.elapsed();
        if elapsed < SCREEN_STATS_EVERY {
            return;
        }
        let secs = elapsed.as_secs_f64();
        tracing::info!(
            "screen share transport ({}): {:.1} fps ({} keyframes), {:.0} kbit/s, {:.1} ms per \
             frame on the wire (slowest {:.1} ms), {} not handed on, {} failed",
            self.what,
            f64::from(self.frames) / secs,
            self.keyframes,
            self.bytes as f64 * 8.0 / 1000.0 / secs,
            self.total.as_secs_f64() * 1000.0 / f64::from(self.frames.max(1)),
            self.slowest.as_secs_f64() * 1000.0,
            self.skipped,
            self.failed,
        );
        *self = TransportStats::new(self.what);
    }
}

/// Writes my screen share frames, one unidirectional stream each, in order.
pub(super) async fn write_screen(conn: quinn::Connection, mut frames: mpsc::Receiver<Vec<u8>>) {
    let mut stats = TransportStats::new("sent");
    while let Some(frame) = frames.recv().await {
        let begin = Instant::now();
        let Ok(mut stream) = conn.open_uni().await else {
            return;
        };
        if stream.write_all(&frame).await.is_ok() {
            let _ = stream.finish();
            let keyframe = VideoHeader::decode(&frame).is_ok_and(|h| h.keyframe);
            stats.frame(frame.len(), keyframe, begin.elapsed());
        } else {
            stats.failed += 1;
        }
        stats.maybe_log();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_that_lost_a_frame_waits_for_a_keyframe() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut holes = HashMap::new();
        // Nothing lost: everything passes.
        assert_eq!(past_hole(&mut holes, 1, false, at(0)), PastHole::Pass);

        holes.insert(1, at(0));
        assert_eq!(past_hole(&mut holes, 1, false, at(100)), PastHole::Skip);
        // Other sharers are not affected.
        assert_eq!(past_hole(&mut holes, 2, false, at(100)), PastHole::Pass);
        // Asks again now and then, not for every frame.
        assert_eq!(
            past_hole(&mut holes, 1, false, at(500)),
            PastHole::SkipAndAsk
        );
        assert_eq!(past_hole(&mut holes, 1, false, at(600)), PastHole::Skip);
        // The keyframe ends the wait.
        assert_eq!(past_hole(&mut holes, 1, true, at(700)), PastHole::Pass);
        assert_eq!(past_hole(&mut holes, 1, false, at(720)), PastHole::Pass);
    }
}
