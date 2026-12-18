//! Screen shares inside a room (docs/DECISIONS.md 2026-11-02): who shares, who watches whom,
//! keyframe requests and forwarding frames and share audio to the watchers.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bytes::Bytes;
use hermes_proto::id::Id;
use hermes_proto::permissions::Permissions;
use hermes_proto::voice::{self, ServerControl, VideoHeader};

use super::{Conn, ConnId, Registry, Room, SPEAK_RECHECK, Voice};
use crate::state::AppState;

/// A sharer is asked for a keyframe at most this often.
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);
/// How often a running share's numbers are logged (to tell server from client problems).
const SHARE_STATS_EVERY: Duration = Duration::from_secs(10);
/// A watcher whose oldest unacknowledged frame waited longer than this (or three round trips,
/// if that is longer) is behind: frames for them are held back until their link has caught
/// up, then they start again at a keyframe. Without it a slow link buffers seconds of video.
const WATCHER_BEHIND: Duration = Duration::from_millis(500);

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
}

/// A running screen share.
#[derive(Debug)]
pub(super) struct Share {
    can_stream: bool,
    checked: Instant,
    /// A token bucket for [`voice::MAX_VIDEO_FPS`]: refills at that rate up to
    /// [`voice::VIDEO_BURST`] frames; a frame costs one. Unlike a fixed one-second window, a
    /// sharer at exactly the limit never loses a frame to timer jitter.
    tokens: f64,
    refilled: Instant,
    /// The same for share audio datagrams ([`voice::MAX_SHARE_AUDIO_RATE`]).
    audio_tokens: f64,
    audio_refilled: Instant,
    last_keyframe_request: Option<Instant>,
    /// The watcher count last sent to the sharer (`share_watchers`).
    watchers: Option<u16>,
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
            over_rate: 0,
            forwarded: 0,
            lost: 0,
            behind: 0,
            skipped: 0,
            keyframe_requests: 0,
        }
    }

    /// Logs and restarts the numbers once [`SHARE_STATS_EVERY`] has passed.
    fn maybe_log(&mut self, user_id: Id, watchers: usize) {
        let elapsed = self.since.elapsed();
        if elapsed < SHARE_STATS_EVERY {
            return;
        }
        let secs = elapsed.as_secs_f64();
        tracing::info!(
            "screen share of {user_id}: in {:.1} fps ({} keyframes, {} over the rate limit), \
             {:.0} kbit/s; {watchers} watching: {} frames queued, {} lost to full queues, \
             {} held back from watchers behind, {} skipped while waiting for a keyframe, {} \
             keyframe requests",
            f64::from(self.frames_in) / secs,
            self.keyframes_in,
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
    fn new() -> Self {
        Share {
            can_stream: true,
            checked: Instant::now() - SPEAK_RECHECK,
            tokens: f64::from(voice::VIDEO_BURST),
            refilled: Instant::now(),
            audio_tokens: f64::from(voice::SHARE_AUDIO_BURST),
            audio_refilled: Instant::now(),
            last_keyframe_request: None,
            watchers: None,
            stats: ShareStats::new(),
        }
    }

    /// Whether a keyframe request may go out now (and notes that one did).
    fn keyframe_due(&mut self) -> bool {
        let due = self
            .last_keyframe_request
            .is_none_or(|t| t.elapsed() >= KEYFRAME_INTERVAL);
        if due {
            self.last_keyframe_request = Some(Instant::now());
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
        let share = sender.share.as_mut()?;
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
            id != participant_id && !member.deaf() && member.watching.contains(&participant_id)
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
    /// The connection's user starts sharing their screen (`STREAM` in the room's channel).
    /// Starting twice is not an error.
    pub fn share_start(&self, state: &AppState, conn_id: ConnId) -> Result<(), ShareError> {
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
        if member.share.is_some() {
            return Ok(());
        }
        member.share = Some(Share::new());
        room.tell_others(
            conns,
            participant_id,
            ServerControl::ShareStarted { participant_id },
        );
        room.count_watchers(conns, participant_id);
        Ok(())
    }

    /// The connection's user stops sharing.
    pub fn share_stop(&self, conn_id: ConnId) {
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let Some((channel_id, participant_id)) = conns.get(&conn_id).and_then(|c| c.room) else {
            return;
        };
        if let Some(room) = rooms.get_mut(&channel_id) {
            room.stop_share(conns, participant_id);
        }
    }

    /// Starts or stops sending `target`'s screen share to the connection; a new watcher gets a
    /// keyframe soon.
    pub fn watch(&self, conn_id: ConnId, target: u16, watching: bool) {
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
        if let Some(me) = room.members.get_mut(&participant_id) {
            if watching {
                // Watching again also restarts at a keyframe.
                me.watching.insert(target);
                me.resync.insert(target);
            } else {
                me.watching.remove(&target);
                me.resync.remove(&target);
            }
        }
        room.count_watchers(conns, target);
        if watching {
            room.request_keyframe(conns, target);
        }
    }

    /// A watcher lost a frame of `target`'s share: ask the sharer for a keyframe.
    pub fn keyframe_wanted(&self, conn_id: ConnId, target: u16) {
        let mut reg = self.registry();
        let Registry { conns, rooms, .. } = &mut *reg;
        let Some((channel_id, participant_id)) = conns.get(&conn_id).and_then(|c| c.room) else {
            return;
        };
        let Some(room) = rooms.get_mut(&channel_id) else {
            return;
        };
        let watches = room
            .members
            .get(&participant_id)
            .is_some_and(|m| m.watching.contains(&target));
        if watches {
            room.request_keyframe(conns, target);
        }
    }

    /// Forwards one screen share frame (header + H.264 access unit): dropped unless the sender
    /// shares, still has `STREAM`, stays under [`voice::MAX_VIDEO_FPS`] and the header is valid;
    /// otherwise sent with the sender's participant ID to every member watching them. A watcher
    /// whose queue is full loses the frame and gets nothing more until the next keyframe, which
    /// the sharer is asked for; the same for every watcher when a frame is over the rate.
    pub fn forward_video(&self, state: &AppState, conn_id: ConnId, mut frame: Vec<u8>) {
        if frame.len() > voice::MAX_VIDEO_FRAME {
            return;
        }
        let Ok(header) = VideoHeader::decode(&frame) else {
            return;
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
        let Some(share) = sender.share.as_mut() else {
            return;
        };
        if share.checked.elapsed() >= SPEAK_RECHECK {
            share.can_stream = state
                .cache()
                .channel_permissions(channel_id, user_id)
                .contains(Permissions::STREAM);
            share.checked = Instant::now();
        }
        if !share.can_stream {
            return;
        }
        let now = Instant::now();
        share.tokens = (share.tokens
            + now.duration_since(share.refilled).as_secs_f64() * f64::from(voice::MAX_VIDEO_FPS))
        .min(f64::from(voice::VIDEO_BURST));
        share.refilled = now;
        share.stats.frames_in += 1;
        share.stats.bytes_in += frame.len() as u64;
        if header.keyframe {
            share.stats.keyframes_in += 1;
        }
        if share.tokens < 1.0 {
            share.stats.over_rate += 1;
            for member in room.members.values_mut() {
                if member.watching.contains(&participant_id) {
                    member.resync.insert(participant_id);
                }
            }
            room.request_keyframe(conns, participant_id);
            return;
        }
        share.tokens -= 1.0;
        voice::set_video_sender_id(&mut frame, participant_id);
        let frame = Bytes::from(frame);
        let (mut forwarded, mut lost, mut behind, mut skipped, mut watchers) = (0, 0, 0, 0, 0);
        for (&id, member) in &mut room.members {
            if id == participant_id || !member.watching.contains(&participant_id) {
                continue;
            }
            watchers += 1;
            let Some(conn) = conns.get(&member.conn_id) else {
                continue;
            };
            // Their link is full: nothing more until it drains, then they need a keyframe
            // (asked for below, once they are no longer behind, so a slow watcher does not
            // keep the sharer making keyframes it cannot take).
            if conn.link.backlog.behind(now, conn.link.conn.rtt()) {
                behind += 1;
                member.resync.insert(participant_id);
                continue;
            }
            if member.resync.contains(&participant_id) {
                if !header.keyframe {
                    skipped += 1;
                    continue;
                }
                member.resync.remove(&participant_id);
            }
            let queued = conn.link.backlog.queued(now);
            if conn.link.video.try_send((queued, frame.clone())).is_ok() {
                forwarded += 1;
            } else {
                conn.link.backlog.done(queued);
                lost += 1;
                member.resync.insert(participant_id);
            }
        }
        if lost > 0 || skipped > 0 {
            room.request_keyframe(conns, participant_id);
        }
        if let Some(share) = room
            .members
            .get_mut(&participant_id)
            .and_then(|m| m.share.as_mut())
        {
            share.stats.forwarded += forwarded;
            share.stats.lost += lost;
            share.stats.behind += behind;
            share.stats.skipped += skipped;
            share.stats.maybe_log(user_id, watchers);
        }
    }
}

impl Room {
    /// Ends `participant_id`'s share (if any): the others are told and stop watching it.
    fn stop_share(&mut self, conns: &HashMap<ConnId, Conn>, participant_id: u16) {
        let Some(member) = self.members.get_mut(&participant_id) else {
            return;
        };
        if member.share.take().is_none() {
            return;
        }
        for member in self.members.values_mut() {
            member.watching.remove(&participant_id);
            member.resync.remove(&participant_id);
        }
        self.tell_others(
            conns,
            participant_id,
            ServerControl::ShareStopped { participant_id },
        );
    }

    /// Tells `sharer` how many members watch them, if that changed since the last time.
    fn count_watchers(&mut self, conns: &HashMap<ConnId, Conn>, sharer: u16) {
        let count = self
            .members
            .iter()
            .filter(|(id, m)| **id != sharer && m.watching.contains(&sharer))
            .count();
        let count = u16::try_from(count).unwrap_or(u16::MAX);
        let Some(member) = self.members.get_mut(&sharer) else {
            return;
        };
        let conn_id = member.conn_id;
        let Some(share) = member.share.as_mut() else {
            return;
        };
        if share.watchers == Some(count) {
            return;
        }
        share.watchers = Some(count);
        if let Some(conn) = conns.get(&conn_id) {
            conn.link.tell(ServerControl::ShareWatchers { count });
        }
    }

    /// [`Room::count_watchers`] for every sharer (after someone left).
    pub(super) fn count_all_watchers(&mut self, conns: &HashMap<ConnId, Conn>) {
        let sharers: Vec<u16> = self
            .members
            .iter()
            .filter(|(_, m)| m.share.is_some())
            .map(|(&id, _)| id)
            .collect();
        for sharer in sharers {
            self.count_watchers(conns, sharer);
        }
    }

    /// Asks a sharer for a keyframe, at most every [`KEYFRAME_INTERVAL`].
    fn request_keyframe(&mut self, conns: &HashMap<ConnId, Conn>, sharer: u16) {
        let Some(member) = self.members.get_mut(&sharer) else {
            return;
        };
        let conn_id = member.conn_id;
        if member.share.as_mut().is_some_and(Share::keyframe_due)
            && let Some(conn) = conns.get(&conn_id)
        {
            conn.link.tell(ServerControl::KeyframeRequested {});
        }
    }
}

#[cfg(test)]
mod backlog_tests {
    use super::*;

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
