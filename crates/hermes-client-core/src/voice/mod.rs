//! Voice (PLAN.md sections 12 and 14): the QUIC connection to an instance's voice server,
//! joining, switching, leaving and reconnecting, speaking detection, per-user volume, the audio
//! engine (`hermes-audio`), and screen share transport (encoded frames in and out; capturing
//! and coding is the UI's job).
//!
//! One voice session at a time. It owns one QUIC connection, reused when switching rooms on the
//! same instance. A lost connection is retried with a fresh `/voice/join` for the same channel,
//! for up to [`RECONNECT_FOR`] with backoff.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hermes_audio::{AudioEvent, AudioSettings, DeviceProblem, Engine, InputMode, Io, Sound};
use hermes_proto::api::{VoiceJoinRequest, VoiceJoinResponse, VoiceSelfStateRequest};
use hermes_proto::id::Id;
use hermes_proto::models::ChannelKind;
use hermes_proto::permissions::Permissions;
use hermes_proto::voice::{
    self, AudioKind, ClientControl, KickReason, Participant, ServerControl, VideoCodec,
    VideoHeader, VideoLayer, VideoSource,
};
use quinn::crypto::rustls::QuicClientConfig;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::address::Fingerprint;
use crate::config;
use crate::core::{Core, CoreError, CoreEvent, InstanceId, Result, now_ms};
use crate::e2ee::{self, VoiceCrypto};
use crate::secure::{self, AccountKeys, DEVICES_MAX_AGE_MS};
use crate::sync::LockAny;
use crate::volumes::UserVolumes;

mod keys;
mod screen;
// Debug builds only: `HERMES_NET_SHAPE` (#104).
#[cfg(debug_assertions)]
mod shaper;
mod transport;

use keys::*;
use screen::*;
pub use screen::{RemoteFrame, ScreenFrame, ShareCaps, ShareDemand, ShareSendStats};
pub use transport::*;

/// How long a lost call keeps trying to come back: a router starting again, a server update.
pub const RECONNECT_FOR: Duration = Duration::from_secs(5 * 60);
/// The longest wait between two tries.
const RECONNECT_CAP: Duration = Duration::from_secs(8);
/// How long `join_voice` waits for the server's `ready`.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum VoiceStatus {
    Disconnected,
    Connecting,
    /// `loss_pct`: the voice frames from others that did not arrive since joining (rebuilt
    /// from the next packet or covered up), in percent. Not the connection's resent packets:
    /// video is resent and nothing of it is lost.
    Connected {
        ping_ms: u32,
        loss_pct: f32,
    },
    Reconnecting {
        attempt: u32,
    },
}

/// The voice connection's numbers right now, for the network graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceLink {
    /// QUIC's own round trip estimate.
    pub rtt_ms: u32,
    pub sent_bytes: u64,
    pub received_bytes: u64,
    pub sent_packets: u64,
    pub lost_packets: u64,
    pub server: std::net::SocketAddr,
}

/// How the encryption of a voice session stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceEncryption {
    /// My current sender key is in use and everyone in the room was given it.
    pub ready: bool,
    /// Those whose key has not arrived yet: I cannot hear them until it does.
    pub waiting: Vec<Id>,
    /// Those who cannot get my key, because they have no encryption keys (an old client).
    pub no_keys: Vec<Id>,
    /// The same on the screen of everyone in the room, if nobody put their own keys in between.
    pub code: String,
}

/// The voice part of [`Core`].
///
/// Locking: none of these mutexes is held while another one (or the core's config, store or key
/// directory lock) is taken, and none across an `.await`. The engine's thread takes `link` and
/// then `crypto`, one after the other, once per packet; keeping every `crypto` guard short keeps
/// that thread from waiting. `crypto` alone still fails closed on a poisoned lock (a panic halfway
/// through a key change must not let a nonce be reused); the others hold plain data that stays
/// valid, so they are taken with [`lock`], and one panic does not take voice down with it.
pub(crate) struct Voice {
    engine: Engine,
    /// The connection captured packets go to.
    link: Arc<Mutex<Option<quinn::Connection>>>,
    /// The end-to-end encryption of the session's audio and video.
    crypto: Arc<Mutex<VoiceCrypto>>,
    /// Someone else is in the room. Alone, my audio is not sent: nobody would hear it (like a
    /// screen share nobody watches).
    listeners: Arc<AtomicBool>,
    /// Where own screen share frames go (the current connection's writer).
    screen_out: Mutex<Option<mpsc::Sender<QueuedFrame>>>,
    /// How far my share's frames have got (queued, on the wire, acknowledged).
    share_send: Arc<Mutex<SendTrack>>,
    /// The same for my camera's.
    camera_send: Arc<Mutex<SendTrack>>,
    /// Where others' screen share frames go (set by the UI).
    screen_sink: Arc<Mutex<Option<mpsc::Sender<RemoteFrame>>>>,
    state: Mutex<State>,
    volumes: Arc<Mutex<UserVolumes>>,
    /// A background save of `volumes` is queued and has not taken its snapshot yet.
    volumes_queued: Arc<AtomicBool>,
    /// Background saves of `volumes` write one at a time, in order.
    volumes_writer: Arc<Mutex<()>>,
    /// `PATCH /voice/@me` requests go out one at a time (see `apply_self_state`).
    rest_state: Arc<tokio::sync::Mutex<()>>,
    /// The sequence number and timestamp of my screen share's next sound frame.
    share_sound: Mutex<(u16, u32)>,
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    next_generation: u64,
    self_mute: bool,
    self_deaf: bool,
    /// Screen share codecs this device decodes besides H.264 (set by the UI).
    decodes: Vec<VideoCodec>,
    server_mute: bool,
    server_deaf: bool,
    /// The push-to-mute key is held.
    push_mute: bool,
    /// Who in the room is speaking right now (you included).
    speaking: HashSet<(InstanceId, Id)>,
    /// The microphone (`[1]`) or speakers (`[0]`) that cannot be opened, until they work again
    /// or the call ends.
    device_issues: [Option<DeviceIssue>; 2],
}

/// A microphone or speakers that cannot be opened (#84).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIssue {
    pub problem: DeviceProblem,
    /// The device layer's own words, for the log and the details.
    pub message: String,
}

impl DeviceIssue {
    /// What is wrong, in a sentence for a tooltip.
    pub fn reason(&self, input: bool) -> String {
        let what = if input { "microphone" } else { "speakers" };
        match self.problem {
            DeviceProblem::Blocked if cfg!(windows) => format!(
                "Windows keeps apps from the {what}. Allow it in Settings > Privacy > {}.",
                if input { "Microphone" } else { "Sound" }
            ),
            DeviceProblem::Blocked => format!("The system keeps Hermes from the {what}."),
            DeviceProblem::InUse => format!("Another app is using the {what}."),
            DeviceProblem::Missing if cfg!(target_os = "linux") => format!(
                "No {what} was found. Plugged in? In a Flatpak, Hermes also needs access to \
                 audio."
            ),
            DeviceProblem::Missing => format!("No {what} was found. Is it plugged in?"),
            DeviceProblem::Other => format!("The {what} cannot be opened: {}", self.message),
        }
    }
}

struct Session {
    inst: InstanceId,
    channel: Id,
    generation: u64,
    control: mpsc::UnboundedSender<ClientControl>,
    participants: HashMap<u16, Id>,
    me: Option<Id>,
    /// Others in the room sharing their screen.
    sharing: HashSet<u16>,
    /// Shares this client receives.
    /// The shares I receive, and of which layer.
    watching: HashMap<u16, VideoLayer>,
    /// The server forwards share audio (`ready.share_audio`).
    share_audio: bool,
    /// The server forwards cameras (`ready.cameras`).
    cameras: bool,
    /// Others in the room whose camera is on.
    filming: HashSet<u16>,
    /// The cameras I receive, and of which layer.
    watching_cameras: HashMap<u16, VideoLayer>,
    /// My own camera is on.
    my_camera: bool,
    /// Who watches it, once the server said.
    camera_demand: ShareDemand,
    /// My own screen share runs.
    my_share: bool,
    /// What it can send, to start it again after a lost connection.
    my_caps: ShareCaps,
    /// How many watch my share (`share_watchers`); `None` until the server says, which an older
    /// server never does: then frames are always sent.
    my_watchers: Option<u16>,
    /// How many of them watch my low layer; `None` from a server that knows no layers.
    my_low: Option<u16>,
    /// The codec the server wants my full layer in.
    my_codec: VideoCodec,
    status: VoiceStatus,
    connected_once: bool,
    /// The engine's voice loss counts when this call connected.
    loss_base: Option<hermes_audio::VoiceLossCount>,
    /// Who my current sender key went to, and the keys known then. Different from now: a new key.
    keyed_for: Option<(Vec<(u16, Id)>, u64)>,
    /// A key hand-out is running.
    rekeying: bool,
    /// Counts rooms: a hand-out from an earlier room must not touch this one.
    key_epoch: u64,
    /// Those in the room who could not get my key: no encryption keys of theirs are known.
    no_keys: Vec<Id>,
    /// A `join_voice` waiting for `ready` (or an error).
    pending: Option<oneshot::Sender<std::result::Result<(), String>>>,
    task: Option<JoinHandle<()>>,
}

impl Voice {
    /// Starts the audio engine; its events go to `events` (packets go straight to the
    /// connection).
    pub(crate) fn new(
        io: Io,
        settings: AudioSettings,
        volumes: UserVolumes,
        events: mpsc::UnboundedSender<AudioEvent>,
    ) -> Self {
        let link: Arc<Mutex<Option<quinn::Connection>>> = Arc::default();
        let crypto: Arc<Mutex<VoiceCrypto>> = Arc::default();
        let listeners: Arc<AtomicBool> = Arc::default();
        let engine = {
            let link = link.clone();
            let crypto = crypto.clone();
            let listeners = listeners.clone();
            Engine::start(io, settings, move |event| match event {
                AudioEvent::Packet(datagram) => {
                    if !listeners.load(Ordering::Relaxed) {
                        return;
                    }
                    let conn = lock(&link).clone();
                    if let Some(conn) = conn {
                        // Nothing leaves in clear: without a key yet, the packet is dropped.
                        let sealed = crypto.lock_any().seal_audio(&datagram);
                        if let Some(sealed) = sealed {
                            // Never blocks; a full buffer drops the packet.
                            let _ = conn.send_datagram(sealed.into());
                        }
                    }
                }
                other => {
                    let _ = events.send(other);
                }
            })
        };
        Voice {
            engine,
            link,
            crypto,
            listeners,
            screen_out: Mutex::default(),
            share_send: Arc::default(),
            camera_send: Arc::default(),
            screen_sink: Arc::default(),
            state: Mutex::default(),
            volumes: Arc::new(Mutex::new(volumes)),
            volumes_queued: Arc::default(),
            volumes_writer: Arc::default(),
            rest_state: Arc::default(),
            share_sound: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Writes `user_volumes.toml` without blocking the caller (the UI thread, many times a
    /// second while a volume slider moves): a burst of changes becomes one or two writes on a
    /// blocking thread, each with the newest volumes. Outside a tokio runtime it writes at once.
    fn save_volumes(&self) -> std::result::Result<(), config::ConfigError> {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            let snapshot = lock(&self.volumes).clone();
            return snapshot.save();
        };
        if self.volumes_queued.swap(true, Ordering::AcqRel) {
            // The queued save has not taken its snapshot yet: it will include this change.
            return Ok(());
        }
        let (volumes, queued, writer) = (
            self.volumes.clone(),
            self.volumes_queued.clone(),
            self.volumes_writer.clone(),
        );
        runtime.spawn_blocking(move || {
            let _turn = lock(&writer);
            queued.store(false, Ordering::Release);
            let snapshot = lock(&volumes).clone();
            if let Err(err) = snapshot.save() {
                tracing::warn!("user volumes not saved: {err}");
            }
        });
        Ok(())
    }
}

/// Locks `mutex` even if a thread panicked while holding it (see [`Voice`]).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock_any()
}

/// `[voice]` of the config as engine settings.
pub fn audio_settings(v: &config::Voice) -> AudioSettings {
    let device = |name: &str| (!name.is_empty() && name != "default").then(|| name.to_owned());
    AudioSettings {
        input_device: device(&v.input_device),
        output_device: device(&v.output_device),
        input_volume: v.input_volume as f32,
        output_volume: v.output_volume as f32,
        mode: match v.mode {
            config::VoiceMode::PushToTalk => InputMode::PushToTalk,
            config::VoiceMode::VoiceActivity => InputMode::VoiceActivity,
        },
        ptt_release_delay: Duration::from_millis(u64::from(v.ptt_release_delay_ms)),
        vad_sensitivity_db: v.vad_sensitivity as f32,
        vad_hold: Duration::from_millis(u64::from(v.vad_hold_ms.clamp(50, 2000))),
        vad_level_only: v.vad_level_only,
        agc_target_db: v.agc_target_db.clamp(-40, -3) as f32,
        noise_suppression: v.noise_suppression,
        auto_gain: v.auto_gain,
        ducking_db: v.ducking.then(|| v.ducking_db.clamp(3, 30) as f32),
        echo_cancellation: v.echo_cancellation,
        close_mic_when_muted: v.close_mic_when_muted,
        opus_fec: v.opus_fec,
        opus_dtx: v.opus_dtx,
        sounds: v.sounds,
        sounds_volume: v.sounds_volume as f32,
    }
}

/// Writes engine settings back into `[voice]` (keeping the keys the engine does not have).
fn store_settings(v: &mut config::Voice, s: &AudioSettings) {
    v.input_device = s.input_device.clone().unwrap_or_else(|| "default".into());
    v.output_device = s.output_device.clone().unwrap_or_else(|| "default".into());
    v.input_volume = f64::from(s.input_volume);
    v.output_volume = f64::from(s.output_volume);
    v.mode = match s.mode {
        InputMode::PushToTalk => config::VoiceMode::PushToTalk,
        InputMode::VoiceActivity => config::VoiceMode::VoiceActivity,
    };
    v.ptt_release_delay_ms = u32::try_from(s.ptt_release_delay.as_millis()).unwrap_or(u32::MAX);
    v.vad_sensitivity = s.vad_sensitivity_db.round() as i32;
    v.vad_hold_ms = u32::try_from(s.vad_hold.as_millis()).unwrap_or(u32::MAX);
    v.vad_level_only = s.vad_level_only;
    v.agc_target_db = s.agc_target_db.round() as i32;
    v.noise_suppression = s.noise_suppression;
    v.auto_gain = s.auto_gain;
    v.echo_cancellation = s.echo_cancellation;
    v.ducking = s.ducking_db.is_some();
    if let Some(db) = s.ducking_db {
        v.ducking_db = db.round() as u32;
    }
    v.close_mic_when_muted = s.close_mic_when_muted;
    v.opus_fec = s.opus_fec;
    v.opus_dtx = s.opus_dtx;
    v.sounds = s.sounds;
    v.sounds_volume = f64::from(s.sounds_volume);
}

/// The message shown when the server ends your voice session.
fn kick_message(reason: KickReason) -> &'static str {
    match reason {
        KickReason::JoinedElsewhere => "You joined voice somewhere else",
        KickReason::Disconnected => "You were disconnected from voice",
        KickReason::ChannelDeleted => "The voice channel was deleted",
        KickReason::Removed => "You can no longer access that voice channel",
    }
}

/// How a connection ended.
enum End {
    /// `leave_voice` (or the session was replaced).
    Left,
    Kicked(KickReason),
    /// Could not connect or authenticate.
    Failed(String),
    /// An established connection broke.
    Lost(String),
}

impl Core {
    fn voice(&self) -> &Voice {
        &self.inner.voice
    }

    // ---- settings and devices ---------------------------------------------------------------

    pub fn audio_settings(&self) -> AudioSettings {
        audio_settings(&self.config().voice)
    }

    /// Applies new audio settings and saves them to `[voice]` in `config.toml`.
    pub fn set_audio_settings(&self, settings: AudioSettings) -> Result<()> {
        self.update_config(|config| store_settings(&mut config.voice, &settings))?;
        self.apply_audio_settings();
        Ok(())
    }

    /// Saves the whole `[voice]` section, then hands the engine its part. The engine's settings
    /// carry only its own fields, so [`Self::set_audio_settings`] alone would drop keys such as the
    /// overlay's.
    pub fn set_voice_config(&self, voice: config::Voice) -> Result<()> {
        self.update_config(|config| config.voice = voice)?;
        self.set_audio_settings(self.audio_settings())
    }

    /// Hands `[voice]` (forcing push-to-talk where voice activity is not allowed) to the engine.
    pub(crate) fn apply_audio_settings(&self) {
        let mut settings = self.audio_settings();
        if self.voice_requires_ptt() {
            settings.mode = InputMode::PushToTalk;
        }
        self.voice().engine.set_settings(settings);
    }

    /// Whether the current voice channel requires push-to-talk (no `USE_VOICE_ACTIVITY`).
    pub fn voice_requires_ptt(&self) -> bool {
        let Some((inst, channel)) = self.voice_channel() else {
            return false;
        };
        let store = self.store();
        store.instance(&inst).is_some_and(|s| {
            !s.channel_permissions(channel)
                .contains(Permissions::USE_VOICE_ACTIVITY)
        })
    }

    pub fn list_audio_devices(&self) -> hermes_audio::AudioDevices {
        hermes_audio::devices::list()
    }

    /// Plays your processed microphone back to you ("mic test").
    pub fn set_mic_test(&self, on: bool) {
        self.voice().engine.set_mic_test(on);
    }

    /// Records a voice message. [`CoreEvent::InputLevel`] comes 50 times a second meanwhile, and a
    /// call going on does not hear it.
    pub fn start_voice_message(&self) {
        self.voice().engine.start_recording();
    }

    /// Ends the recording at once; the result is the voice message, `None` if the microphone gave
    /// no sound.
    pub fn finish_voice_message(
        &self,
    ) -> impl Future<Output = Option<hermes_audio::Recording>> + Send + 'static {
        let recording = self.voice().engine.finish_recording();
        async move {
            // Opening a device can keep the engine busy for a while.
            let wait = move || {
                recording
                    .recv_timeout(Duration::from_secs(10))
                    .ok()
                    .flatten()
            };
            tokio::task::spawn_blocking(wait).await.ok().flatten()
        }
    }

    pub fn cancel_voice_message(&self) {
        self.voice().engine.cancel_recording();
    }

    /// Emits [`CoreEvent::InputLevel`] 50 times a second while on (opens the microphone).
    pub fn set_level_meter(&self, on: bool) {
        self.voice().engine.set_level_meter(on);
    }

    /// Plays a UI sound (incoming call ring, ping) unless `voice.sounds` is off.
    pub fn play_sound(&self, sound: Sound) {
        self.voice().engine.play_sound(sound);
    }

    pub fn stop_sounds(&self) {
        self.voice().engine.stop_sounds();
    }

    // ---- encryption -----------------------------------------------------------------------------

    /// How the encryption of my voice session stands, for the voice panel.
    pub fn voice_encryption(&self) -> Option<VoiceEncryption> {
        let (inst, participants, no_keys, settled) = {
            let state = self.voice().state();
            let s = state.session.as_ref()?;
            let settled = !s.rekeying
                && s.keyed_for
                    .as_ref()
                    .is_some_and(|(targets, _)| targets.len() == s.participants.len());
            (
                s.inst.clone(),
                s.participants.clone(),
                s.no_keys.clone(),
                settled,
            )
        };
        let keys = self.account_keys(&inst)?;
        let crypto = self.voice().crypto.lock_any();
        let ready = settled && crypto.has_key();
        let mut waiting: Vec<Id> = participants
            .iter()
            .filter(|(pid, _)| !crypto.has_key_of(**pid))
            .map(|(_, user)| *user)
            .collect();
        drop(crypto);
        waiting.sort_unstable();
        let mut users: Vec<Id> = participants.into_values().collect();
        users.push(keys.me);
        users.sort_unstable();
        users.dedup();
        Some(VoiceEncryption {
            ready,
            waiting,
            no_keys,
            code: secure::keys_of(&keys, &users).safety_number,
        })
    }

    // ---- per-user volume ----------------------------------------------------------------------

    pub fn user_volume(&self, inst: &str, user: Id) -> f32 {
        lock(&self.voice().volumes).get(inst, user)
    }

    /// A slider position (see [`hermes_audio::volume_gain`]), saved in `user_volumes.toml`. It
    /// is heard at once; inside a tokio runtime the file is written in the background (a failure
    /// is then logged, not returned).
    pub fn set_user_volume(&self, inst: &str, user: Id, volume: f32) -> Result<()> {
        let volume = lock(&self.voice().volumes).set_unsaved(inst, user, volume);
        if let Some(pid) = self.participant_of(inst, user) {
            self.voice().engine.set_volume(pid, volume);
        }
        Ok(self.voice().save_volumes()?)
    }

    pub fn user_muted(&self, inst: &str, user: Id) -> bool {
        lock(&self.voice().volumes).muted(inst, user)
    }

    /// Mutes a user for yourself only; kept until you take it back.
    pub fn set_user_muted(&self, inst: &str, user: Id, muted: bool) {
        lock(&self.voice().volumes).set_muted_unsaved(inst, user, muted);
        if let Some(pid) = self.participant_of(inst, user) {
            self.voice().engine.set_local_mute(pid, muted);
        }
        if let Err(err) = self.voice().save_volumes() {
            tracing::warn!("could not save who is muted: {err}");
        }
    }

    fn participant_of(&self, inst: &str, user: Id) -> Option<u16> {
        let state = self.voice().state();
        let session = state.session.as_ref().filter(|s| s.inst == inst)?;
        session
            .participants
            .iter()
            .find(|(_, u)| **u == user)
            .map(|(pid, _)| *pid)
    }

    // ---- state ----------------------------------------------------------------------------

    /// The instance and channel of the voice session, if any.
    pub fn voice_channel(&self) -> Option<(InstanceId, Id)> {
        let state = self.voice().state();
        state.session.as_ref().map(|s| (s.inst.clone(), s.channel))
    }

    /// The voice connection's numbers, while one is up.
    pub fn voice_link(&self) -> Option<VoiceLink> {
        let conn = lock(&self.voice().link).clone()?;
        let stats = conn.stats();
        Some(VoiceLink {
            rtt_ms: u32::try_from(stats.path.rtt.as_millis()).unwrap_or(u32::MAX),
            sent_bytes: stats.udp_tx.bytes,
            received_bytes: stats.udp_rx.bytes,
            sent_packets: stats.path.sent_packets,
            lost_packets: stats.path.lost_packets,
            server: conn.remote_address(),
        })
    }

    pub fn voice_status(&self) -> VoiceStatus {
        let state = self.voice().state();
        state
            .session
            .as_ref()
            .map_or(VoiceStatus::Disconnected, |s| s.status.clone())
    }

    /// `user` is speaking in your voice room (your own state comes from the local gate).
    pub fn is_speaking(&self, inst: &str, user: Id) -> bool {
        self.voice()
            .state()
            .speaking
            .contains(&(inst.to_owned(), user))
    }

    fn set_speaking(&self, inst: InstanceId, user: Id, speaking: bool) {
        {
            let mut state = self.voice().state();
            if speaking {
                state.speaking.insert((inst.clone(), user));
            } else {
                state.speaking.remove(&(inst.clone(), user));
            }
        }
        self.emit(CoreEvent::Speaking {
            inst,
            user,
            speaking,
        });
    }

    pub fn self_mute(&self) -> bool {
        self.voice().state().self_mute
    }

    pub fn self_deaf(&self) -> bool {
        self.voice().state().self_deaf
    }

    pub fn set_self_mute(&self, on: bool) {
        let changed = {
            let mut state = self.voice().state();
            std::mem::replace(&mut state.self_mute, on) != on
        };
        if changed {
            self.play_sound(if on { Sound::Mute } else { Sound::Unmute });
            self.apply_self_state();
        }
    }

    /// Deafening also mutes you (undeafening restores your own mute setting).
    pub fn set_self_deaf(&self, on: bool) {
        let changed = {
            let mut state = self.voice().state();
            std::mem::replace(&mut state.self_deaf, on) != on
        };
        if changed {
            self.play_sound(if on { Sound::Mute } else { Sound::Unmute });
            self.apply_self_state();
        }
    }

    /// Push-to-talk key state (only used in push-to-talk mode).
    pub fn set_ptt(&self, pressed: bool) {
        tracing::debug!(pressed, "push-to-talk");
        self.voice().engine.set_ptt(pressed);
    }

    /// The push-to-mute key is held or let go. Only the microphone hears of it, not the server:
    /// it would flicker for everyone.
    pub fn set_push_mute(&self, held: bool) {
        self.voice().state().push_mute = held;
        self.apply_self_state();
    }

    /// Whether the push-to-mute key is held.
    pub fn push_mute(&self) -> bool {
        self.voice().state().push_mute
    }

    /// What the server should see: deafened implies muted.
    fn self_flags(state: &State) -> (bool, bool) {
        (state.self_mute || state.self_deaf, state.self_deaf)
    }

    /// Pushes mute/deafen to the engine, the control stream and `PATCH /voice/@me`.
    fn apply_self_state(&self) {
        let (mute, deaf, server, held, session) = {
            let state = self.voice().state();
            let (mute, deaf) = Self::self_flags(&state);
            let session = state
                .session
                .as_ref()
                .map(|s| (s.inst.clone(), s.control.clone()));
            (
                mute,
                deaf,
                (state.server_mute, state.server_deaf),
                state.push_mute,
                session,
            )
        };
        let engine = &self.voice().engine;
        engine.set_self_mute(mute || server.0 || held);
        engine.set_self_deaf(deaf || server.1);
        let Some((inst, control)) = session else {
            return;
        };
        let _ = control.send(ClientControl::SetState {
            self_mute: mute,
            self_deaf: deaf,
        });
        if let Ok(rest) = self.rest(&inst) {
            // Quick toggles spawn several requests that could arrive out of order; one at a
            // time, each sending the state as it is then, the last one is always the newest.
            let core = self.clone();
            let lock = self.voice().rest_state.clone();
            tokio::spawn(async move {
                let _turn = lock.lock().await;
                let (mute, deaf) = {
                    let state = core.voice().state();
                    if state.session.as_ref().is_none_or(|s| s.inst != inst) {
                        return;
                    }
                    Self::self_flags(&state)
                };
                let req = VoiceSelfStateRequest {
                    self_mute: Some(mute),
                    self_deaf: Some(deaf),
                };
                let _ = rest.voice_self_state(&req).await;
            });
        }
    }

    // ---- join / leave -------------------------------------------------------------------------

    /// Joins (or switches to) the voice room of a voice channel, DM or group DM. Returns once
    /// the server has answered `ready`.
    pub async fn join_voice(&self, inst: &str, channel: Id) -> Result<()> {
        let started = std::time::Instant::now();
        tracing::info!("voice: joining {channel} on {inst}");
        let rest = self.rest(inst)?;
        let (mute, deaf) = Self::self_flags(&self.voice().state());
        let join = rest
            .voice_join(&VoiceJoinRequest {
                channel_id: channel,
                self_mute: mute,
                self_deaf: deaf,
            })
            .await
            .inspect_err(|err| tracing::warn!("voice: the server did not let me join: {err}"))?;
        tracing::info!(
            "voice: the server let me join after {} ms",
            started.elapsed().as_millis()
        );
        let (tx, rx) = oneshot::channel();
        let switched = {
            let mut state = self.voice().state();
            match state.session.as_mut() {
                Some(s) if s.inst == inst && s.connected_once => {
                    s.pending = Some(tx);
                    let _ = s.control.send(ClientControl::Switch { token: join.token });
                    None
                }
                _ => Some((tx, join)),
            }
        };
        if let Some((tx, join)) = switched {
            self.leave_voice().await;
            self.start_session(inst, channel, join, tx);
        }
        let result = tokio::time::timeout(READY_TIMEOUT, rx).await;
        match &result {
            Ok(Ok(Ok(()))) => tracing::info!(
                "voice: in {channel} after {} ms",
                started.elapsed().as_millis()
            ),
            Ok(Ok(Err(message))) => tracing::warn!("voice: joining {channel} failed: {message}"),
            Ok(Err(_)) => tracing::warn!("voice: the connection closed before it was ready"),
            Err(_) => tracing::warn!("voice: no answer within {READY_TIMEOUT:?}"),
        }
        match result {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(message))) => {
                self.end_failed_join(inst, channel);
                Err(CoreError::Voice(message))
            }
            Ok(Err(_)) => Err(CoreError::Voice("Voice connection closed".into())),
            Err(_) => {
                self.end_failed_join(inst, channel);
                Err(CoreError::Voice(
                    "Voice connection timed out (is UDP blocked?)".into(),
                ))
            }
        }
    }

    /// After a failed first join, drop the half-open session.
    fn end_failed_join(&self, inst: &str, channel: Id) {
        let session = {
            let mut state = self.voice().state();
            let failed = state
                .session
                .as_ref()
                .is_some_and(|s| s.inst == inst && s.channel == channel && !s.connected_once);
            if failed { state.session.take() } else { None }
        };
        if let Some(session) = session {
            self.close_session(session, false);
        }
    }

    /// Joins a DM's call and rings the other recipients (PLAN.md 12.6 "Start call").
    pub async fn start_call(&self, inst: &str, channel: Id) -> Result<()> {
        self.join_voice(inst, channel).await?;
        self.rest(inst)?.ring(channel, None).await?;
        Ok(())
    }

    /// What the UIs' "join" does: joins the room, except that a DM room nobody else is in
    /// starts a call (rings the others).
    pub async fn join_or_call(&self, inst: &str, channel: Id) -> Result<()> {
        let (dm, others) = {
            let store = self.store();
            let s = store.instance(inst);
            // A DM created a moment ago may not be in the store yet; space channels always are.
            let dm = s.is_none_or(|s| {
                s.space_of(channel).is_none()
                    || s.channel(channel)
                        .is_some_and(|c| matches!(c.kind, ChannelKind::Dm | ChannelKind::GroupDm))
            });
            let others = s.is_some_and(|s| {
                let me = s.me_id();
                s.voice_states
                    .values()
                    .any(|v| v.channel_id == channel && Some(v.user_id) != me)
            });
            (dm, others)
        };
        if dm && !others {
            self.start_call(inst, channel).await
        } else {
            self.join_voice(inst, channel).await
        }
    }

    /// Leaves voice (no-op when not in voice).
    pub async fn leave_voice(&self) {
        let session = self.voice().state().session.take();
        if let Some(session) = session {
            tracing::info!("voice: leaving");
            let _ = session.control.send(ClientControl::Leave {});
            self.close_session(session, true);
        }
    }

    /// Stops a session's audio and tells the UI. The driver task ends on its own when the
    /// control sender is dropped.
    fn close_session(&self, session: Session, sound: bool) {
        self.set_listeners(false);
        let engine = &self.voice().engine;
        engine.set_transmitting(false);
        engine.clear_participants();
        {
            let mut state = self.voice().state();
            state.server_mute = false;
            state.server_deaf = false;
            state.speaking.clear();
            // Retried afresh by the next call, which tells about it again if it still fails.
            state.device_issues = [None, None];
        }
        if sound && session.connected_once {
            engine.play_sound(Sound::Leave);
        }
        drop(session.control);
        if let Some(task) = session.task {
            // Give it a moment to send `leave`, then stop it.
            tokio::spawn(async move {
                let abort = task.abort_handle();
                if tokio::time::timeout(Duration::from_secs(2), task)
                    .await
                    .is_err()
                {
                    abort.abort();
                }
            });
        }
        self.emit(CoreEvent::VoiceStatus(VoiceStatus::Disconnected));
        self.apply_audio_settings();
    }

    /// Leaves voice if it is on `inst` (signing out, removing the instance).
    pub(crate) fn leave_voice_on(&self, inst: &str) {
        let session = {
            let mut state = self.voice().state();
            if state.session.as_ref().is_some_and(|s| s.inst == inst) {
                state.session.take()
            } else {
                None
            }
        };
        if let Some(session) = session {
            let _ = session.control.send(ClientControl::Leave {});
            self.close_session(session, true);
        }
    }

    /// Breaks the QUIC connection as if the network dropped (tests of the reconnect logic).
    #[doc(hidden)]
    pub fn drop_voice_connection(&self) {
        if let Some(conn) = lock(&self.voice().link).as_ref() {
            conn.close(1u32.into(), b"test");
        }
    }

    fn start_session(
        &self,
        inst: &str,
        channel: Id,
        join: VoiceJoinResponse,
        pending: oneshot::Sender<std::result::Result<(), String>>,
    ) {
        let (control, control_rx) = mpsc::unbounded_channel();
        let generation = {
            let mut state = self.voice().state();
            state.next_generation += 1;
            let generation = state.next_generation;
            state.session = Some(Session {
                inst: inst.to_owned(),
                channel,
                generation,
                control,
                participants: HashMap::new(),
                me: None,
                sharing: HashSet::new(),
                watching: HashMap::new(),
                share_audio: false,
                cameras: false,
                filming: HashSet::new(),
                watching_cameras: HashMap::new(),
                my_camera: false,
                camera_demand: ShareDemand::default(),
                my_share: false,
                my_caps: ShareCaps::default(),
                my_watchers: None,
                my_low: None,
                my_codec: VideoCodec::H264,
                status: VoiceStatus::Connecting,
                connected_once: false,
                loss_base: None,
                keyed_for: None,
                rekeying: false,
                key_epoch: 0,
                no_keys: Vec::new(),
                pending: Some(pending),
                task: None,
            });
            generation
        };
        self.emit(CoreEvent::VoiceStatus(VoiceStatus::Connecting));
        let task = tokio::spawn(self.clone().drive(
            inst.to_owned(),
            channel,
            join,
            generation,
            control_rx,
        ));
        if let Some(s) = self.voice().state().session.as_mut()
            && s.generation == generation
        {
            s.task = Some(task);
        }
    }

    /// Runs the session's connection, reconnecting after losses.
    async fn drive(
        self,
        inst: InstanceId,
        mut channel: Id,
        mut join: VoiceJoinResponse,
        generation: u64,
        mut control: mpsc::UnboundedReceiver<ClientControl>,
    ) {
        // Since when there is no connection, and the tries since then: REST may work while QUIC
        // does not.
        let mut lost: Option<(Instant, u32)> = None;
        loop {
            let end = self
                .connection(&mut channel, &join, generation, &mut control)
                .await;
            let connected_once = self.with_session(generation, |s| s.connected_once);
            let never_connected = matches!(end, End::Failed(_));
            match end {
                End::Left => return,
                End::Kicked(reason) => {
                    self.session_ended(generation, Some(kick_message(reason).to_owned()));
                    return;
                }
                End::Failed(message) if connected_once != Some(true) => {
                    self.fail_pending(generation, message);
                    return;
                }
                End::Failed(message) | End::Lost(message) => {
                    tracing::info!("voice connection lost: {message}");
                    if !never_connected {
                        lost = None;
                    }
                    let lost = lost.get_or_insert_with(|| (Instant::now(), 0));
                    match self.rejoin(&inst, channel, generation, lost).await {
                        Some(next) => join = next,
                        None => {
                            self.session_ended(
                                generation,
                                Some("Voice connection lost (is UDP blocked?)".into()),
                            );
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Fresh `/voice/join` tokens for `channel`, with backoff (spread out so that a whole room
    /// does not come back at the same moment). `None` when giving up. `lost`: since when, and how
    /// many tries there were.
    async fn rejoin(
        &self,
        inst: &str,
        channel: Id,
        generation: u64,
        (since, attempt): &mut (Instant, u32),
    ) -> Option<VoiceJoinResponse> {
        *lock(&self.voice().link) = None;
        while since.elapsed() < RECONNECT_FOR {
            *attempt += 1;
            let tries = *attempt;
            self.set_status(generation, VoiceStatus::Reconnecting { attempt: tries })?;
            let delay =
                crate::retry::backoff(tries, Duration::from_millis(500), RECONNECT_CAP, 0.25);
            tokio::time::sleep(delay).await;
            self.with_session(generation, |_| ())?;
            let Ok(rest) = self.rest(inst) else {
                return None;
            };
            let (mute, deaf) = Self::self_flags(&self.voice().state());
            match rest
                .voice_join(&VoiceJoinRequest {
                    channel_id: channel,
                    self_mute: mute,
                    self_deaf: deaf,
                })
                .await
            {
                Ok(join) => return Some(join),
                // The server answered "no" (permission, full, disabled): stop trying.
                Err(err) if !err.is_temporary() => return None,
                Err(_) => {}
            }
        }
        None
    }

    /// One QUIC connection: connect, authenticate, then serve until it ends.
    async fn connection(
        &self,
        channel: &mut Id,
        join: &VoiceJoinResponse,
        generation: u64,
        control: &mut mpsc::UnboundedReceiver<ClientControl>,
    ) -> End {
        let conn = match connect(join).await {
            Ok(conn) => conn,
            Err(err) => return End::Failed(err),
        };
        let (mut send, recv) = match conn.open_bi().await {
            Ok(streams) => streams,
            Err(err) => return End::Failed(format!("Voice connection failed: {err}")),
        };
        let (mute, deaf) = Self::self_flags(&self.voice().state());
        let decodes = self.voice().state().decodes.clone();
        let auth = ClientControl::Auth {
            token: join.token.clone(),
            self_mute: mute,
            self_deaf: deaf,
            decodes,
        };
        if write(&mut send, &auth).await.is_err() {
            return End::Failed("Voice connection failed".into());
        }
        *lock(&self.voice().link) = Some(conn.clone());
        let (frames_tx, mut frames) = mpsc::channel(32);
        let reader = tokio::spawn(read_frames(recv, frames_tx));
        let (screen_out, screen_frames) = mpsc::channel(SCREEN_QUEUE);
        let my_screen_out = screen_out.clone();
        *lock(&self.voice().screen_out) = Some(screen_out);
        lock(&self.voice().share_send).restart();
        lock(&self.voice().camera_send).restart();
        let screen_writer = tokio::spawn(write_screen(
            conn.clone(),
            screen_frames,
            [
                self.voice().share_send.clone(),
                self.voice().camera_send.clone(),
            ],
        ));
        let screen_reader = tokio::spawn(self.clone().read_screen(conn.clone(), generation));
        let mut ping = tokio::time::interval(PING_INTERVAL);
        let mut rekey = tokio::time::interval(REKEY_CHECK);
        let mut authed = false;

        let end = loop {
            tokio::select! {
                msg = control.recv() => match msg {
                    None => break End::Left,
                    Some(msg) => {
                        let leaving = matches!(msg, ClientControl::Leave {});
                        let _ = write(&mut send, &msg).await;
                        if leaving {
                            let _ = send.finish();
                            break End::Left;
                        }
                    }
                },
                frame = frames.recv() => {
                    let Some(msg) = frame else {
                        break End::Lost("control stream closed".into());
                    };
                    match msg {
                        ServerControl::Ready { participant_id, room_id, bitrate, participants, sharing, share_audio, cameras, filming } => {
                            authed = true;
                            let same_room = std::mem::replace(channel, room_id) == room_id;
                            self.on_ready(generation, participant_id, room_id, bitrate, participants);
                            // Nothing is watched any more. My share goes on in the room it was
                            // started for; in another one, others would see it.
                            let ended = self.with_session(generation, |s| {
                                s.sharing = sharing.into_iter().collect();
                                s.share_audio = share_audio;
                                s.watching.clear();
                                s.cameras = cameras;
                                s.filming = filming.into_iter().collect();
                                s.watching_cameras.clear();
                                // As with the share: on again only in the room it was turned on in.
                                let filmed = s.my_camera;
                                s.my_camera = filmed && same_room && cameras;
                                s.camera_demand = ShareDemand::default();
                                if s.my_camera {
                                    let _ = s.control.send(ClientControl::CameraStart {
                                        low_layer: true,
                                    });
                                }
                                let was = s.my_share;
                                s.my_share = was && same_room;
                                s.my_watchers = None;
                                s.my_low = None;
                                s.my_codec = VideoCodec::H264;
                                if s.my_share {
                                    let _ = s.control.send(ClientControl::ShareStart {
                                        low_layer: s.my_caps.low_layer,
                                        encodes: s.my_caps.encodes.clone(),
                                    });
                                }
                                (was && !s.my_share, filmed && !s.my_camera)
                            });
                            let ended = match ended.unwrap_or_default() {
                                (true, true) => Some("screen share and camera"),
                                (true, false) => Some("screen share"),
                                (false, true) => Some("camera"),
                                (false, false) => None,
                            };
                            if let Some(what) = ended {
                                self.emit(CoreEvent::Info(format!(
                                    "You were moved to another channel, so your {what} ended"
                                )));
                            }
                            self.emit(CoreEvent::ScreenShares);
                        }
                        ServerControl::ParticipantJoined(p) => self.on_joined(generation, p),
                        ServerControl::VoiceKey { from, key } => {
                            tokio::spawn(self.clone().receive_voice_key(generation, from, key));
                        }
                        ServerControl::ShareStarted { participant_id } => {
                            self.with_session(generation, |s| s.sharing.insert(participant_id));
                            self.emit(CoreEvent::ScreenShares);
                        }
                        ServerControl::ShareStopped { participant_id } => {
                            self.with_session(generation, |s| {
                                s.sharing.remove(&participant_id);
                                s.watching.remove(&participant_id);
                            });
                            self.voice().engine.remove_share(participant_id);
                            self.emit(CoreEvent::ScreenShares);
                        }
                        ServerControl::KeyframeRequested { layer, recovery } => {
                            self.emit(CoreEvent::KeyframeRequested {
                                source: VideoSource::Screen,
                                low: layer == VideoLayer::Low,
                                recovery,
                            });
                        }
                        ServerControl::ShareWatchers { count, low, codec } => {
                            self.with_session(generation, |s| {
                                if s.my_share {
                                    s.my_watchers = Some(count);
                                    s.my_low = low;
                                    s.my_codec = codec;
                                }
                            });
                            self.emit(CoreEvent::ScreenShares);
                        }
                        ServerControl::CameraStarted { participant_id } => {
                            self.with_session(generation, |s| s.filming.insert(participant_id));
                            self.emit(CoreEvent::ScreenShares);
                        }
                        ServerControl::CameraStopped { participant_id } => {
                            self.with_session(generation, |s| {
                                s.filming.remove(&participant_id);
                                s.watching_cameras.remove(&participant_id);
                            });
                            self.emit(CoreEvent::ScreenShares);
                        }
                        ServerControl::CameraKeyframeRequested { layer, recovery } => {
                            self.emit(CoreEvent::KeyframeRequested {
                                source: VideoSource::Camera,
                                low: layer == VideoLayer::Low,
                                recovery,
                            });
                        }
                        ServerControl::CameraWatchers { count, low } => {
                            self.with_session(generation, |s| {
                                s.camera_demand = ShareDemand {
                                    watchers: Some(count),
                                    low: Some(low),
                                    codec: VideoCodec::H264,
                                };
                            });
                            self.emit(CoreEvent::ScreenShares);
                        }
                        ServerControl::ParticipantLeft { participant_id } => {
                            self.on_left(generation, participant_id);
                        }
                        ServerControl::ServerState { server_mute, server_deaf } => {
                            {
                                let mut state = self.voice().state();
                                state.server_mute = server_mute;
                                state.server_deaf = server_deaf;
                            }
                            self.apply_self_state();
                        }
                        ServerControl::BitrateChanged { bitrate } => {
                            self.voice().engine.set_bitrate(bitrate);
                        }
                        ServerControl::Moved { token } => {
                            let _ = write(&mut send, &ClientControl::Switch { token }).await;
                        }
                        ServerControl::Kicked { reason } => break End::Kicked(reason),
                        ServerControl::Pong { t } => {
                            let ping_ms = u32::try_from((now_ms() as u64).saturating_sub(t)).unwrap_or(u32::MAX);
                            let now = self.voice().engine.voice_loss();
                            let loss_pct = self
                                .with_session(generation, |s| s.loss_base)
                                .flatten()
                                .map_or(0.0, |base| now.since(base).lost_percent());
                            if self.with_session(generation, |s| s.connected_once) == Some(true) {
                                let _ = self.set_status(generation, VoiceStatus::Connected { ping_ms, loss_pct });
                            }
                        }
                        ServerControl::Error { message, .. } => {
                            if !authed {
                                break End::Failed(message);
                            }
                            self.fail_pending(generation, message);
                            self.video_refused(generation);
                        }
                    }
                }
                datagram = conn.read_datagram() => match datagram {
                    // What does not open is not played: no key yet, or not from who it claims.
                    // The guard is a temporary of this statement alone: not held while the
                    // packet is handed on below (nor nested with the state lock).
                    Ok(data) => {
                        let opened = self.voice().crypto.lock_any().open_audio(&data);
                        match opened {
                        Some((AudioKind::Voice, sender, plain)) => {
                            self.voice().engine.receive(sender, plain);
                        }
                        // Only from shares I watch (the server sends no others).
                        Some((AudioKind::Share, sender, plain)) => {
                            let watched = self
                                .voice()
                                .state()
                                .session
                                .as_ref()
                                .is_some_and(|s| s.watching.contains_key(&sender));
                            if watched {
                                self.voice().engine.receive_share(sender, plain);
                            }
                        }
                        None => {}
                        }
                    }
                    Err(err) => break End::Lost(err.to_string()),
                },
                _ = rekey.tick(), if authed => self.check_voice_keys(generation),
                _ = ping.tick() => {
                    let _ = write(&mut send, &ClientControl::Ping { t: now_ms() as u64 }).await;
                }
            }
        };
        reader.abort();
        screen_writer.abort();
        screen_reader.abort();
        {
            // Only this connection's: a newer one (a quick rejoin) may have set its own already.
            let mut out = lock(&self.voice().screen_out);
            if out.as_ref().is_some_and(|o| o.same_channel(&my_screen_out)) {
                *out = None;
            }
        }
        {
            let mut link = lock(&self.voice().link);
            if link
                .as_ref()
                .is_some_and(|c| c.stable_id() == conn.stable_id())
            {
                *link = None;
            }
        }
        if matches!(end, End::Left | End::Kicked(_)) {
            // Let `leave` reach the server before closing.
            let _ = tokio::time::timeout(Duration::from_millis(500), send.stopped()).await;
            conn.close(0u32.into(), b"bye");
        }
        end
    }

    fn with_session<T>(&self, generation: u64, f: impl FnOnce(&mut Session) -> T) -> Option<T> {
        let mut state = self.voice().state();
        state
            .session
            .as_mut()
            .filter(|s| s.generation == generation)
            .map(f)
    }

    fn set_status(&self, generation: u64, status: VoiceStatus) -> Option<()> {
        self.with_session(generation, |s| s.status = status.clone())?;
        self.emit(CoreEvent::VoiceStatus(status));
        Some(())
    }

    fn on_ready(
        &self,
        generation: u64,
        participant_id: u16,
        room_id: Id,
        bitrate: u32,
        participants: Vec<Participant>,
    ) {
        let me = self.with_session(generation, |s| {
            s.channel = room_id;
            s.participants = participants
                .iter()
                .map(|p| (p.participant_id, p.user_id))
                .collect();
            self.set_listeners(!s.participants.is_empty());
            s.connected_once = true;
            s.loss_base
                .get_or_insert_with(|| self.voice().engine.voice_loss());
            // A new room or connection: new participant IDs and new keys.
            s.keyed_for = None;
            s.rekeying = false;
            s.key_epoch += 1;
            s.no_keys.clear();
            if let Some(pending) = s.pending.take() {
                let _ = pending.send(Ok(()));
            }
            s.inst.clone()
        });
        if me.is_some() {
            self.voice().crypto.lock_any().reset();
        }
        let Some(inst) = me else {
            return;
        };
        let me_id = self.store().instance(&inst).and_then(|s| s.me_id());
        self.with_session(generation, |s| s.me = me_id);
        let _ = participant_id;
        let engine = &self.voice().engine;
        engine.clear_participants();
        for p in &participants {
            self.configure_participant(&inst, p);
        }
        engine.set_bitrate(bitrate);
        self.apply_audio_settings();
        self.apply_self_state();
        engine.set_transmitting(true);
        engine.play_sound(Sound::Join);
        let _ = self.set_status(
            generation,
            VoiceStatus::Connected {
                ping_ms: 0,
                loss_pct: 0.0,
            },
        );
    }

    fn set_listeners(&self, any: bool) {
        self.voice().listeners.store(any, Ordering::Relaxed);
    }

    /// Whether my audio goes out: only while someone else is in the room.
    pub fn voice_has_listeners(&self) -> bool {
        self.voice().listeners.load(Ordering::Relaxed)
    }

    fn configure_participant(&self, inst: &str, p: &Participant) {
        let engine = &self.voice().engine;
        engine.set_volume(p.participant_id, self.user_volume(inst, p.user_id));
        engine.set_local_mute(p.participant_id, self.user_muted(inst, p.user_id));
    }

    fn on_joined(&self, generation: u64, p: Participant) {
        let Some(inst) = self.with_session(generation, |s| {
            s.participants.insert(p.participant_id, p.user_id);
            self.set_listeners(true);
            s.inst.clone()
        }) else {
            return;
        };
        self.configure_participant(&inst, &p);
        self.voice().engine.play_sound(Sound::Join);
    }

    fn on_left(&self, generation: u64, participant_id: u16) {
        let left = self.with_session(generation, |s| {
            let filmed = s.filming.remove(&participant_id);
            let shared = s.sharing.remove(&participant_id) || filmed;
            s.watching.remove(&participant_id);
            s.watching_cameras.remove(&participant_id);
            let user = s.participants.remove(&participant_id);
            self.set_listeners(!s.participants.is_empty());
            (shared, user.map(|user| (s.inst.clone(), user)))
        });
        let left = left.map(|(shared, left)| {
            if shared {
                self.emit(CoreEvent::ScreenShares);
            }
            left
        });
        self.voice().engine.remove_participant(participant_id);
        self.voice()
            .crypto
            .lock_any()
            .remove_participant(participant_id);
        if let Some(Some((inst, user))) = left {
            self.set_speaking(inst, user, false);
            self.voice().engine.play_sound(Sound::Leave);
        }
    }

    /// Fails a waiting `join_voice` with `message`.
    /// The server refused something. A share or camera it has not answered for yet (it always says
    /// how many watch) is what it refused: it ends, instead of being sent to nobody.
    fn video_refused(&self, generation: u64) {
        let (share, camera) = self
            .with_session(generation, |s| {
                // Servers that know no cameras say nothing about an accepted share either.
                let share = s.cameras && s.my_share && s.my_watchers.is_none();
                let camera = s.my_camera && s.camera_demand.watchers.is_none();
                s.my_share &= !share;
                s.my_camera &= !camera;
                (share, camera)
            })
            .unwrap_or_default();
        let what = match (share, camera) {
            (false, false) => return,
            (true, false) => "share your screen",
            (false, true) => "use your camera",
            (true, true) => "share your screen or use your camera",
        };
        self.emit(CoreEvent::Info(format!(
            "You are not allowed to {what} in this channel"
        )));
        self.emit(CoreEvent::ScreenShares);
    }

    fn fail_pending(&self, generation: u64, message: String) {
        self.with_session(generation, |s| {
            if let Some(pending) = s.pending.take() {
                let _ = pending.send(Err(message));
            }
        });
    }

    /// The server or the network ended the session.
    fn session_ended(&self, generation: u64, message: Option<String>) {
        let session = {
            let mut state = self.voice().state();
            if state
                .session
                .as_ref()
                .is_some_and(|s| s.generation == generation)
            {
                state.session.take()
            } else {
                None
            }
        };
        if let Some(mut session) = session {
            session.task = None;
            self.close_session(session, true);
            if let Some(message) = message {
                self.emit(CoreEvent::Error(message));
            }
        }
    }

    /// Handles a non-packet engine event (on the core's runtime).
    pub(crate) fn audio_event(&self, event: AudioEvent) {
        match event {
            AudioEvent::Packet(_) => {}
            AudioEvent::Speaking {
                participant,
                speaking,
            } => {
                let who = {
                    let state = self.voice().state();
                    state.session.as_ref().and_then(|s| {
                        let user = match participant {
                            Some(pid) => s.participants.get(&pid).copied(),
                            None => s.me,
                        };
                        user.map(|u| (s.inst.clone(), u))
                    })
                };
                if let Some((inst, user)) = who {
                    self.set_speaking(inst, user, speaking);
                }
            }
            AudioEvent::InputLevel { db, open } => self.emit(CoreEvent::InputLevel { db, open }),
            AudioEvent::DeviceChanged { input, name } => {
                let what = if input { "Microphone" } else { "Speakers" };
                self.emit(CoreEvent::Error(format!(
                    "{what} unavailable; now using {name}"
                )));
            }
            AudioEvent::DeviceError {
                input,
                problem,
                message,
            } => self.set_device_issue(input, Some(DeviceIssue { problem, message })),
            AudioEvent::DeviceRecovered { input } => self.set_device_issue(input, None),
        }
    }
}

impl Core {
    /// The microphone (`input`) or speakers that cannot be opened right now, if any.
    pub fn device_issue(&self, input: bool) -> Option<DeviceIssue> {
        self.voice().state().device_issues[usize::from(input)].clone()
    }

    /// Keeps the new state and tells the UI, only when it changed: a device that keeps failing
    /// is one notice, not one per retry.
    fn set_device_issue(&self, input: bool, issue: Option<DeviceIssue>) {
        let changed = {
            let mut state = self.voice().state();
            let slot = &mut state.device_issues[usize::from(input)];
            let changed = *slot != issue;
            *slot = issue.clone();
            changed
        };
        if changed {
            self.emit(CoreEvent::DeviceIssue { input, issue });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_whole_voice_section_is_saved() {
        use crate::config::ClientConfig;
        use crate::core::CoreOptions;
        let (core, _events) = Core::new(ClientConfig::default(), CoreOptions::in_memory("t"));
        let mut voice = core.config().voice;
        voice.overlay = true;
        voice.overlay_opacity = 0.4;
        voice.overlay_corner = config::OverlayCorner::BottomRight;
        voice.overlay_names = false;
        voice.sounds = false;
        core.set_voice_config(voice).unwrap();
        let saved = core.config().voice;
        assert!(saved.overlay && !saved.overlay_names);
        assert_eq!(saved.overlay_corner, config::OverlayCorner::BottomRight);
        assert!((saved.overlay_opacity - 0.4).abs() < 1e-9);
        assert!(!saved.sounds, "the engine's own fields are saved too");
    }

    #[tokio::test]
    async fn a_device_that_keeps_failing_is_one_event() {
        use crate::config::ClientConfig;
        use crate::core::CoreOptions;
        let (core, mut events) = Core::new(ClientConfig::default(), CoreOptions::in_memory("t"));
        let blocked = || AudioEvent::DeviceError {
            input: true,
            problem: DeviceProblem::Blocked,
            message: "access is denied".into(),
        };
        // The engine tells once per streak, but a second streak with the same reason (after a
        // device change, say) is no news either.
        core.audio_event(blocked());
        core.audio_event(blocked());
        assert!(core.device_issue(true).is_some());
        assert!(core.device_issue(false).is_none());
        core.audio_event(AudioEvent::DeviceRecovered { input: true });
        assert!(core.device_issue(true).is_none());
        let mut got = Vec::new();
        while let Some(event) = events.try_recv() {
            if let CoreEvent::DeviceIssue { input, issue } = event {
                got.push((input, issue.is_some()));
            }
        }
        assert_eq!(got, vec![(true, true), (true, false)]);
    }

    #[test]
    fn settings_map_both_ways() {
        let mut v = config::Voice::default();
        let s = audio_settings(&v);
        assert_eq!(s.input_device, None);
        assert_eq!(s.mode, InputMode::VoiceActivity);
        assert_eq!(s.vad_sensitivity_db, -50.0);
        assert_eq!(s.ptt_release_delay, Duration::from_millis(150));
        let changed = AudioSettings {
            input_device: Some("Yeti X".into()),
            mode: InputMode::PushToTalk,
            sounds_volume: 0.25,
            ..s
        };
        store_settings(&mut v, &changed);
        assert_eq!(v.input_device, "Yeti X");
        assert_eq!(v.output_device, "default");
        assert_eq!(v.mode, config::VoiceMode::PushToTalk);
        assert_eq!(v.sounds_volume, 0.25);
        assert_eq!(audio_settings(&v), changed);
    }

    struct Silence;

    impl hermes_audio::VirtualIo for Silence {
        fn read(&mut self, frame: &mut [f32; hermes_audio::FRAME]) {
            frame.fill(0.0);
        }
        fn write(&mut self, _: &[f32; hermes_audio::FRAME]) {}
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn volume_saves_run_in_the_background_and_keep_the_newest() {
        let dir = std::env::temp_dir().join(format!("hermes-voice-volumes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(crate::volumes::USER_VOLUMES_FILE);
        let (events, _events) = mpsc::unbounded_channel();
        let voice = Voice::new(
            Io::Virtual(Box::new(Silence)),
            AudioSettings::default(),
            UserVolumes::load(&path),
            events,
        );
        // A slider being dragged.
        for step in 0..=20 {
            lock(&voice.volumes).set_unsaved("a", Id(1), step as f32 / 10.0);
            voice.save_volumes().unwrap();
        }
        lock(&voice.volumes).set_share_unsaved("a", Id(1), 0.5);
        voice.save_volumes().unwrap();
        let saved = async {
            loop {
                let loaded = UserVolumes::load(&path);
                if loaded.get("a", Id(1)) == 2.0 && loaded.get_share("a", Id(1)) == 0.5 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), saved)
            .await
            .expect("the newest volumes are saved");
        let _ = std::fs::remove_dir_all(dir);
    }
}
