//! Screen shares and cameras inside a room (docs/DECISIONS.md 2026-11-02): who shares, who watches whom,
//! keyframe requests and forwarding frames and share audio to the watchers.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bytes::Bytes;
use hermes_proto::id::Id;
use hermes_proto::permissions::Permissions;
use hermes_proto::voice::{self, ServerControl, VideoCodec, VideoHeader, VideoLayer, VideoSource};

use super::{Conn, ConnId, Member, Registry, Room, SPEAK_RECHECK, Voice};
use crate::state::AppState;

/// A sharer is asked for a keyframe at most this often.
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);
/// How often a running share's numbers are logged (to tell server from client problems).
const SHARE_STATS_EVERY: Duration = Duration::from_secs(10);
/// A watcher whose oldest unacknowledged frame waited longer than this (or three round trips,
/// if that is longer) is behind: frames for them are held back until their link has caught
/// up, then they start again at a keyframe. Without it a slow link buffers seconds of video.
const WATCHER_BEHIND: Duration = Duration::from_millis(500);

/// A watcher whose link could not take the full layer stays on the low one this long, then
/// tries the full one again.
const LOW_FOR: Duration = Duration::from_secs(10);
/// Falling behind twice within this time puts a watcher on the low layer (once can be a single
/// burst, such as a keyframe).
const BEHIND_AGAIN: Duration = Duration::from_secs(10);

/// What a member receives of one share.
#[derive(Debug)]
pub(super) struct Watching {
    /// The layer the watcher asked for (small tiles ask for the low one).
    asked: VideoLayer,
    /// The layer it gets ([`Watching::wanted`]).
    on: VideoLayer,
    /// It could not decode the next frames (it just started watching or changed layers, or a
    /// frame was lost): only a keyframe is sent, or a recovery frame if `has_reference`.
    resync: bool,
    /// It got the share's last reference frame (of its layer), which recovery frames refer to.
    has_reference: bool,
    /// When it last fell behind on the full layer.
    behind_at: Option<Instant>,
    /// Until when it stays on the low layer because its link could not take the full one.
    low_until: Option<Instant>,
}

impl Watching {
    pub(super) fn new(asked: VideoLayer) -> Self {
        Watching {
            asked,
            on: VideoLayer::High,
            resync: true,
            has_reference: false,
            behind_at: None,
            low_until: None,
        }
    }

    /// The layer this watcher should get of a share that does (or does not) send a low one.
    fn wanted(&self, low_layer: bool, now: Instant) -> VideoLayer {
        if low_layer && (self.asked == VideoLayer::Low || self.low_until.is_some_and(|t| now < t)) {
            VideoLayer::Low
        } else {
            VideoLayer::High
        }
    }

    /// Starts over on `layer`: nothing decodes until its next keyframe.
    fn switch_to(&mut self, layer: VideoLayer) {
        self.on = layer;
        self.resync = true;
        self.has_reference = false;
    }

    /// The frame did not reach this watcher: if the share's encoder now refers back to it, a
    /// recovery frame cannot help them any more.
    fn missed(&mut self, header: &VideoHeader) {
        self.resync = true;
        if header.keyframe || header.reference {
            self.has_reference = false;
        }
    }
}

fn layer_index(layer: VideoLayer) -> usize {
    match layer {
        VideoLayer::High => 0,
        VideoLayer::Low => 1,
    }
}

/// One watcher's frames from queued to acknowledged by their client.
#[derive(Debug, Default)]
pub struct VideoBacklog {
    inner: std::sync::Mutex<BacklogInner>,
}

#[derive(Debug, Default)]
struct BacklogInner {
    next: u64,
    /// Not acknowledged yet: id -> queued at.
    pending: std::collections::BTreeMap<u64, Instant>,
}

/// Frames tracked at most per watcher (the queue and the streams in flight are far fewer).
const BACKLOG_MAX: usize = 256;

impl VideoBacklog {
    /// A frame was queued for the watcher; its id.
    pub fn queued(&self, now: Instant) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = inner.next;
        inner.next += 1;
        inner.pending.insert(id, now);
        while inner.pending.len() > BACKLOG_MAX {
            inner.pending.pop_first();
        }
        id
    }

    /// The frame was acknowledged, or will never be.
    pub fn done(&self, id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.pending.remove(&id);
    }

    /// How long the oldest frame not yet acknowledged has been waiting.
    pub fn oldest(&self, now: Instant) -> Duration {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .pending
            .values()
            .next()
            .map(|at| now.saturating_duration_since(*at))
            .unwrap_or_default()
    }

    /// The watcher's link is too full to take more frames without adding lag.
    pub fn behind(&self, now: Instant, rtt: Duration) -> bool {
        self.oldest(now) > WATCHER_BEHIND.max(rtt * 3)
    }

    /// The same for a camera beside a screen share: sooner, so that the share goes on.
    fn behind_for_camera(&self, now: Instant, rtt: Duration) -> bool {
        self.oldest(now) > (WATCHER_BEHIND / 3).max(rtt * 2)
    }
}

impl Member {
    pub(super) fn video(&self, source: VideoSource) -> Option<&Share> {
        self.videos[source as usize].as_ref()
    }

    fn video_mut(&mut self, source: VideoSource) -> &mut Option<Share> {
        &mut self.videos[source as usize]
    }

    /// Whether they watch somebody's screen: then cameras wait first when their link is full.
    fn watches_a_screen(&self) -> bool {
        (self.watching.keys()).any(|(_, source)| *source == VideoSource::Screen)
    }
}

/// How many frames of a layer may still come now.
#[derive(Debug, Clone, Copy)]
struct FrameRate {
    tokens: f64,
    refilled: Instant,
}

impl FrameRate {
    fn new() -> FrameRate {
        FrameRate {
            tokens: f64::from(voice::VIDEO_BURST),
            refilled: Instant::now(),
        }
    }

    /// Takes one frame; `false` when there are too many.
    fn take(&mut self, now: Instant) -> bool {
        let since = now.duration_since(self.refilled).as_secs_f64();
        self.tokens = (self.tokens + since * f64::from(voice::MAX_VIDEO_FPS))
            .min(f64::from(voice::VIDEO_BURST));
        self.refilled = now;
        let left = self.tokens >= 1.0;
        if left {
            self.tokens -= 1.0;
        }
        left
    }
}

/// A running screen share or camera.
#[derive(Debug)]
pub(super) struct Share {
    can_stream: bool,
    checked: Instant,
    /// A token bucket for [`voice::MAX_VIDEO_FPS`]: refills at that rate up to
    /// [`voice::VIDEO_BURST`] frames; a frame costs one. Unlike a fixed one-second window, a
    /// sharer at exactly the limit never loses a frame to timer jitter. One for each layer: the
    /// small picture comes beside the large one.
    rate: [FrameRate; 2],
    /// The same for share audio datagrams ([`voice::MAX_SHARE_AUDIO_RATE`]).
    audio_tokens: f64,
    audio_refilled: Instant,
    /// The last keyframe request of each layer.
    last_keyframe_request: [Option<Instant>; 2],
    /// The sharer sends a low layer while someone watches it.
    low_layer: bool,
    /// Codecs the sharer can encode the full layer in (H.264 always).
    encodes: Vec<VideoCodec>,
    /// The full layer's codec, as last told to the sharer.
    codec: VideoCodec,
    /// What was last sent to the sharer (`share_watchers`): watchers, low layer watchers, codec.
    told: Option<(u16, u16, VideoCodec)>,
    stats: ShareStats,
}

/// What a share did since [`ShareStats::since`], logged every [`SHARE_STATS_EVERY`].
#[derive(Debug)]
struct ShareStats {
    since: Instant,
    /// Frames and bytes that arrived from the sharer.
    frames_in: u32,
    bytes_in: u64,
    keyframes_in: u32,
    recoveries_in: u32,
    /// Dropped for exceeding [`voice::MAX_VIDEO_FPS`].
    over_rate: u32,
    /// Copies queued for watchers, and copies lost to a watcher's full queue.
    forwarded: u32,
    lost: u32,
    /// Frames not sent to a watcher whose oldest frame waited past [`WATCHER_BEHIND`]: their
    /// link is full, and more would only add lag.
    behind: u32,
    /// Frames not sent to a watcher waiting for a keyframe.
    skipped: u32,
    keyframe_requests: u32,
}

impl ShareStats {
    fn new() -> Self {
        ShareStats {
            since: Instant::now(),
            frames_in: 0,
            bytes_in: 0,
            keyframes_in: 0,
            recoveries_in: 0,
            over_rate: 0,
            forwarded: 0,
            lost: 0,
            behind: 0,
            skipped: 0,
            keyframe_requests: 0,
        }
    }

    /// Logs and restarts the numbers once [`SHARE_STATS_EVERY`] has passed.
    fn maybe_log(&mut self, source: VideoSource, user_id: Id, watchers: usize) {
        let elapsed = self.since.elapsed();
        if elapsed < SHARE_STATS_EVERY {
            return;
        }
        let secs = elapsed.as_secs_f64();
        tracing::info!(
            "{} of {user_id}: in {:.1} fps ({} keyframes, {} recovery frames, {} over \
             the rate limit), \
             {:.0} kbit/s; {watchers} watching: {} frames queued, {} lost to full queues, \
             {} held back from watchers behind, {} skipped while waiting for a keyframe, {} \
             keyframe requests",
            match source {
                VideoSource::Screen => "screen share",
                VideoSource::Camera => "camera",
            },
            f64::from(self.frames_in) / secs,
            self.keyframes_in,
            self.recoveries_in,
            self.over_rate,
            self.bytes_in as f64 * 8.0 / 1000.0 / secs,
            self.forwarded,
            self.lost,
            self.behind,
            self.skipped,
            self.keyframe_requests,
        );
        *self = ShareStats::new();
    }
}

impl Share {
    fn new(low_layer: bool, encodes: Vec<VideoCodec>) -> Self {
        Share {
            low_layer,
            encodes,
            codec: VideoCodec::H264,
            told: None,
            can_stream: true,
            checked: Instant::now() - SPEAK_RECHECK,
            rate: [FrameRate::new(); 2],
            audio_tokens: f64::from(voice::SHARE_AUDIO_BURST),
            audio_refilled: Instant::now(),
            last_keyframe_request: [None; 2],
            stats: ShareStats::new(),
        }
    }

    /// Whether a keyframe request for `layer` may go out now (and notes that one did).
    fn keyframe_due(&mut self, layer: VideoLayer) -> bool {
        let last = &mut self.last_keyframe_request[layer_index(layer)];
        let due = last.is_none_or(|t| t.elapsed() >= KEYFRAME_INTERVAL);
        if due {
            *last = Some(Instant::now());
            self.stats.keyframe_requests += 1;
        }
        due
    }
}

impl Voice {
    /// Share audio datagrams (docs/DECISIONS.md 2026-11-05), for [`Voice::forward`]: dropped
    /// unless the sender shares their screen, still has `STREAM` and stays under
    /// [`voice::MAX_SHARE_AUDIO_RATE`]; otherwise sent with the sender's participant ID to every
    /// member watching them who is not deafened. Muting the microphone does not mute it.
    /// Returns the sender's participant ID, with the recipients added to `peers`.
    pub(super) fn share_audio_recipients(
        &self,
        state: &AppState,
        conn_id: ConnId,
        peers: &mut Vec<quinn::Connection>,
    ) -> Option<u16> {
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let (channel_id, participant_id) = conns.get(&conn_id)?.room?;
        let room = rooms.get_mut(&channel_id)?;
        let sender = room.members.get_mut(&participant_id)?;
        let user_id = sender.state.user_id;
        let share = sender.video_mut(VideoSource::Screen).as_mut()?;
        if share.checked.elapsed() >= SPEAK_RECHECK {
            share.can_stream = state
                .cache()
                .channel_permissions(channel_id, user_id)
                .contains(Permissions::STREAM);
            share.checked = Instant::now();
        }
        if !share.can_stream {
            return None;
        }
        let now = Instant::now();
        share.audio_tokens = (share.audio_tokens
            + now.duration_since(share.audio_refilled).as_secs_f64()
                * f64::from(voice::MAX_SHARE_AUDIO_RATE))
        .min(f64::from(voice::SHARE_AUDIO_BURST));
        share.audio_refilled = now;
        if share.audio_tokens < 1.0 {
            return None;
        }
        share.audio_tokens -= 1.0;
        room.connections(conns, peers, |id, member| {
            id != participant_id
                && !member.deaf()
                && (member.watching).contains_key(&(participant_id, VideoSource::Screen))
        });
        Some(participant_id)
    }
}

/// Why a share request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareError {
    NotInRoom,
    NoPermission,
}

impl Voice {
    /// The connection's user starts sharing their screen or camera (`STREAM` in the room's
    /// channel), with a low layer too if `low_layer`, and able to encode the full one in `encodes`. Starting
    /// twice is not an error.
    pub fn share_start(
        &self,
        state: &AppState,
        conn_id: ConnId,
        source: VideoSource,
        low_layer: bool,
        encodes: Vec<VideoCodec>,
    ) -> Result<(), ShareError> {
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let (channel_id, participant_id) = conns
            .get(&conn_id)
            .and_then(|c| c.room)
            .ok_or(ShareError::NotInRoom)?;
        let room = rooms.get_mut(&channel_id).ok_or(ShareError::NotInRoom)?;
        let member = room
            .members
            .get_mut(&participant_id)
            .ok_or(ShareError::NotInRoom)?;
        let allowed = state
            .cache()
            .channel_permissions(channel_id, member.state.user_id)
            .contains(Permissions::STREAM);
        if !allowed {
            return Err(ShareError::NoPermission);
        }
        // Again: what the sharer can send changed (its hardware encoder failed, say).
        if let Some(share) = member.video_mut(source).as_mut() {
            share.low_layer = low_layer;
            share.encodes = encodes;
            room.count_watchers(conns, participant_id, source);
            return Ok(());
        }
        *member.video_mut(source) = Some(Share::new(low_layer, encodes));
        room.tell_others(
            conns,
            participant_id,
            match source {
                VideoSource::Screen => ServerControl::ShareStarted { participant_id },
                VideoSource::Camera => ServerControl::CameraStarted { participant_id },
            },
        );
        room.count_watchers(conns, participant_id, source);
        Ok(())
    }

    /// The connection's user stops sharing.
    pub fn share_stop(&self, conn_id: ConnId, source: VideoSource) {
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let Some((channel_id, participant_id)) = conns.get(&conn_id).and_then(|c| c.room) else {
            return;
        };
        if let Some(room) = rooms.get_mut(&channel_id) {
            room.stop_share(conns, participant_id, source);
        }
    }

    /// Starts or stops sending `target`'s screen share or camera to the connection, of `layer` where the
    /// sharer sends one; a new watcher gets a keyframe soon. Watching again with another layer
    /// switches layers.
    pub fn watch(
        &self,
        conn_id: ConnId,
        target: u16,
        source: VideoSource,
        watching: bool,
        layer: VideoLayer,
    ) {
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let Some((channel_id, participant_id)) = conns.get(&conn_id).and_then(|c| c.room) else {
            return;
        };
        let Some(room) = rooms.get_mut(&channel_id) else {
            return;
        };
        if target == participant_id || !room.members.contains_key(&target) {
            return;
        }
        let low_layer = room.members[&target]
            .video(source)
            .is_some_and(|s| s.low_layer);
        let mut start = None;
        if let Some(me) = room.members.get_mut(&participant_id) {
            if watching {
                // Watching again (or another layer) also starts over at a keyframe.
                let w = me
                    .watching
                    .entry((target, source))
                    .or_insert_with(|| Watching::new(layer));
                w.asked = layer;
                let wanted = w.wanted(low_layer, Instant::now());
                w.switch_to(wanted);
                start = Some(wanted);
            } else {
                me.watching.remove(&(target, source));
            }
        }
        room.count_watchers(conns, target, source);
        if let Some(layer) = start {
            room.request_keyframe(conns, target, source, layer);
        }
    }

    /// A watcher lost a frame of `target`'s share or camera: ask them for a keyframe.
    pub fn keyframe_wanted(&self, conn_id: ConnId, target: u16, source: VideoSource) {
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let Some((channel_id, participant_id)) = conns.get(&conn_id).and_then(|c| c.room) else {
            return;
        };
        let Some(room) = rooms.get_mut(&channel_id) else {
            return;
        };
        // It waits for a keyframe; whatever reference it had is gone with its broken picture.
        let layer = room
            .members
            .get_mut(&participant_id)
            .and_then(|m| m.watching.get_mut(&(target, source)))
            .map(|w| {
                w.resync = true;
                w.has_reference = false;
                w.on
            });
        if let Some(layer) = layer {
            room.request_keyframe(conns, target, source, layer);
        }
    }

    /// Forwards one screen share or camera frame (header + encoded picture): dropped unless the sender
    /// shares, still has `STREAM`, stays under [`voice::MAX_VIDEO_FPS`] and the header is valid;
    /// otherwise sent with the sender's participant ID to every member watching that layer of
    /// them who decodes its codec. A watcher whose queue is full loses the frame and gets
    /// nothing more until the next keyframe (or recovery frame, if it still has the reference
    /// frame), which the sharer is asked for; the same for every watcher when a frame is over
    /// the rate. A watcher that falls behind on the full layer twice is moved to the low one
    /// for a while.
    pub fn forward_video(&self, state: &AppState, conn_id: ConnId, mut frame: Vec<u8>) {
        if frame.len() > voice::MAX_VIDEO_FRAME {
            return;
        }
        let Ok(header) = VideoHeader::decode(&frame) else {
            return;
        };
        if !header.fits(frame.len()) {
            return;
        }
        let source = header.source;
        let from = |participant: u16| (participant, source);
        let layer = if header.low {
            VideoLayer::Low
        } else {
            VideoLayer::High
        };
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let Some((channel_id, participant_id)) = conns.get(&conn_id).and_then(|c| c.room) else {
            return;
        };
        let Some(room) = rooms.get_mut(&channel_id) else {
            return;
        };
        let Some(sender) = room.members.get_mut(&participant_id) else {
            return;
        };
        let user_id = sender.state.user_id;
        let Some(share) = sender.video_mut(source).as_mut() else {
            return;
        };
        if share.checked.elapsed() >= SPEAK_RECHECK {
            share.can_stream = state
                .cache()
                .channel_permissions(channel_id, user_id)
                .contains(Permissions::STREAM);
            share.checked = Instant::now();
        }
        // A low layer frame from a sharer that never said it sends one goes nowhere.
        if !share.can_stream || (header.low && !share.low_layer) {
            return;
        }
        let low_layer = share.low_layer;
        let now = Instant::now();
        let in_time = share.rate[layer_index(layer)].take(now);
        share.stats.frames_in += 1;
        share.stats.bytes_in += frame.len() as u64;
        if header.keyframe {
            share.stats.keyframes_in += 1;
        } else if header.recovery {
            share.stats.recoveries_in += 1;
        }
        if !in_time {
            share.stats.over_rate += 1;
            for member in room.members.values_mut() {
                if let Some(w) = member.watching.get_mut(&from(participant_id))
                    && w.on == layer
                {
                    w.missed(&header);
                }
            }
            room.request_keyframe(conns, participant_id, source, layer);
            return;
        }
        voice::set_video_sender_id(&mut frame, participant_id);
        let frame = Bytes::from(frame);
        let (mut forwarded, mut lost, mut behind, mut skipped, mut watchers) = (0, 0, 0, 0, 0);
        let mut moved = Vec::new();
        for (&id, member) in &mut room.members {
            if id == participant_id {
                continue;
            }
            let screen_first = source == VideoSource::Camera && member.watches_a_screen();
            let Some(w) = member.watching.get_mut(&from(participant_id)) else {
                continue;
            };
            // The low layer started or stopped, or a stay on it ended.
            let wanted = w.wanted(low_layer, now);
            if wanted != w.on {
                w.switch_to(wanted);
                moved.push(wanted);
            }
            if w.on != layer {
                continue;
            }
            watchers += 1;
            let Some(conn) = conns.get(&member.conn_id) else {
                continue;
            };
            // A codec they cannot decode (the sharer is switching after they joined): they
            // wait for the full layer in one they can.
            if !header.codec.is_h264() && !conn.decodes.contains(&header.codec) {
                w.missed(&header);
                continue;
            }
            // Their link is full: nothing more until it drains, then they need a keyframe
            // (asked for below, once they are no longer behind, so a slow watcher does not
            // keep the sharer making keyframes it cannot take).
            let (backlog, rtt) = (&conn.link.backlog, conn.link.conn.rtt());
            let is_behind = match screen_first {
                true => backlog.behind_for_camera(now, rtt),
                false => backlog.behind(now, rtt),
            };
            if is_behind {
                behind += 1;
                if !w.resync && layer == VideoLayer::High && low_layer {
                    if w.behind_at
                        .is_some_and(|t| now.duration_since(t) < BEHIND_AGAIN)
                    {
                        w.low_until = Some(now + LOW_FOR);
                        w.switch_to(VideoLayer::Low);
                        moved.push(VideoLayer::Low);
                    }
                    w.behind_at = Some(now);
                }
                w.missed(&header);
                continue;
            }
            if w.resync {
                if !(header.keyframe || (header.recovery && w.has_reference)) {
                    skipped += 1;
                    w.missed(&header);
                    continue;
                }
                w.resync = false;
            }
            let queued = conn.link.backlog.queued(now);
            if conn.link.video.try_send((queued, frame.clone())).is_ok() {
                forwarded += 1;
                // Only a sharer whose encoder keeps a long-term reference marks frames so (a
                // keyframe it does not mark clears the reference).
                if header.reference {
                    w.has_reference = true;
                } else if header.keyframe {
                    w.has_reference = false;
                }
            } else {
                conn.link.backlog.done(queued);
                lost += 1;
                w.missed(&header);
            }
        }
        if lost > 0 || skipped > 0 {
            room.request_keyframe(conns, participant_id, source, layer);
        }
        if !moved.is_empty() {
            room.count_watchers(conns, participant_id, source);
            for layer in [VideoLayer::High, VideoLayer::Low] {
                if moved.contains(&layer) {
                    room.request_keyframe(conns, participant_id, source, layer);
                }
            }
        }
        if let Some(share) = room
            .members
            .get_mut(&participant_id)
            .and_then(|m| m.video_mut(source).as_mut())
        {
            share.stats.forwarded += forwarded;
            share.stats.lost += lost;
            share.stats.behind += behind;
            share.stats.skipped += skipped;
            share.stats.maybe_log(source, user_id, watchers);
        }
    }
}

impl Room {
    /// Ends `participant_id`'s share or camera (if on): the others are told and stop watching it.
    fn stop_share(
        &mut self,
        conns: &HashMap<ConnId, Conn>,
        participant_id: u16,
        source: VideoSource,
    ) {
        let Some(member) = self.members.get_mut(&participant_id) else {
            return;
        };
        if member.video_mut(source).take().is_none() {
            return;
        }
        for member in self.members.values_mut() {
            member.watching.remove(&(participant_id, source));
        }
        self.tell_others(
            conns,
            participant_id,
            match source {
                VideoSource::Screen => ServerControl::ShareStopped { participant_id },
                VideoSource::Camera => ServerControl::CameraStopped { participant_id },
            },
        );
    }

    /// Tells `sharer` how many members watch them, how many of those the low layer, and the
    /// full layer's codec (the best its every watcher decodes), if that changed since the last
    /// time. A new codec starts the full layer's watchers over at a keyframe.
    fn count_watchers(&mut self, conns: &HashMap<ConnId, Conn>, sharer: u16, source: VideoSource) {
        let Some((encodes, low_layer)) = self
            .members
            .get(&sharer)
            .and_then(|m| m.video(source))
            .map(|s| (s.encodes.clone(), s.low_layer))
        else {
            return;
        };
        // Everyone on the layer they should be on now (the low layer may have stopped).
        let now = Instant::now();
        let mut moved = Vec::new();
        for (&id, member) in &mut self.members {
            if let Some(w) = (member.watching.get_mut(&(sharer, source))).filter(|_| id != sharer) {
                let wanted = w.wanted(low_layer, now);
                if wanted != w.on {
                    w.switch_to(wanted);
                    moved.push(wanted);
                }
            }
        }
        for layer in [VideoLayer::High, VideoLayer::Low] {
            if moved.contains(&layer) {
                self.request_keyframe(conns, sharer, source, layer);
            }
        }
        let (mut count, mut low) = (0u16, 0u16);
        let mut codecs: Vec<VideoCodec> = VideoCodec::BEST_FIRST
            .into_iter()
            .filter(|c| c.is_h264() || encodes.contains(c))
            .collect();
        for (&id, member) in &self.members {
            let Some(w) = (member.watching.get(&(sharer, source))).filter(|_| id != sharer) else {
                continue;
            };
            count = count.saturating_add(1);
            if w.on == VideoLayer::Low {
                low = low.saturating_add(1);
                continue;
            }
            let decodes = conns.get(&member.conn_id).map(|c| c.decodes.as_slice());
            codecs.retain(|c| c.is_h264() || decodes.is_some_and(|d| d.contains(c)));
        }
        let Some(member) = self.members.get_mut(&sharer) else {
            return;
        };
        let conn_id = member.conn_id;
        let Some(share) = member.video_mut(source).as_mut() else {
            return;
        };
        // Nobody on the full layer: it stays as it is (no new encoder for nobody).
        let codec = if count > low {
            codecs.first().copied().unwrap_or_default()
        } else {
            share.codec
        };
        if share.told == Some((count, low, codec)) {
            return;
        }
        share.told = Some((count, low, codec));
        let new_codec = share.codec != codec;
        share.codec = codec;
        if let Some(conn) = conns.get(&conn_id) {
            conn.link.tell(match source {
                VideoSource::Screen => ServerControl::ShareWatchers {
                    count,
                    low: Some(low),
                    codec,
                },
                VideoSource::Camera => ServerControl::CameraWatchers { count, low },
            });
        }
        if new_codec {
            for member in self.members.values_mut() {
                if let Some(w) = member.watching.get_mut(&(sharer, source))
                    && w.on == VideoLayer::High
                {
                    w.switch_to(VideoLayer::High);
                }
            }
            self.request_keyframe(conns, sharer, source, VideoLayer::High);
        }
    }

    /// [`Room::count_watchers`] for every sharer (after someone left).
    pub(super) fn count_all_watchers(&mut self, conns: &HashMap<ConnId, Conn>) {
        for source in VideoSource::ALL {
            let sharers: Vec<u16> = (self.members.iter())
                .filter(|(_, m)| m.video(source).is_some())
                .map(|(&id, _)| id)
                .collect();
            for sharer in sharers {
                self.count_watchers(conns, sharer, source);
            }
        }
    }

    /// Asks a sharer for a keyframe of `layer`, at most every [`KEYFRAME_INTERVAL`]: a recovery
    /// frame when everyone waiting on that layer still has the last reference frame.
    fn request_keyframe(
        &mut self,
        conns: &HashMap<ConnId, Conn>,
        sharer: u16,
        source: VideoSource,
        layer: VideoLayer,
    ) {
        let mut waiting = self
            .members
            .iter()
            .filter(|(id, _)| **id != sharer)
            .filter_map(|(_, m)| m.watching.get(&(sharer, source)))
            .filter(|w| w.on == layer && w.resync)
            .peekable();
        let recovery = waiting.peek().is_some() && waiting.all(|w| w.has_reference);
        let Some(member) = self.members.get_mut(&sharer) else {
            return;
        };
        let conn_id = member.conn_id;
        if (member.video_mut(source).as_mut()).is_some_and(|s| s.keyframe_due(layer))
            && let Some(conn) = conns.get(&conn_id)
        {
            conn.link.tell(match source {
                VideoSource::Screen => ServerControl::KeyframeRequested { layer, recovery },
                VideoSource::Camera => ServerControl::CameraKeyframeRequested { layer, recovery },
            });
        }
    }
}

#[cfg(test)]
mod backlog_tests {
    use super::*;

    #[test]
    fn watchers_get_the_layer_they_asked_for_or_were_moved_to() {
        let now = Instant::now();
        let mut w = Watching::new(VideoLayer::Low);
        // A sharer without a low layer: the full one for everyone.
        assert_eq!(w.wanted(false, now), VideoLayer::High);
        assert_eq!(w.wanted(true, now), VideoLayer::Low);
        w.asked = VideoLayer::High;
        assert_eq!(w.wanted(true, now), VideoLayer::High);
        // Moved down for a while, then back up.
        w.low_until = Some(now + LOW_FOR);
        assert_eq!(w.wanted(true, now), VideoLayer::Low);
        assert_eq!(w.wanted(true, now + LOW_FOR), VideoLayer::High);

        // Missing a plain frame keeps the reference; missing a reference frame loses it.
        w.switch_to(VideoLayer::High);
        w.resync = false;
        w.has_reference = true;
        w.missed(&VideoHeader::default());
        assert!(w.resync && w.has_reference);
        w.missed(&VideoHeader {
            reference: true,
            ..VideoHeader::default()
        });
        assert!(!w.has_reference);
    }

    #[test]
    fn a_watcher_is_behind_while_an_old_frame_is_unacknowledged() {
        let backlog = VideoBacklog::default();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let rtt = Duration::from_millis(20);
        assert!(!backlog.behind(at(0), rtt));

        let first = backlog.queued(at(0));
        let second = backlog.queued(at(100));
        assert_eq!(backlog.oldest(at(300)), Duration::from_millis(300));
        assert!(!backlog.behind(at(300), rtt));
        assert!(backlog.behind(at(600), rtt));

        // The old one is acknowledged: the next oldest counts.
        backlog.done(first);
        assert_eq!(backlog.oldest(at(600)), Duration::from_millis(500));
        assert!(!backlog.behind(at(600), rtt));
        // A long round trip gives the link more time.
        assert!(!backlog.behind(at(1000), Duration::from_millis(400)));
        assert!(backlog.behind(at(1000), rtt));
        backlog.done(second);
        assert!(!backlog.behind(at(5000), rtt));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layer_may_send_as_many_frames_as_it_should_and_no_more() {
        let start = Instant::now();
        let kept = |fps: u32| {
            let mut rate = FrameRate::new();
            (0..fps * 10)
                .filter(|n| rate.take(start + Duration::from_secs(1) * *n / fps))
                .count() as u32
        };
        assert_eq!(kept(voice::MAX_VIDEO_FPS), voice::MAX_VIDEO_FPS * 10);
        assert!(kept(2 * voice::MAX_VIDEO_FPS) <= voice::MAX_VIDEO_FPS * 10 + voice::VIDEO_BURST);
    }
}
