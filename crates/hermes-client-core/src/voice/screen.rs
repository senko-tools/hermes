//! Screen share transport: my encoded frames out, one QUIC stream each, and other people's in,
//! waiting for a keyframe after a lost frame. Capturing and coding is the UI's job.

use super::*;

/// Own screen share frames waiting to be sent; more are dropped (the next frame should then
/// be a keyframe).
pub(super) const SCREEN_QUEUE: usize = 8;
/// A sealed frame of my share on its way to the writer, with its [`SendTrack`] id.
pub(super) type QueuedFrame = (u64, Vec<u8>);
/// A screen share frame must arrive completely within this time.
pub(super) const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the screen share transport's numbers are logged.
pub(super) const SCREEN_STATS_EVERY: Duration = Duration::from_secs(10);
/// While a share waits for a keyframe here, how often to ask again (the server may have dropped
/// a request that came too soon after another).
pub(super) const KEYFRAME_ASK_GAP: Duration = Duration::from_millis(500);

/// One encoded frame of your own screen share or camera.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScreenFrame {
    /// My screen or my camera.
    pub source: VideoSource,
    pub keyframe: bool,
    /// The encoder keeps this frame as its long-term reference.
    pub reference: bool,
    /// The frame refers to nothing older than the last reference frame.
    pub recovery: bool,
    /// A frame of the low layer.
    pub low: bool,
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    /// Milliseconds since the share started.
    pub timestamp: u32,
    /// One access unit of `codec` (Annex B for H.264 and HEVC).
    pub data: Vec<u8>,
}

/// What my screen share can send, told to the server when it starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShareCaps {
    /// A low layer, while someone watches it.
    pub low_layer: bool,
    /// Codecs for the full layer besides H.264.
    pub encodes: Vec<VideoCodec>,
}

/// Who wants what of my screen share (from the server's `share_watchers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShareDemand {
    /// How many watch; `None` until the server says (an older one never does: assume someone).
    pub watchers: Option<u16>,
    /// How many of them watch the low layer; `None` from a server that knows no layers.
    pub low: Option<u16>,
    /// The codec the full layer should be in.
    pub codec: VideoCodec,
}

impl ShareDemand {
    /// Someone watches the full layer (or the server knows no layers and nobody said none).
    pub fn wants_high(&self) -> bool {
        match (self.watchers, self.low) {
            (Some(all), Some(low)) => all > low,
            (Some(all), None) => all > 0,
            (None, _) => true,
        }
    }

    pub fn wants_low(&self) -> bool {
        self.low.is_some_and(|n| n > 0)
    }
}

/// Video frame streams' priority: below the control stream's (0).
const VIDEO_PRIORITY: i32 = -1;

/// A frame of someone else's screen share or camera, for the UI's decoder.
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
    pub fn start_screen_share(&self, caps: ShareCaps) -> Result<()> {
        let control = {
            let mut state = self.voice().state();
            let session = state
                .session
                .as_mut()
                .filter(|s| s.connected_once)
                .ok_or_else(|| CoreError::Refused("Join a voice channel first".into()))?;
            session.my_share = true;
            session.my_watchers = None;
            session.my_low = None;
            session.my_codec = VideoCodec::H264;
            session.my_caps = caps.clone();
            session.control.clone()
        };
        let _ = control.send(ClientControl::ShareStart {
            low_layer: caps.low_layer,
            encodes: caps.encodes,
        });
        self.emit(CoreEvent::ScreenShares);
        Ok(())
    }

    /// My running share can send something else than it said at the start (its hardware
    /// encoder failed: no low layer, H.264 only).
    pub fn set_share_caps(&self, caps: ShareCaps) {
        let control = self
            .voice()
            .state()
            .session
            .as_mut()
            .filter(|s| s.my_share)
            .map(|s| {
                s.my_caps = caps.clone();
                s.control.clone()
            });
        if let Some(control) = control {
            let _ = control.send(ClientControl::ShareStart {
                low_layer: caps.low_layer,
                encodes: caps.encodes,
            });
        }
    }

    /// The screen share codecs this device decodes besides H.264, told to the voice server
    /// when joining.
    pub fn set_video_decoders(&self, decodes: Vec<VideoCodec>) {
        self.voice().state().decodes = decodes;
    }

    /// Who wants what of my share; the default while not sharing.
    pub fn share_demand(&self) -> ShareDemand {
        self.voice()
            .state()
            .session
            .as_ref()
            .filter(|s| s.my_share)
            .map(|s| ShareDemand {
                watchers: s.my_watchers,
                low: s.my_low,
                codec: s.my_codec,
            })
            .unwrap_or_default()
    }

    pub fn stop_screen_share(&self) {
        let control = {
            let mut state = self.voice().state();
            state.session.as_mut().filter(|s| s.my_share).map(|s| {
                s.my_share = false;
                s.my_watchers = None;
                s.my_low = None;
                s.control.clone()
            })
        };
        if let Some(control) = control {
            let _ = control.send(ClientControl::ShareStop {});
            self.emit(CoreEvent::ScreenShares);
        }
    }

    /// Ends my share for a reason that is not the user's own, and tells them.
    pub fn end_screen_share(&self, why: &str) {
        if self.sharing_screen() {
            self.stop_screen_share();
            self.emit(CoreEvent::Info(why.to_owned()));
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

    /// Receives exactly these users' screen shares (others in my room), each of the layer
    /// given; the rest are stopped.
    pub fn watch_screens(&self, users: &[(Id, VideoLayer)]) {
        let mut state = self.voice().state();
        let Some(s) = state.session.as_mut() else {
            return;
        };
        let wanted: HashMap<u16, VideoLayer> = s
            .participants
            .iter()
            .filter(|(pid, _)| s.sharing.contains(pid))
            .filter_map(|(&pid, user)| {
                let (_, layer) = users.iter().find(|(u, _)| u == user)?;
                Some((pid, *layer))
            })
            .collect();
        // Their share volumes are looked up after the state lock is released.
        let mut started = Vec::new();
        for (&pid, &layer) in &wanted {
            let before = s.watching.get(&pid).copied();
            if before == Some(layer) {
                continue;
            }
            let _ = s.control.send(ClientControl::Watch {
                participant_id: pid,
                watching: true,
                layer,
            });
            if before.is_none()
                && let Some(&user) = s.participants.get(&pid)
            {
                started.push((pid, user));
            }
        }
        for &pid in s.watching.keys() {
            if wanted.contains_key(&pid) {
                continue;
            }
            let _ = s.control.send(ClientControl::Watch {
                participant_id: pid,
                watching: false,
                layer: VideoLayer::High,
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

    /// Whether the voice server forwards cameras (newer servers do).
    pub fn cameras_supported(&self) -> bool {
        (self.voice().state().session.as_ref()).is_some_and(|s| s.cameras)
    }

    /// Turns my camera on in my voice room; frames go in with [`Core::send_screen_frame`]. The
    /// server refuses without `STREAM` (the error arrives as [`CoreEvent::Error`]).
    pub fn start_camera(&self) -> Result<()> {
        {
            let mut state = self.voice().state();
            let session = (state.session.as_mut())
                .filter(|s| s.connected_once)
                .ok_or_else(|| CoreError::Refused("Join a voice channel first".into()))?;
            if !session.cameras {
                return Err(CoreError::Refused(
                    "This server does not know cameras yet: it needs an update".into(),
                ));
            }
            session.my_camera = true;
            session.camera_demand = ShareDemand::default();
            let _ = (session.control).send(ClientControl::CameraStart { low_layer: true });
        }
        self.emit(CoreEvent::ScreenShares);
        Ok(())
    }

    pub fn stop_camera(&self) {
        {
            let mut state = self.voice().state();
            let Some(session) = state.session.as_mut().filter(|s| s.my_camera) else {
                return;
            };
            session.my_camera = false;
            session.camera_demand = ShareDemand::default();
            let _ = session.control.send(ClientControl::CameraStop {});
        }
        self.emit(CoreEvent::ScreenShares);
    }

    /// Whether my own camera is on for others.
    pub fn camera_on(&self) -> bool {
        (self.voice().state().session.as_ref()).is_some_and(|s| s.my_camera)
    }

    /// Who watches my camera; the default while it is off.
    pub fn camera_demand(&self) -> ShareDemand {
        (self.voice().state().session.as_ref())
            .filter(|s| s.my_camera)
            .map(|s| s.camera_demand)
            .unwrap_or_default()
    }

    /// The others in my voice room whose camera is on.
    pub fn cameras(&self) -> Vec<(InstanceId, Id)> {
        let state = self.voice().state();
        let Some(s) = state.session.as_ref() else {
            return Vec::new();
        };
        let mut users: Vec<(InstanceId, Id)> = (s.filming.iter())
            .filter_map(|pid| Some((s.inst.clone(), *s.participants.get(pid)?)))
            .collect();
        users.sort();
        users
    }

    /// Receives exactly these users' cameras, each of the layer given; the rest are stopped.
    pub fn watch_cameras(&self, users: &[(Id, VideoLayer)]) {
        let mut state = self.voice().state();
        let Some(s) = state.session.as_mut() else {
            return;
        };
        let wanted: HashMap<u16, VideoLayer> = (s.participants.iter())
            .filter(|(pid, _)| s.filming.contains(pid))
            .filter_map(|(&pid, user)| {
                let (_, layer) = users.iter().find(|(u, _)| u == user)?;
                Some((pid, *layer))
            })
            .collect();
        for (&participant_id, &layer) in &wanted {
            if s.watching_cameras.get(&participant_id) != Some(&layer) {
                let _ = s.control.send(ClientControl::WatchCamera {
                    participant_id,
                    watching: true,
                    layer,
                });
            }
        }
        for &participant_id in s.watching_cameras.keys() {
            if !wanted.contains_key(&participant_id) {
                let _ = s.control.send(ClientControl::WatchCamera {
                    participant_id,
                    watching: false,
                    layer: VideoLayer::High,
                });
            }
        }
        s.watching_cameras = wanted;
    }

    /// Whether my camera should skip a frame: its own wait too long, or my screen share's do, which
    /// goes first.
    pub fn camera_should_wait(&self, frame_interval: Duration) -> bool {
        let now = Instant::now();
        let Some(rtt) = lock(&self.voice().link).as_ref().map(|c| c.rtt()) else {
            return true;
        };
        let behind = |track: &Mutex<SendTrack>, every: Duration| {
            let mut stats = lock(track).snapshot(now);
            stats.rtt = rtt;
            stats.behind(every)
        };
        behind(&self.voice().camera_send, frame_interval)
            || (self.sharing_screen() && behind(&self.voice().share_send, Duration::ZERO))
    }

    /// The picture of `user`'s share or camera broke (a lost frame): ask them for a keyframe.
    pub fn request_keyframe(&self, user: Id, source: VideoSource) {
        let state = self.voice().state();
        let Some(s) = state.session.as_ref() else {
            return;
        };
        if let Some((&participant_id, _)) = s.participants.iter().find(|(_, u)| **u == user) {
            let _ = s.control.send(match source {
                VideoSource::Screen => ClientControl::RequestKeyframe { participant_id },
                VideoSource::Camera => ClientControl::RequestCameraKeyframe { participant_id },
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

    /// Queues one frame of my screen share or camera. `false` when it was dropped (no share, or the
    /// connection is behind): the next frame should be a keyframe.
    pub fn send_screen_frame(&self, frame: ScreenFrame) -> bool {
        let on = match frame.source {
            VideoSource::Screen => self.sharing_screen(),
            VideoSource::Camera => self.camera_on(),
        };
        if !on || frame.data.len() + voice::VIDEO_HEADER_LEN > voice::MAX_VIDEO_FRAME {
            return false;
        }
        let Some(out) = lock(&self.voice().screen_out).clone() else {
            return false;
        };
        let header = VideoHeader {
            source: frame.source,
            keyframe: frame.keyframe,
            reference: frame.reference,
            recovery: frame.recovery,
            low: frame.low,
            codec: frame.codec,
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
        let track = match frame.source {
            VideoSource::Screen => &self.voice().share_send,
            VideoSource::Camera => &self.voice().camera_send,
        };
        let id = lock(track).queue(data.len(), Instant::now());
        if out.try_send((id, data)).is_err() {
            lock(track).done(id, Instant::now(), false);
            return false;
        }
        true
    }

    /// How my share's frames are getting out: what is still queued or unacknowledged, how fast
    /// the server acknowledges, and the connection's RTT and losses. `None` while not in voice.
    /// The capture loop holds back encoding while frames wait too long; the stats overlay shows
    /// it.
    pub fn share_send_stats(&self) -> Option<ShareSendStats> {
        let conn = lock(&self.voice().link).clone()?;
        let mut stats = lock(&self.voice().share_send).snapshot(Instant::now());
        let path = conn.stats().path;
        stats.rtt = path.rtt;
        stats.min_rtt = path.min_rtt;
        stats.cwnd = path.cwnd;
        stats.lost_packets = path.lost_packets;
        stats.sent_packets = path.sent_packets;
        Some(stats)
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
        let mut holes: HashMap<(u16, VideoSource), Instant> = HashMap::new();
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
                    let screens = s.watching.keys().map(|id| (*id, VideoSource::Screen));
                    let cameras = s.watching_cameras.keys();
                    (screens.chain(cameras.map(|id| (*id, VideoSource::Camera))))
                        .filter_map(|of| Some((of, *s.participants.get(&of.0)?)))
                        .collect::<Vec<_>>()
                });
                for (of, user) in watched.unwrap_or_default() {
                    holes.insert(of, Instant::now());
                    self.request_keyframe(user, of.1);
                }
                continue;
            };
            let Ok(header) = VideoHeader::decode(&data) else {
                stats.failed += 1;
                continue;
            };
            stats.frame(data.len(), header.keyframe, begin.elapsed());
            let who = self.with_session(generation, |s| {
                match header.source {
                    VideoSource::Screen => &s.watching,
                    VideoSource::Camera => &s.watching_cameras,
                }
                .contains_key(&header.sender_id)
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
                (header.sender_id, header.source),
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
                    self.request_keyframe(user, header.source);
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
                    holes.insert((header.sender_id, header.source), Instant::now());
                    self.request_keyframe(user, header.source);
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
    holes: &mut HashMap<(u16, VideoSource), Instant>,
    sender: (u16, VideoSource),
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

/// Writes my screen share and camera frames, one unidirectional stream each, in order. Each frame
/// stays in its track (by [`VideoSource`]) until the server has acknowledged all of it.
pub(super) async fn write_screen(
    conn: quinn::Connection,
    mut frames: mpsc::Receiver<QueuedFrame>,
    tracks: [Arc<Mutex<SendTrack>>; 2],
) {
    let mut stats = TransportStats::new("sent");
    while let Some((id, frame)) = frames.recv().await {
        let begin = Instant::now();
        let header = VideoHeader::decode(&frame).unwrap_or_default();
        let track = &tracks[header.source as usize];
        let Ok(mut stream) = conn.open_uni().await else {
            lock(track).done(id, Instant::now(), false);
            return;
        };
        // Behind the control stream (keyframe requests, mute changes) when both have data.
        // Voice goes in datagrams, which quinn puts in a packet before any stream data.
        let _ = stream.set_priority(VIDEO_PRIORITY);
        if stream.write_all(&frame).await.is_ok() {
            let _ = stream.finish();
            stats.frame(frame.len(), header.keyframe, begin.elapsed());
            let acked = stream.stopped();
            let track = track.clone();
            tokio::spawn(async move {
                let acked = matches!(acked.await, Ok(None));
                lock(&track).done(id, Instant::now(), acked);
            });
        } else {
            stats.failed += 1;
            lock(track).done(id, Instant::now(), false);
        }
        stats.maybe_log();
    }
}

/// How my share's frames are getting out, for the capture loop and the stats overlay.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ShareSendStats {
    /// Frames queued or on the wire that the server has not acknowledged completely.
    pub in_flight_frames: u32,
    pub in_flight_bytes: u64,
    /// How long the oldest of them has been waiting since it was queued.
    pub oldest_in_flight: Duration,
    /// From queued to acknowledged, on average over the last second.
    pub ack_delay: Duration,
    /// Bits per second the server acknowledged over the last second: what the link carries.
    pub acked_bits_per_sec: u64,
    pub rtt: Duration,
    pub min_rtt: Duration,
    /// The congestion window, in bytes.
    pub cwnd: u64,
    /// Counted since the connection opened.
    pub lost_packets: u64,
    pub sent_packets: u64,
}

impl ShareSendStats {
    /// My frames wait longer than the link needs for them: encoding another one now would
    /// only queue behind them and add lag. Skipping it keeps the picture decodable (no frame
    /// goes missing, the next one simply refers to the last one sent), unlike dropping an
    /// encoded frame, which costs a keyframe. Allows a round trip plus two frames (at least
    /// 80 ms: the peer delays acknowledgements up to 25 ms and mobile links jitter), so a burst
    /// like a keyframe does not stop the share.
    pub fn behind(&self, frame_interval: Duration) -> bool {
        self.oldest_in_flight > self.rtt + (frame_interval * 2).max(Duration::from_millis(80))
    }
}

/// Over how long acknowledged frames are averaged.
const ACK_WINDOW: Duration = Duration::from_secs(1);
/// Frames tracked at most; one that is never resolved (should not happen) cannot grow this.
const TRACK_MAX: usize = 512;

/// My share's frames from queued to acknowledged.
#[derive(Default)]
pub(super) struct SendTrack {
    next: u64,
    /// Not acknowledged yet: id -> (queued at, bytes).
    pending: std::collections::BTreeMap<u64, (Instant, usize)>,
    /// Acknowledged within [`ACK_WINDOW`]: (acknowledged at, bytes, queued to acknowledged).
    acked: std::collections::VecDeque<(Instant, usize, Duration)>,
}

impl SendTrack {
    /// A frame was queued; its id.
    pub(super) fn queue(&mut self, bytes: usize, now: Instant) -> u64 {
        let id = self.next;
        self.next += 1;
        self.pending.insert(id, (now, bytes));
        while self.pending.len() > TRACK_MAX {
            self.pending.pop_first();
        }
        id
    }

    /// A new connection: nothing of the old one is in flight any more. Ids keep counting, so
    /// late answers about the old connection's frames match nothing.
    pub(super) fn restart(&mut self) {
        self.pending.clear();
        self.acked.clear();
    }

    /// A frame left the picture: acknowledged, or dropped/failed (`acked` false).
    pub(super) fn done(&mut self, id: u64, now: Instant, acked: bool) {
        let Some((queued, bytes)) = self.pending.remove(&id) else {
            return;
        };
        if acked {
            self.acked
                .push_back((now, bytes, now.saturating_duration_since(queued)));
        }
        self.forget_old(now);
    }

    fn forget_old(&mut self, now: Instant) {
        while self
            .acked
            .front()
            .is_some_and(|(at, ..)| now.saturating_duration_since(*at) > ACK_WINDOW)
        {
            self.acked.pop_front();
        }
    }

    /// The numbers that do not come from the connection.
    pub(super) fn snapshot(&mut self, now: Instant) -> ShareSendStats {
        self.forget_old(now);
        let acked_bytes: usize = self.acked.iter().map(|(_, b, _)| b).sum();
        let ack_delay = match u32::try_from(self.acked.len()) {
            Ok(n) if n > 0 => self.acked.iter().map(|(.., d)| *d).sum::<Duration>() / n,
            _ => Duration::ZERO,
        };
        ShareSendStats {
            in_flight_frames: u32::try_from(self.pending.len()).unwrap_or(u32::MAX),
            in_flight_bytes: self.pending.values().map(|(_, b)| *b as u64).sum(),
            oldest_in_flight: self
                .pending
                .values()
                .next()
                .map(|(at, _)| now.saturating_duration_since(*at))
                .unwrap_or_default(),
            ack_delay,
            acked_bits_per_sec: (acked_bytes as f64 * 8.0 / ACK_WINDOW.as_secs_f64()) as u64,
            ..ShareSendStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_is_behind_once_frames_wait_longer_than_the_link_needs() {
        let frame = Duration::from_millis(16);
        let stats = |oldest: u64, rtt: u64| ShareSendStats {
            oldest_in_flight: Duration::from_millis(oldest),
            rtt: Duration::from_millis(rtt),
            ..ShareSendStats::default()
        };
        assert!(!stats(0, 20).behind(frame));
        assert!(!stats(90, 20).behind(frame));
        assert!(stats(110, 20).behind(frame));
        // A slow link's round trip counts in.
        assert!(!stats(190, 120).behind(frame));
        assert!(stats(210, 120).behind(frame));
        // At a low frame rate two frames are more than 80 ms.
        assert!(!stats(250, 20).behind(Duration::from_millis(125)));
    }

    #[test]
    fn frames_count_as_in_flight_until_acknowledged() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut track = SendTrack::default();
        let a = track.queue(1000, at(0));
        let b = track.queue(3000, at(10));
        let stats = track.snapshot(at(50));
        assert_eq!(stats.in_flight_frames, 2);
        assert_eq!(stats.in_flight_bytes, 4000);
        assert_eq!(stats.oldest_in_flight, Duration::from_millis(50));

        // The first one is acknowledged: the second is now the oldest.
        track.done(a, at(60), true);
        let stats = track.snapshot(at(70));
        assert_eq!(stats.in_flight_frames, 1);
        assert_eq!(stats.oldest_in_flight, Duration::from_millis(60));
        assert_eq!(stats.ack_delay, Duration::from_millis(60));
        assert_eq!(stats.acked_bits_per_sec, 8000);

        // A dropped frame leaves without counting as carried.
        track.done(b, at(80), false);
        let stats = track.snapshot(at(90));
        assert_eq!(stats.in_flight_frames, 0);
        assert_eq!(stats.oldest_in_flight, Duration::ZERO);
        assert_eq!(stats.acked_bits_per_sec, 8000);
        // A second later the carried rate is forgotten.
        assert_eq!(track.snapshot(at(1100)).acked_bits_per_sec, 0);
    }

    #[test]
    fn a_share_that_lost_a_frame_waits_for_a_keyframe() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut holes = HashMap::new();
        // Nothing lost: everything passes.
        assert_eq!(
            past_hole(&mut holes, (1, VideoSource::Screen), false, at(0)),
            PastHole::Pass
        );

        holes.insert((1, VideoSource::Screen), at(0));
        assert_eq!(
            past_hole(&mut holes, (1, VideoSource::Screen), false, at(100)),
            PastHole::Skip
        );
        // Other sharers are not affected.
        assert_eq!(
            past_hole(&mut holes, (2, VideoSource::Screen), false, at(100)),
            PastHole::Pass
        );
        // Asks again now and then, not for every frame.
        assert_eq!(
            past_hole(&mut holes, (1, VideoSource::Screen), false, at(500)),
            PastHole::SkipAndAsk
        );
        assert_eq!(
            past_hole(&mut holes, (1, VideoSource::Screen), false, at(600)),
            PastHole::Skip
        );
        // The keyframe ends the wait.
        assert_eq!(
            past_hole(&mut holes, (1, VideoSource::Screen), true, at(700)),
            PastHole::Pass
        );
        assert_eq!(
            past_hole(&mut holes, (1, VideoSource::Screen), false, at(720)),
            PastHole::Pass
        );
    }
}
