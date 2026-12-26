//! `Core`: the UI-facing API (PLAN.md section 14.2). It owns the instances (REST client, gateway
//! task, outbox), the store, the config and the known hosts, and reports everything through one
//! event stream.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::{self, Write as _};
use std::ops::Deref;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use hermes_proto::api::{HistoryQuery, InstanceResponse, LoginRequest, RegisterRequest};
use hermes_proto::compat::{features, has_feature};
use hermes_proto::gateway::{ServerEvent, SpaceSnapshot};
use hermes_proto::id::Id;
use hermes_proto::markup;
use hermes_proto::models::{Attachment, Invite, Message, PresenceStatus, Thread, ThreadListing};
use hermes_proto::{ErrorCode, MIN_SERVER_PROTOCOL};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use crate::address::{AddressError, Fingerprint, HostPort};
use crate::config::{self, ClientConfig, ConfigError, ConfigPaths, InstanceEntry};
use crate::gateway::{self, Command, ConnStatus, Gateway, GatewayEvent};
use crate::key_backup::{PASSWORD_ASKED, derive};
use crate::key_transfer::{AccountKey, LockKey};
use crate::known_hosts::KnownHosts;
use crate::notify::{self, Notification};
use crate::password::{self, UnlockSecret};
use crate::read_marks::LocalReadMarks;
use crate::rest::{self, Rest};
use crate::store::{
    Changed, HistoryAnchor, InstanceStore, LocalId, PAGE, PendingMessage, PendingState,
    SNAPSHOT_MEMBER_CAP,
};
use crate::sync::{LockAny, RwLockAny};
use crate::tls::{Recorder, Trust};
use crate::tokens::TokenStore;
use crate::voice::{Voice, VoiceStatus};
use crate::volumes::UserVolumes;
use hermes_audio::Io;

/// `host`, plus `:port` when not 7700 (the `id` of `[[instances]]`).
pub type InstanceId = String;

/// Unsent messages kept while offline (section 14.3).
pub const MAX_QUEUED: usize = 50;
const READ_DEBOUNCE: Duration = Duration::from_secs(1);
const TYPING_THROTTLE: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    InstanceStatus {
        inst: InstanceId,
        status: ConnStatus,
    },
    StoreChanged {
        inst: InstanceId,
        what: Changed,
    },
    Notification {
        inst: InstanceId,
        notification: Notification,
    },
    /// A new message in a chat asked for with [`Core::follow_chats`].
    NewMessage {
        inst: InstanceId,
        message: Box<Message>,
    },
    IncomingCall {
        inst: InstanceId,
        channel: Id,
        caller: Id,
    },
    /// The ringing for a call stopped (the caller left, or you joined from elsewhere).
    CallRingStopped {
        inst: InstanceId,
        channel: Id,
    },
    /// Someone I called declined.
    CallDeclined {
        inst: InstanceId,
        channel: Id,
        user: Id,
    },
    /// `config.toml` changed on disk and was reloaded.
    ConfigReloaded {
        warnings: Vec<String>,
    },
    /// Something the user should see (failed background action).
    Error(String),
    /// Something the user should know, that went fine.
    Info(String),
    VoiceStatus(VoiceStatus),
    /// Someone in your voice room (you included) started or stopped speaking.
    Speaking {
        inst: InstanceId,
        user: Id,
        speaking: bool,
    },
    /// Microphone level in dBFS, 50 times a second while [`Core::set_level_meter`] is on, and
    /// whether the microphone would go through now (the input mode's gate is open).
    InputLevel {
        db: f32,
        open: bool,
    },
    /// The microphone (`input`) or speakers cannot be opened (`Some`), or work again (`None`).
    /// Sent when that changes, not for every retry ([`Core::device_issue`]).
    DeviceIssue {
        input: bool,
        issue: Option<crate::voice::DeviceIssue>,
    },
    /// Who shares their screen in your voice room changed, or your own share started or
    /// stopped ([`Core::screen_sharers`], [`Core::sharing_screen`]).
    ScreenShares,
    /// Someone needs a keyframe of your screen share (of its low layer if `low`): encode the
    /// next frame as one, or with `recovery` as a recovery frame if the encoder can.
    KeyframeRequested {
        source: hermes_proto::voice::VideoSource,
        low: bool,
        recovery: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    Address(AddressError),
    Rest(rest::Error),
    Config(String),
    UnknownInstance(InstanceId),
    /// The server speaks another protocol version.
    UnsupportedProtocol {
        server: u32,
    },
    /// Not CA-valid and not pinned: show the fingerprint and ask (trust on first use).
    UntrustedCertificate(Fingerprint),
    /// The pinned fingerprint changed: refuse, with an explicit "trust the new one" action.
    CertificateChanged {
        pinned: Fingerprint,
        now: Fingerprint,
    },
    /// Reading or writing a file failed.
    Io(String),
    /// Joining or keeping voice failed.
    Voice(String),
    /// Encrypting or decrypting failed, or it is not safe to send yet (a new device, keys not
    /// shared with this device).
    Encryption(String),
    /// Whoever runs a bot has a new device that stands for it: [`Core::acknowledge_user`] once the
    /// person says it is theirs.
    NewOwnerDevice {
        owner: Id,
        name: String,
    },
    /// The account has a key backup this device cannot open: use its recovery key, or replace it
    /// on purpose ([`Core::replace_recovery_key`]).
    BackupExists,
    /// This instance has no account keys yet: not signed in, or still starting.
    NotSignedIn,
    /// Not done on purpose: too large a file, voice needed first.
    Refused(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::Address(e) => e.fmt(f),
            CoreError::Rest(e) => e.fmt(f),
            CoreError::Config(e) => f.write_str(e),
            CoreError::UnknownInstance(id) => write!(f, "no instance {id}"),
            CoreError::NewOwnerDevice { name, .. } => write!(
                f,
                "{name}, who runs this bot, has a new device that you have not confirmed, so \
                 nothing was sent"
            ),
            CoreError::BackupExists => f.write_str(
                "This account already has a recovery key. Use it to bring your keys here.",
            ),
            CoreError::UnsupportedProtocol { server } => write!(
                f,
                "this server uses protocol version {server}, older than this client can talk to \
                 ({MIN_SERVER_PROTOCOL}); the server needs an update"
            ),
            CoreError::UntrustedCertificate(fp) => write!(
                f,
                "the server's certificate is self-signed; its fingerprint is {}",
                fp.colon_hex()
            ),
            CoreError::CertificateChanged { pinned, now } => write!(
                f,
                "the server's certificate changed (was {}, now {}). If the owner re-generated \
                 it, trust the new one; otherwise someone may be intercepting the connection",
                pinned.colon_hex(),
                now.colon_hex()
            ),
            CoreError::Io(e)
            | CoreError::Voice(e)
            | CoreError::Encryption(e)
            | CoreError::Refused(e) => f.write_str(e),
            CoreError::NotSignedIn => f.write_str("Not signed in yet"),
        }
    }
}

impl std::error::Error for CoreError {}

/// The text shown for an error: lets a front end that reports errors as text write `?`.
impl From<CoreError> for String {
    fn from(e: CoreError) -> String {
        e.to_string()
    }
}

impl From<rest::Error> for CoreError {
    fn from(e: rest::Error) -> Self {
        CoreError::Rest(e)
    }
}

impl From<AddressError> for CoreError {
    fn from(e: AddressError) -> Self {
        CoreError::Address(e)
    }
}

impl From<ConfigError> for CoreError {
    fn from(e: ConfigError) -> Self {
        CoreError::Config(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, CoreError>;

/// How the server certificate relates to what this client trusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertStatus {
    /// Valid for normal CA validation.
    Trusted,
    /// Matches the pinned fingerprint.
    Pinned,
    /// Self-signed and not pinned yet: ask the user.
    Unknown,
    /// Different from the pinned fingerprint.
    Changed { pinned: Fingerprint },
}

/// Result of probing an address before adding it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub host: HostPort,
    pub info: InstanceResponse,
    pub fingerprint: Fingerprint,
    pub cert: CertStatus,
}

/// A message to send.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub content: String,
    pub reply_to: Option<Id>,
    pub attachments: Vec<Attachment>,
    /// `content` is the question then, and there are no files.
    pub poll: Option<hermes_proto::api::NewPoll>,
}

/// All instance stores. Read with [`Core::store`].
#[derive(Debug, Default)]
pub struct Store {
    pub instances: HashMap<InstanceId, InstanceStore>,
}

impl Store {
    pub fn instance(&self, inst: &str) -> Option<&InstanceStore> {
        self.instances.get(inst)
    }
}

/// A read lock on the [`Store`] (see [`Core::store`]).
pub struct StoreRef<'a>(RwLockReadGuard<'a, Store>, Held);

/// A write lock on the [`Store`] (see [`Core::store_mut`]).
pub(crate) struct StoreMut<'a>(RwLockWriteGuard<'a, Store>, Held);

#[cfg(debug_assertions)]
thread_local! {
    /// Store locks this thread holds.
    static HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Counts a store lock this thread holds while it lives. Locking the store again on a thread
/// that holds it panics in debug builds: it can deadlock.
struct Held;

impl Held {
    fn new() -> Held {
        #[cfg(debug_assertions)]
        HELD.with(|h| {
            assert!(
                h.get() == 0,
                "the store is locked again on a thread that already holds it; this can deadlock"
            );
            h.set(h.get() + 1);
        });
        Held
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        HELD.with(|h| h.set(h.get() - 1));
    }
}

impl Deref for StoreRef<'_> {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.0
    }
}

impl Deref for StoreMut<'_> {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.0
    }
}

impl std::ops::DerefMut for StoreMut<'_> {
    fn deref_mut(&mut self) -> &mut Store {
        &mut self.0
    }
}

/// Options for [`Core::new`].
pub struct CoreOptions {
    /// Sent in `identify` (`hermes-gui`, `hermes-tui`).
    pub client_name: String,
    /// `None`: nothing is read from or written to disk (tests).
    pub paths: Option<ConfigPaths>,
    pub tokens: TokenStore,
    pub known_hosts: KnownHosts,
    pub user_volumes: UserVolumes,
    /// The audio devices, or a virtual device (voicebot, tests).
    pub audio: Io,
    /// How long what the server said about a channel's keys is used before asking again.
    /// [`DEFAULT_CHANNEL_STATE_MAX_AGE`] except in tests that wait it out.
    pub channel_state_max_age: Duration,
}

/// [`CoreOptions::channel_state_max_age`] outside tests.
pub const DEFAULT_CHANNEL_STATE_MAX_AGE: Duration = Duration::from_secs(15);

impl fmt::Debug for CoreOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreOptions")
            .field("client_name", &self.client_name)
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

impl CoreOptions {
    /// Real files in `paths`, tokens in the OS keyring.
    pub fn with_paths(
        client_name: &str,
        paths: ConfigPaths,
    ) -> std::result::Result<Self, ConfigError> {
        Ok(CoreOptions {
            client_name: client_name.to_owned(),
            known_hosts: KnownHosts::load(&paths.known_hosts())?,
            tokens: TokenStore::Keyring {
                fallback: paths.tokens(),
            },
            user_volumes: UserVolumes::load(&paths.user_volumes()),
            audio: Io::Devices,
            paths: Some(paths),
            channel_state_max_age: DEFAULT_CHANNEL_STATE_MAX_AGE,
        })
    }

    /// Sign-ins and keys in the config folder's `tokens.toml` instead of the credential store, for
    /// a portable folder with `sign_ins_in_folder` on. Without paths it changes nothing.
    pub fn sign_ins_in_folder(mut self) -> Self {
        if let Some(paths) = &self.paths {
            self.tokens = TokenStore::Folder(paths.tokens());
        }
        self
    }

    /// Everything in memory.
    pub fn in_memory(client_name: &str) -> Self {
        CoreOptions {
            client_name: client_name.to_owned(),
            paths: None,
            tokens: TokenStore::memory(),
            known_hosts: KnownHosts::in_memory(),
            user_volumes: UserVolumes::in_memory(),
            audio: Io::Devices,
            channel_state_max_age: DEFAULT_CHANNEL_STATE_MAX_AGE,
        }
    }
}

/// `StoreChanged` events in the stream that the UI has not received yet, per instance.
type Unseen = Arc<Mutex<HashMap<InstanceId, HashSet<Changed>>>>;

/// The event stream of a [`Core`].
///
/// A `StoreChanged` is not queued again while the same one (same instance and [`Changed`]) is
/// still waiting in the stream and no other event (but `InputLevel`) was queued since: the UI
/// reads the store when it handles the waiting one, after the later change was made, so it sees
/// both, and the order relative to other events stays as emitted. This keeps bursts from
/// piling up while the UI is busy (a burst of messages in one channel is one redraw, not
/// hundreds).
#[derive(Debug)]
pub struct CoreEvents {
    rx: mpsc::UnboundedReceiver<CoreEvent>,
    unseen: Unseen,
}

impl CoreEvents {
    pub async fn recv(&mut self) -> Option<CoreEvent> {
        let event = self.rx.recv().await;
        self.received(event)
    }

    pub fn try_recv(&mut self) -> Option<CoreEvent> {
        let event = self.rx.try_recv().ok();
        self.received(event)
    }

    /// Lets the next identical `StoreChanged` through again. Runs before the UI sees the
    /// event, so whatever it then reads from the store is at least as new as every change
    /// whose event was folded into this one.
    fn received(&self, event: Option<CoreEvent>) -> Option<CoreEvent> {
        if let Some(CoreEvent::StoreChanged { inst, what }) = &event
            && let Some(waiting) = self.unseen.lock_any().get_mut(inst.as_str())
        {
            waiting.remove(what);
        }
        event
    }
}

impl futures_util::Stream for CoreEvents {
    type Item = CoreEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<CoreEvent>> {
        let event = std::task::ready!(self.rx.poll_recv(cx));
        Poll::Ready(self.received(event))
    }
}

mod outbox;
use outbox::Outbox;

type HistoryRequests = HashMap<(Id, HistoryAnchor), tokio::sync::watch::Sender<Option<Result<()>>>>;

#[derive(Debug)]
struct InstanceHandle {
    username: String,
    history: Mutex<HistoryRequests>,
    rest: Rest,
    gateway: Gateway,
    status: Mutex<ConnStatus>,
    /// Since when the status has not been `Connected`; `None` while connected.
    down_since: Mutex<Option<std::time::Instant>>,
    connected: tokio::sync::watch::Sender<bool>,
    outbox: Outbox,
    /// channel → newest message to ack, waiting for the debounce or a reconnect after a failed
    /// send.
    read_marks: Mutex<HashMap<Id, Id>>,
    /// A send of the read marks is scheduled.
    read_debounce: AtomicBool,
    typing_sent: Mutex<HashMap<Id, Instant>>,
}

#[derive(Debug, Default)]
struct Focus {
    app_focused: bool,
    visible: HashSet<(InstanceId, Id)>,
}

/// Every lock here is taken with `lock_any`, `read_any` or `write_any` (`crate::sync`):
/// tokio keeps running after a task panics, and a lock that task held must not make every later
/// call (and the UI reading the store) panic too. The state stays usable; at worst one update is
/// half applied.
pub(crate) struct Inner {
    client_name: String,
    paths: Option<ConfigPaths>,
    pub(crate) config: RwLock<ClientConfig>,
    known_hosts: Mutex<KnownHosts>,
    tokens: TokenStore,
    store: RwLock<Store>,
    instances: Mutex<HashMap<InstanceId, Arc<InstanceHandle>>>,
    events: mpsc::UnboundedSender<CoreEvent>,
    /// Shared with [`CoreEvents`].
    unseen: Unseen,
    next_local: AtomicU64,
    focus: Mutex<Focus>,
    presence: Mutex<PresenceStatus>,
    watcher: Mutex<Option<::notify::RecommendedWatcher>>,
    pub(crate) voice: Voice,
    pub(crate) accounts: crate::secure::Accounts,
    /// Recovery keys and device links (`key_recovery`).
    pub(crate) recovery: crate::key_recovery::Recovery,
    pub(crate) pictures: crate::picture_cache::PictureCache,
    pub(crate) backups: crate::key_backup::Backups,
    /// What I have read, kept on this device while syncing read marks is off.
    local_reads: Mutex<LocalReadMarks>,
    /// [`CoreOptions::channel_state_max_age`], in milliseconds.
    pub(crate) channel_state_max_age_ms: i64,
    /// The messages notified about lately, as (server, message), so a message two of my
    /// accounts on one server both see notifies once (#100).
    notified: Mutex<std::collections::VecDeque<(String, Id)>>,
    /// The chats whose new messages are told ([`CoreEvent::NewMessage`]).
    followed: Mutex<HashSet<(InstanceId, Id)>>,
}

/// How many notified messages [`Inner::notified`] remembers.
const NOTIFIED_KEPT: usize = 256;

/// The client core. Cheap to clone. Must be created inside a tokio runtime.
#[derive(Clone)]
pub struct Core {
    pub(crate) inner: Arc<Inner>,
}

impl fmt::Debug for Core {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Core").finish_non_exhaustive()
    }
}

/// Sends the waiting read marks; a mark is dropped once the server has it, and kept (for the
/// next reconnect) when sending failed.
async fn send_read_marks(handle: &InstanceHandle) {
    let marks: Vec<(Id, Id)> = handle
        .read_marks
        .lock_any()
        .iter()
        .map(|(c, m)| (*c, *m))
        .collect();
    for (channel, message) in marks {
        let done = match handle.rest.ack(channel, message).await {
            Ok(()) => true,
            Err(err) => {
                tracing::info!("ack {channel}: {err}");
                // Not a network error: the message or channel is gone, no use trying again.
                !err.is_network()
            }
        };
        let mut marks = handle.read_marks.lock_any();
        // A newer mark that came meanwhile still waits.
        if done && marks.get(&channel) == Some(&message) {
            marks.remove(&channel);
        }
    }
}

/// Unix ms now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

const fn presence_name(status: PresenceStatus) -> &'static str {
    match status {
        PresenceStatus::Online => "online",
        PresenceStatus::Idle => "idle",
        PresenceStatus::Dnd => "dnd",
        PresenceStatus::Invisible => "invisible",
    }
}

fn parse_presence(name: &str) -> PresenceStatus {
    match name {
        "idle" => PresenceStatus::Idle,
        "dnd" => PresenceStatus::Dnd,
        "invisible" => PresenceStatus::Invisible,
        _ => PresenceStatus::Online,
    }
}

/// The status an account shows: its own (`own`, a status name) or, when it has none, the
/// shared one. Going idle by itself reaches an account that chose Online for itself too, since
/// I am away from all of them alike (#100).
fn account_presence(shared: PresenceStatus, own: &str) -> PresenceStatus {
    if own.is_empty() {
        return shared;
    }
    match parse_presence(own) {
        PresenceStatus::Online if shared == PresenceStatus::Idle => PresenceStatus::Idle,
        own => own,
    }
}

/// A random UUID v4 string, used as the message nonce.
pub fn uuid_v4() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().fold(String::with_capacity(32), |mut hex, x| {
        let _ = write!(hex, "{x:02x}");
        hex
    });
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

impl Core {
    pub fn new(config: ClientConfig, options: CoreOptions) -> (Core, CoreEvents) {
        let presence = parse_presence(&config.general.presence);
        // rustls needs a process-wide provider for reqwest's internals.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (tx, rx) = mpsc::unbounded_channel();
        let unseen = Unseen::default();
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        let voice = Voice::new(
            options.audio,
            crate::voice::audio_settings(&config.voice),
            options.user_volumes,
            audio_tx,
        );
        let local_reads = options
            .paths
            .as_ref()
            .map_or_else(LocalReadMarks::in_memory, |p| {
                LocalReadMarks::load(&p.read_marks())
            });
        let core = Core {
            inner: Arc::new(Inner {
                local_reads: Mutex::new(local_reads),
                channel_state_max_age_ms: i64::try_from(options.channel_state_max_age.as_millis())
                    .unwrap_or(i64::MAX),
                client_name: options.client_name,
                paths: options.paths,
                config: RwLock::new(config),
                known_hosts: Mutex::new(options.known_hosts),
                tokens: options.tokens,
                store: RwLock::new(Store::default()),
                instances: Mutex::new(HashMap::new()),
                events: tx,
                unseen: unseen.clone(),
                next_local: AtomicU64::new(1),
                focus: Mutex::new(Focus {
                    app_focused: true,
                    visible: HashSet::new(),
                }),
                presence: Mutex::new(presence),
                watcher: Mutex::new(None),
                voice,
                accounts: Mutex::default(),
                recovery: Default::default(),
                pictures: Default::default(),
                backups: Default::default(),
                notified: Mutex::default(),
                followed: Mutex::default(),
            }),
        };
        core.spawn_ticker();
        core.spawn_audio_events(audio_rx);
        (core, CoreEvents { rx, unseen })
    }

    /// Engine events (speaking, levels, devices) into core events. Holds the core weakly.
    fn spawn_audio_events(&self, mut rx: mpsc::UnboundedReceiver<hermes_audio::AudioEvent>) {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                Core { inner }.audio_event(event);
            }
        });
    }

    pub(crate) fn emit(&self, event: CoreEvent) {
        match event {
            CoreEvent::StoreChanged { inst, what } => self.changed(&inst, [what]),
            // A meter reading says nothing about the store, so changes fold across it.
            event @ CoreEvent::InputLevel { .. } => {
                let _ = self.inner.events.send(event);
            }
            event => {
                // Changes after this event are reported after it, never folded into one
                // before it (`Changed::All` after `LoggedOut` must come after it).
                let mut unseen = self.inner.unseen.lock_any();
                unseen.clear();
                let _ = self.inner.events.send(event);
            }
        }
    }

    pub(crate) fn tokens(&self) -> &TokenStore {
        &self.inner.tokens
    }

    /// Emits `StoreChanged` for each `what`, unless the same one is still waiting in the
    /// stream (see [`CoreEvents`]). Call it after changing the store.
    pub(crate) fn changed(&self, inst: &str, what: impl IntoIterator<Item = Changed>) {
        let mut unseen = self.inner.unseen.lock_any();
        for what in what {
            let fresh = match unseen.get_mut(inst) {
                Some(waiting) => waiting.insert(what),
                None => {
                    unseen.insert(inst.to_owned(), HashSet::from([what]));
                    true
                }
            };
            if fresh {
                let _ = self.inner.events.send(CoreEvent::StoreChanged {
                    inst: inst.to_owned(),
                    what,
                });
            }
        }
    }

    /// Whether notifications are on, without cloning the whole config (once per message).
    fn notifications_enabled(&self) -> bool {
        self.inner.config.read_any().notifications.enabled
    }

    /// Read access to every instance's state. Do not hold it across an `.await`, and do not
    /// call `store()` (or anything that locks the store) while holding it: the lock lets
    /// waiting writers go first, so a second read on the same thread waits for a writer that
    /// waits for the first read, and the thread hangs. Debug builds panic on that instead.
    pub fn store(&self) -> StoreRef<'_> {
        let held = Held::new();
        let guard = self.inner.store.read_any();
        StoreRef(guard, held)
    }

    /// The store, to change it. Counted like [`Core::store`]: `f` of [`Core::with_store`] must
    /// not lock it again.
    pub(crate) fn store_mut(&self) -> StoreMut<'_> {
        let held = Held::new();
        let guard = self.inner.store.write_any();
        StoreMut(guard, held)
    }

    pub(crate) fn with_store<T>(
        &self,
        inst: &str,
        f: impl FnOnce(&mut InstanceStore) -> T,
    ) -> Option<T> {
        self.store_mut().instances.get_mut(inst).map(f)
    }

    pub fn config(&self) -> ClientConfig {
        self.inner.config.read_any().clone()
    }

    /// Reads from the configuration without copying all of it. `f` must not call the core.
    pub fn with_config<T>(&self, f: impl FnOnce(&ClientConfig) -> T) -> T {
        f(&self.inner.config.read_any())
    }

    pub fn paths(&self) -> Option<&ConfigPaths> {
        self.inner.paths.as_ref()
    }

    pub(crate) fn save_config(&self) -> Result<()> {
        if let Some(paths) = &self.inner.paths {
            let config = self.config();
            config::save(&paths.config(), &config)?;
        }
        Ok(())
    }

    /// Changes the config in code (`|c| c.buffer.compact = true`) and writes `config.toml`.
    /// Comments and unknown keys in the file stay as they were.
    pub fn update_config(&self, change: impl FnOnce(&mut ClientConfig)) -> Result<()> {
        change(&mut self.inner.config.write_any());
        self.save_config()
    }

    /// Changes one setting given as text (`:set buffer.group_minutes 10`, the TUI) and writes
    /// `config.toml`. Code that knows the setting uses [`Core::update_config`].
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let new = config::set_value(&self.config(), key, value)?;
        *self.inner.config.write_any() = new;
        self.save_config()
    }

    /// Starts watching `config.toml` for changes (hot reload).
    pub fn watch_config(&self) -> Result<()> {
        let Some(paths) = &self.inner.paths else {
            return Ok(());
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let watcher =
            config::watch(paths.config(), tx).map_err(|e| CoreError::Io(e.to_string()))?;
        *self.inner.watcher.lock_any() = Some(watcher);
        let core = self.clone();
        tokio::spawn(async move {
            while let Some(result) = rx.recv().await {
                match result {
                    Ok(loaded) => {
                        *core.inner.config.write_any() = loaded.config;
                        core.apply_audio_settings();
                        core.emit(CoreEvent::ConfigReloaded {
                            warnings: loaded.warnings,
                        });
                    }
                    Err(err) => core.emit(CoreEvent::Error(format!("config not reloaded: {err}"))),
                }
            }
        });
        Ok(())
    }

    // ---- instances ------------------------------------------------------------------------

    /// Signed-in usernames by host, for scoping desktop media caches.
    pub fn connected_accounts(&self) -> HashMap<InstanceId, String> {
        self.inner
            .instances
            .lock_any()
            .iter()
            .map(|(host, handle)| (host.clone(), handle.username.clone()))
            .collect()
    }

    pub fn instance_ids(&self) -> Vec<InstanceId> {
        self.with_config(|c| c.instances.iter().map(|i| i.id.clone()).collect())
    }

    pub fn status(&self, inst: &str) -> ConnStatus {
        self.handle(inst)
            .map_or(ConnStatus::LoggedOut, |h| h.status.lock_any().clone())
    }

    /// How long `inst` has not been connected; `None` while it is (or when it is unknown). A
    /// short blip, such as resuming, can be told apart from a real outage with it.
    pub fn down_for(&self, inst: &str) -> Option<std::time::Duration> {
        let handle = self.handle(inst)?;
        let since = *handle.down_since.lock_any();
        since.map(|at| at.elapsed())
    }

    /// "IPv6" or "IPv4": the family `inst`'s server was last reached over (#88). `None` while
    /// it is not connected, or before a connect to it worked.
    pub fn connected_over(&self, inst: &str) -> Option<&'static str> {
        if self.status(inst) != ConnStatus::Connected {
            return None;
        }
        let host = {
            let config = self.inner.config.read_any();
            config.instance(inst)?.url.host.clone()
        };
        match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
            Ok(ip) => Some(crate::net::family(ip)),
            Err(_) => crate::net::winner(&host).map(|v6| if v6 { "IPv6" } else { "IPv4" }),
        }
    }

    fn handle(&self, inst: &str) -> Option<Arc<InstanceHandle>> {
        self.inner.instances.lock_any().get(inst).cloned()
    }

    fn handle_or_err(&self, inst: &str) -> Result<Arc<InstanceHandle>> {
        self.handle(inst)
            .ok_or_else(|| CoreError::UnknownInstance(inst.to_owned()))
    }

    /// The signed-in REST client of an instance, for every endpoint without its own method.
    /// Makes a channel with its rights. A server from before 1.6 makes it without them; there it
    /// gets them right after, and goes again if that fails: a private channel must not end up
    /// open to everyone.
    pub async fn create_channel(
        &self,
        inst: &str,
        space: Id,
        request: &hermes_proto::api::CreateChannelRequest,
    ) -> Result<hermes_proto::models::Channel> {
        let rest = self.rest(inst)?;
        let channel = rest.create_channel(space, request).await?;
        for o in &request.overrides {
            if channel.overrides.contains(o) {
                continue;
            }
            let (allow, deny) = (o.allow, o.deny);
            let rule = hermes_proto::api::OverrideRequest { allow, deny };
            if let Err(err) = rest.set_override(channel.id, o.role_id, &rule).await {
                let _ = rest.delete_channel(channel.id).await;
                return Err(err.into());
            }
        }
        Ok(channel)
    }

    pub fn rest(&self, inst: &str) -> Result<Rest> {
        Ok(self.handle_or_err(inst)?.rest.clone())
    }

    pub(crate) fn trust(&self, host: &HostPort) -> Trust {
        match self.inner.known_hosts.lock_any().get(host) {
            Some(fp) => Trust::Pinned(fp),
            None => Trust::Ca,
        }
    }

    /// Connects every saved instance that has `autoconnect` and a stored token. Instances
    /// without a token report `LoggedOut`.
    pub fn start(&self) {
        for entry in self.config().instances {
            if !entry.autoconnect {
                continue;
            }
            self.start_saved(&entry);
        }
    }

    fn start_saved(&self, entry: &InstanceEntry) {
        let token = self.inner.tokens.read(&entry.id, &entry.username);
        if let Err(err) = &token {
            self.emit(CoreEvent::Error(format!(
                "{}: your sign-in could not be read ({err}). Restart Hermes to try again.",
                entry.id
            )));
        }
        match token.ok().flatten() {
            Some(token) => {
                if self.handle(&entry.id).is_some()
                    || self.config().instance(&entry.id) != Some(entry)
                {
                    return;
                }
                if let Err(err) = self.connect(entry, &token) {
                    self.emit(CoreEvent::Error(format!("{}: {err}", entry.id)));
                }
            }
            None => self.emit(CoreEvent::InstanceStatus {
                inst: entry.id.clone(),
                status: ConnStatus::LoggedOut,
            }),
        }
    }

    /// Begin credential lookups on blocking workers. A launch link can await just its host.
    pub fn start_desktop_accounts(
        &self,
        preferred: Option<InstanceId>,
    ) -> tokio::sync::oneshot::Receiver<()> {
        use futures_util::StreamExt;
        let mut entries = self.config().instances;
        entries.retain(|entry| entry.autoconnect);
        entries.sort_by_key(|entry| Some(&entry.id) != preferred.as_ref());
        let (ready, receiver) = tokio::sync::oneshot::channel();
        let mut ready = Some(ready);
        let jobs: Vec<_> = entries
            .into_iter()
            .map(|entry| {
                let signal = if Some(&entry.id) == preferred.as_ref() {
                    ready.take()
                } else {
                    None
                };
                (entry, signal)
            })
            .collect();
        drop(ready);
        let core = self.clone();
        let started = std::time::Instant::now();
        tokio::spawn(async move {
            futures_util::stream::iter(jobs)
                .for_each_concurrent(2, |(entry, signal)| {
                    let core = core.clone();
                    async move {
                        let inst = entry.id.clone();
                        let setup =
                            tokio::task::spawn_blocking(move || core.start_saved(&entry)).await;
                        match setup {
                            // How long from the start of the lookups until this one connects.
                            Ok(()) => tracing::info!(
                                elapsed_ms = started.elapsed().as_millis(),
                                %inst,
                                "saved account set up"
                            ),
                            Err(err) => tracing::error!("saved account setup failed: {err}"),
                        }
                        drop(signal);
                    }
                })
                .await;
        });
        receiver
    }

    /// `GET /instance` plus the certificate, before adding an instance.
    pub async fn probe_instance(&self, host: &HostPort) -> Result<Probe> {
        let recorder = Recorder::new();
        let config = recorder
            .client_config()
            .map_err(|e| CoreError::Io(e.to_string()))?;
        let rest = Rest::with_tls((*config).clone(), host)?;
        let info = rest.instance().await?;
        let seen = recorder
            .seen()
            .ok_or_else(|| CoreError::Io("no certificate seen".into()))?;
        let cert = self.cert_status(host, &seen);
        // A newer server is fine: what it adds is announced in `features` and skipped here.
        if info.protocol_version < MIN_SERVER_PROTOCOL {
            return Err(CoreError::UnsupportedProtocol {
                server: info.protocol_version,
            });
        }
        Ok(Probe {
            host: host.clone(),
            info,
            fingerprint: seen.fingerprint,
            cert,
        })
    }

    /// How the certificate `seen` at `host` compares with what this client trusts for it.
    pub(crate) fn cert_status(
        &self,
        host: &HostPort,
        seen: &crate::tls::SeenCertificate,
    ) -> CertStatus {
        let pinned = self.inner.known_hosts.lock_any().get(host);
        match pinned {
            Some(p) if p == seen.fingerprint => CertStatus::Pinned,
            Some(pinned) => CertStatus::Changed { pinned },
            None if seen.ca_valid => CertStatus::Trusted,
            None => CertStatus::Unknown,
        }
    }

    /// Pins a fingerprint for a host (trust on first use, an invite's `#fp=`, or "I re-generated
    /// the certificate").
    pub fn trust_fingerprint(&self, host: &HostPort, fingerprint: Fingerprint) -> Result<()> {
        self.inner.known_hosts.lock_any().trust(host, fingerprint)?;
        Ok(())
    }

    /// An invite link's `#fp=` (PLAN.md section 13): pinned only for a host this client has
    /// never trusted. A host that is already pinned keeps its pin, and an instance that is
    /// already added (trusted through its CA certificate when it has no pin) is never switched
    /// to a pin by a link: a pin replaces CA validation, so a crafted link could otherwise
    /// hand someone else's certificate the trust of a real server. Returns whether it pinned.
    pub fn trust_invite_fingerprint(
        &self,
        host: &HostPort,
        fingerprint: Fingerprint,
    ) -> Result<bool> {
        let added = self
            .config()
            .instances
            .iter()
            .any(|i| i.url.authority() == host.authority());
        let mut known = self.inner.known_hosts.lock_any();
        if added || known.get(host).is_some() {
            return Ok(false);
        }
        known.trust(host, fingerprint)?;
        Ok(true)
    }

    /// What the host is; fails unless its certificate is trusted (CA-valid or pinned).
    pub(crate) async fn check_trusted(&self, host: &HostPort) -> Result<InstanceResponse> {
        let probe = self.probe_instance(host).await?;
        match probe.cert {
            CertStatus::Trusted | CertStatus::Pinned => Ok(probe.info),
            CertStatus::Unknown => Err(CoreError::UntrustedCertificate(probe.fingerprint)),
            CertStatus::Changed { pinned } => Err(CoreError::CertificateChanged {
                pinned,
                now: probe.fingerprint,
            }),
        }
    }

    fn device_name(&self) -> String {
        format!("{} on {}", self.inner.client_name, std::env::consts::OS)
    }

    /// What this device says about itself in my list of signed-in devices (#81).
    pub fn device_details(&self) -> hermes_proto::api::DeviceDetails {
        let with_hostname = self.config().privacy.send_device_name;
        crate::device::details(&self.inner.client_name, with_hostname)
    }

    pub async fn login(
        &self,
        host: &HostPort,
        username: &str,
        password: &str,
    ) -> Result<InstanceId> {
        self.login_with_code(host, username, password, None).await
    }

    /// [`Core::login`] with the code of an account that has two-factor login.
    pub async fn login_with_code(
        &self,
        host: &HostPort,
        username: &str,
        password: &str,
        totp: Option<&str>,
    ) -> Result<InstanceId> {
        self.sign_in(host, username, password, totp, false).await
    }

    /// [`Core::login_with_code`]; with `restore`, an account waiting to be deleted
    /// (`ACCOUNT_PENDING_DELETION`) is restored instead of refused.
    pub async fn sign_in(
        &self,
        host: &HostPort,
        username: &str,
        password: &str,
        totp: Option<&str>,
        restore: bool,
    ) -> Result<InstanceId> {
        let info = self.check_trusted(host).await?;
        let rest = Rest::new(host, self.trust(host))?;
        // The name without its tag, as saved with the account.
        let name = username.trim().trim_start_matches('@');
        let name = name.split('#').next().unwrap_or_default();
        let kdf = if has_feature(&info.features, features::EASY_SIGN_IN) {
            rest.prelogin(username).await?.kdf
        } else {
            None
        };
        let secrets = match &kdf {
            Some(kdf) => Some(derive(password, kdf).await?),
            None => {
                let stays = self
                    .config()
                    .account_on(host, name)
                    .is_some_and(|e| e.password_stays_here);
                if stays {
                    return Err(CoreError::Refused(PASSWORD_ASKED.to_owned()));
                }
                None
            }
        };
        let res = rest
            .login(&LoginRequest {
                username: username.into(),
                password: secrets
                    .as_ref()
                    .map_or_else(|| password.to_owned(), |s| s.sign_in.to_string()),
                device_name: self.device_name(),
                device: self.device_details(),
                totp: totp.map(str::to_owned),
                restore,
                derived: secrets.is_some(),
            })
            .await?;
        self.end_replaced(host, &res.user.user.username).await;
        let unlock = secrets.map(|s| s.unlock);
        self.signed_in(host, &res.user.user.username, &res.token, unlock)
    }

    /// Before signing in again as an account this device already has: ends that account's old
    /// session on the server, so it is not left behind. Signing in as someone else on the same
    /// server adds an account beside it instead (#100), so nothing is ended then.
    async fn end_replaced(&self, host: &HostPort, username: &str) {
        let Some(id) = self
            .config()
            .account_on(host, username)
            .map(|e| e.id.clone())
        else {
            return;
        };
        let Some(old) = self.handle(&id) else {
            return;
        };
        if let Err(err) = old.rest.logout().await {
            tracing::info!("{id}: could not end the session being replaced: {err}");
        }
    }

    /// Creates an account whose password opens its messages on any device ("Easy sign-in").
    pub async fn register(
        &self,
        host: &HostPort,
        username: &str,
        password: &str,
        invite: Option<&str>,
    ) -> Result<InstanceId> {
        self.register_with(host, username, password, invite, true, None)
            .await
    }

    /// [`Core::register`]; without `easy`, the password only signs in, and a new device needs a
    /// recovery key or another device to read older messages. `email` is an address with the code
    /// mailed to it ([`Core::mail_register_code`]).
    pub async fn register_with(
        &self,
        host: &HostPort,
        username: &str,
        password: &str,
        invite: Option<&str>,
        easy: bool,
        email: Option<(&str, &str)>,
    ) -> Result<InstanceId> {
        let info = self.check_trusted(host).await?;
        let rest = Rest::new(host, self.trust(host))?;
        let mut request = RegisterRequest {
            username: username.into(),
            password: password.into(),
            invite_code: invite.map(str::to_owned),
            device_name: self.device_name(),
            device: self.device_details(),
            kdf: None,
            password_lock: None,
            email: email.map(|(address, _)| address.trim().to_owned()),
            email_code: email.map(|(_, code)| code.trim().to_owned()),
        };
        let mut unlock = None;
        if has_feature(&info.features, features::EASY_SIGN_IN) {
            if password::strength(password, username) == password::Strength::Weak {
                return Err(CoreError::Refused(password::TOO_WEAK.to_owned()));
            }
            let kdf = password::new_kdf();
            let secrets = derive(password, &kdf).await?;
            request.password = secrets.sign_in.to_string();
            request.kdf = Some(kdf);
            if easy {
                // The backup starts empty with this key; the first connection fills it.
                let public = LockKey::of_password(&secrets.unlock).public();
                let lock = LockKey::seal(&public, &AccountKey::generate())
                    .map_err(|err| CoreError::Encryption(err.to_string()))?;
                request.password_lock = Some(lock);
            }
            unlock = Some(secrets.unlock);
        }
        let res = rest.register(&request).await?;
        self.end_replaced(host, &res.user.user.username).await;
        self.signed_in(host, &res.user.user.username, &res.token, unlock)
    }

    /// `GET /invites/{code}` without signing in: what an invite leads to (space name, icon,
    /// member count), shown before the account step.
    pub async fn invite_preview(&self, host: &HostPort, code: &str) -> Result<Invite> {
        self.check_trusted(host).await?;
        let rest = Rest::new(host, self.trust(host))?;
        Ok(rest.invite_preview(code).await?)
    }

    /// Saves the sign-in and connects. Signing in again as a saved account keeps its place and
    /// what was set for it (colour, mute, status); a new account goes last with the next colour.
    /// `unlock` comes with a password that was not sent itself.
    fn signed_in(
        &self,
        host: &HostPort,
        username: &str,
        token: &str,
        unlock: Option<UnlockSecret>,
    ) -> Result<InstanceId> {
        let config = self.config();
        let id = config.account_id_for(host, username);
        self.inner
            .tokens
            .set(&id, username, token)
            .map_err(|e| CoreError::Io(format!("could not store the token: {e}")))?;
        let mut entry = match config.instance(&id) {
            Some(old) => InstanceEntry {
                url: host.clone(),
                username: username.to_owned(),
                autoconnect: true,
                paused: false,
                ..old.clone()
            },
            None => InstanceEntry {
                colour: Some(config.next_account_colour()),
                ..InstanceEntry::new(id.clone(), host.clone(), username.to_owned())
            },
        };
        if let Some(unlock) = unlock {
            entry.password_stays_here = true;
            self.note_unlock(&id, unlock);
        }
        self.update_config(
            |config| match config.instances.iter_mut().find(|i| i.id == id) {
                Some(slot) => *slot = entry.clone(),
                None => config.instances.push(entry.clone()),
            },
        )?;
        self.connect(&entry, token)?;
        Ok(id)
    }

    /// Starts (or restarts) the gateway of an instance.
    fn connect(&self, entry: &InstanceEntry, token: &str) -> Result<()> {
        let trust = self.trust(&entry.url);
        let rest = Rest::new(&entry.url, trust)?.with_token(token);
        let (tx, rx) = mpsc::unbounded_channel();
        let gateway = Gateway::spawn(
            entry.url.clone(),
            trust,
            token.to_owned(),
            gateway::client_info(&self.inner.client_name),
            tx,
            entry.paused,
        );
        let presence = account_presence(*self.inner.presence.lock_any(), &entry.presence);
        if presence != PresenceStatus::Online {
            gateway.send(Command::Presence(presence));
        }
        let (connected, _) = tokio::sync::watch::channel(false);
        let handle = Arc::new(InstanceHandle {
            username: entry.username.clone(),
            history: Mutex::default(),
            rest,
            gateway,
            status: Mutex::new(ConnStatus::Connecting),
            down_since: Mutex::new(Some(std::time::Instant::now())),
            connected,
            outbox: Outbox::default(),
            read_marks: Mutex::new(HashMap::new()),
            read_debounce: AtomicBool::new(false),
            typing_sent: Mutex::new(HashMap::new()),
        });
        self.inner
            .instances
            .lock_any()
            .insert(entry.id.clone(), handle.clone());
        self.store_mut()
            .instances
            .entry(entry.id.clone())
            .or_default();
        tokio::spawn(self.clone().pump(entry.id.clone(), handle.clone(), rx));
        tokio::spawn(self.clone().outbox(entry.id.clone(), handle));
        Ok(())
    }

    /// Signs out (revoking the session on the server), forgets the token and disconnects. The
    /// instance stays in the config so signing in again is quick.
    pub async fn logout(&self, inst: &str) -> Result<()> {
        let handle = self.handle_or_err(inst)?;
        if let Err(err) = handle.rest.logout().await {
            self.emit(CoreEvent::Error(format!(
                "Signed out here, but the server could not be told ({err}). End this session \
                 from another device if it matters."
            )));
        }
        self.disconnect(inst, &handle);
        Ok(())
    }

    fn disconnect(&self, inst: &str, handle: &InstanceHandle) {
        self.leave_voice_on(inst);
        let _ = self.inner.tokens.delete(inst, &handle.username);
        self.inner.instances.lock_any().remove(inst);
        self.wipe_pictures(inst, &handle.username);
        self.store_mut().instances.remove(inst);
        self.emit(CoreEvent::InstanceStatus {
            inst: inst.to_owned(),
            status: ConnStatus::LoggedOut,
        });
        self.changed(inst, [Changed::All]);
    }

    /// Logs out and removes the instance from the config.
    pub async fn remove_instance(&self, inst: &str) -> Result<()> {
        if self.handle(inst).is_some() {
            self.logout(inst).await?;
        }
        self.wipe_local_keys(inst);
        self.update_config(|config| config.instances.retain(|i| i.id != inst))
    }

    /// Asks who I have blocked: the server does not put that in `ready`.
    fn spawn_blocks(&self, inst: &str) {
        let core = self.clone();
        let inst = inst.to_owned();
        tokio::spawn(async move {
            if let Ok(rest) = core.rest(&inst)
                && let Ok(list) = rest.blocks().await
            {
                core.with_store(&inst, |s| s.blocked = list.into_iter().collect());
                core.changed(&inst, [Changed::Users]);
            }
            core.load_local_names(&inst);
            core.resend_outbox(&inst);
        });
    }

    /// I blocked or unblocked someone: their messages show accordingly at once.
    pub fn set_blocked(&self, inst: &str, user: Id, blocked: bool) {
        self.with_store(inst, |s| {
            if blocked {
                s.blocked.insert(user);
            } else {
                s.blocked.remove(&user);
            }
        });
        self.changed(inst, [Changed::Users]);
    }

    /// Shows `space` as `view` sees it, or as I do again with `None` (#96). Refused (`false`)
    /// without Manage Roles there.
    pub fn set_view_as(&self, inst: &str, space: Id, view: Option<crate::store::ViewAs>) -> bool {
        let done = self
            .with_store(inst, |s| s.set_view_as(space, view))
            .unwrap_or(false);
        if done {
            self.changed(inst, [Changed::Space(space), Changed::Members(space)]);
        }
        done
    }

    /// Goes offline (keeping the session to resume) or back online.
    pub fn set_online(&self, inst: &str, online: bool) -> Result<()> {
        let handle = self.handle_or_err(inst)?;
        handle.gateway.send(if online {
            Command::Online
        } else {
            Command::Offline
        });
        Ok(())
    }

    /// Changes my presence on every instance.
    pub fn set_presence(&self, status: PresenceStatus) {
        self.set_presence_for_now(status);
        // Whoever goes invisible stays invisible after a restart.
        if let Err(err) = self.set_setting("general.presence", presence_name(status)) {
            tracing::warn!("presence not saved: {err}");
        }
    }

    /// Changes my presence without making it the status chosen: going idle by itself.
    pub fn set_presence_for_now(&self, status: PresenceStatus) {
        *self.inner.presence.lock_any() = status;
        self.send_presences();
    }

    /// Sends each account the status it shows: the shared one, or its own (#100).
    fn send_presences(&self) {
        let shared = *self.inner.presence.lock_any();
        let own: HashMap<InstanceId, String> = self
            .inner
            .config
            .read_any()
            .instances
            .iter()
            .map(|i| (i.id.clone(), i.presence.clone()))
            .collect();
        for (inst, handle) in self.inner.instances.lock_any().iter() {
            let status = account_presence(shared, own.get(inst).map_or("", String::as_str));
            handle.gateway.send(Command::Presence(status));
        }
    }

    /// The shared status, which every account without one of its own shows.
    pub fn presence(&self) -> PresenceStatus {
        *self.inner.presence.lock_any()
    }

    /// The status `inst` shows: its own, or the shared one (#100).
    pub fn account_presence(&self, inst: &str) -> PresenceStatus {
        let shared = self.presence();
        let config = self.inner.config.read_any();
        account_presence(
            shared,
            config.instance(inst).map_or("", |e| e.presence.as_str()),
        )
    }

    /// The status `inst` was given for itself, if any.
    pub fn own_presence(&self, inst: &str) -> Option<PresenceStatus> {
        let config = self.inner.config.read_any();
        let own = &config.instance(inst)?.presence;
        (!own.is_empty()).then(|| parse_presence(own))
    }

    /// Gives `inst` a status of its own, or (`None`) lets it show the shared one again.
    pub fn set_own_presence(&self, inst: &str, status: Option<PresenceStatus>) -> Result<()> {
        let name = status.map_or("", presence_name);
        self.update_config(|c| {
            if let Some(entry) = c.instances.iter_mut().find(|i| i.id == inst) {
                entry.presence = name.to_owned();
            }
        })?;
        self.send_presences();
        self.changed(inst, [Changed::Users]);
        Ok(())
    }

    /// Pauses an account: it stays saved and signed in but disconnects, also after a restart,
    /// until it is resumed (#100).
    pub fn set_paused(&self, inst: &str, paused: bool) -> Result<()> {
        self.update_config(|c| {
            if let Some(entry) = c.instances.iter_mut().find(|i| i.id == inst) {
                entry.paused = paused;
            }
        })?;
        match self.handle(inst) {
            Some(_) => self.set_online(inst, !paused)?,
            None if !paused => {
                if let Some(entry) = self.config().instance(inst).cloned() {
                    self.start_saved(&entry);
                }
            }
            None => {}
        }
        Ok(())
    }

    pub fn is_paused(&self, inst: &str) -> bool {
        self.inner
            .config
            .read_any()
            .instance(inst)
            .is_some_and(|e| e.paused)
    }

    /// Mutes an account: no notifications or sounds from it; unread marks still show.
    pub fn set_account_muted(&self, inst: &str, muted: bool) -> Result<()> {
        self.update_config(|c| {
            if let Some(entry) = c.instances.iter_mut().find(|i| i.id == inst) {
                entry.muted = muted;
            }
        })
    }

    pub fn is_account_muted(&self, inst: &str) -> bool {
        self.inner
            .config
            .read_any()
            .instance(inst)
            .is_some_and(|e| e.muted)
    }

    /// Sets an account's colour (an index into the palette).
    pub fn set_account_colour(&self, inst: &str, colour: u8) -> Result<()> {
        self.update_config(|c| {
            if let Some(entry) = c.instances.iter_mut().find(|i| i.id == inst) {
                entry.colour = Some(colour % config::ACCOUNT_COLOURS);
            }
        })
    }

    /// Whether the two accounts are on the same server (#100).
    pub fn same_server(&self, a: &str, b: &str) -> bool {
        let config = self.inner.config.read_any();
        match (config.instance(a), config.instance(b)) {
            (Some(a), Some(b)) => a.url == b.url,
            _ => false,
        }
    }

    /// Where a server is, and the certificate it is held to if it made its own.
    pub(crate) fn address_and_pin(&self, inst: &str) -> Result<(HostPort, Option<Fingerprint>)> {
        let host = (self.inner.config.read_any().instance(inst))
            .map(|e| e.url.clone())
            .ok_or_else(|| CoreError::UnknownInstance(inst.to_owned()))?;
        let pin = self.inner.known_hosts.lock_any().get(&host);
        Ok((host, pin))
    }

    /// The server `inst` is on, as shown to people: `host`, plus `:port` when not 7700.
    pub fn server_address(&self, inst: &str) -> String {
        self.inner
            .config
            .read_any()
            .instance(inst)
            .map_or_else(|| inst.to_owned(), |e| e.url.display())
    }

    /// How an account is named to people: my display name there (else the username) and its
    /// server, as `Name · host`.
    pub fn account_label(&self, inst: &str) -> String {
        let name = self.account_name(inst);
        format!("{name} · {}", self.server_address(inst))
    }

    /// My display name on `inst`, else my username there.
    pub fn account_name(&self, inst: &str) -> String {
        let from_store = {
            let store = self.store();
            store.instance(inst).and_then(|s| s.me.as_ref()).map(|me| {
                me.user
                    .display_name
                    .clone()
                    .unwrap_or_else(|| me.user.username.clone())
            })
        };
        from_store.unwrap_or_else(|| {
            self.inner
                .config
                .read_any()
                .instance(inst)
                .map_or_else(|| inst.to_owned(), |e| e.username.clone())
        })
    }

    /// The web invite link for `code`, with `#fp=` when the instance's certificate is pinned.
    pub fn invite_link(&self, inst: &str, code: &str) -> Option<String> {
        let config = self.config();
        let host = &config.instance(inst)?.url;
        let fragment = self
            .inner
            .known_hosts
            .lock_any()
            .get(host)
            .map_or_else(String::new, |fp| format!("#fp={fp}"));
        Some(format!("{}/invite/{code}{fragment}", host.url()))
    }

    /// Joins a space through an invite code on a signed-in instance.
    pub async fn join_invite(&self, inst: &str, code: &str) -> Result<SpaceSnapshot> {
        let rest = self.rest(inst)?;
        let snapshot = rest.join_invite(code).await?;
        let space = snapshot.space.id;
        let big = snapshot.members.len() >= SNAPSHOT_MEMBER_CAP;
        let changed = self.with_store(inst, |s| {
            s.apply(
                ServerEvent::SpaceCreate(Box::new(snapshot.clone())),
                now_ms(),
            )
        });
        self.changed(inst, changed.unwrap_or_default());
        if big {
            self.spawn_members(inst, space);
        }
        Ok(snapshot)
    }

    // ---- gateway events -------------------------------------------------------------------

    async fn pump(
        self,
        inst: InstanceId,
        handle: Arc<InstanceHandle>,
        mut rx: mpsc::UnboundedReceiver<GatewayEvent>,
    ) {
        while let Some(event) = rx.recv().await {
            // A newer connection replaced this one (signed in again).
            if !self.handle(&inst).is_some_and(|h| Arc::ptr_eq(&h, &handle)) {
                return;
            }
            match event {
                GatewayEvent::Status(status) => {
                    *handle.status.lock_any() = status.clone();
                    {
                        let mut since = handle.down_since.lock_any();
                        if status == ConnStatus::Connected {
                            *since = None;
                        } else if since.is_none() {
                            *since = Some(std::time::Instant::now());
                        }
                    }
                    let _ = handle.connected.send(status == ConnStatus::Connected);
                    if status == ConnStatus::Connected {
                        handle.outbox.wake();
                    }
                    if status == ConnStatus::LoggedOut {
                        let _ = self.inner.tokens.delete(&inst, &handle.username);
                    }
                    self.emit(CoreEvent::InstanceStatus {
                        inst: inst.clone(),
                        status,
                    });
                }
                GatewayEvent::Ready(ready) => {
                    let spaces: Vec<Id> = ready
                        .spaces
                        .iter()
                        .filter(|s| s.members.len() >= SNAPSHOT_MEMBER_CAP)
                        .map(|s| s.space.id)
                        .collect();
                    self.with_store(&inst, |s| s.apply_ready(*ready));
                    self.restore_read_marks(&inst, &handle);
                    self.changed(&inst, [Changed::All]);
                    self.publish_device(&inst);
                    self.spawn_blocks(&inst);
                    self.load_bots(&inst);
                    for space in spaces {
                        self.spawn_members(&inst, space);
                    }
                    // Reload what is on screen; other windows load when opened.
                    let visible: Vec<Id> = self.visible_channels(&inst);
                    for channel in visible {
                        let core = self.clone();
                        let inst = inst.clone();
                        tokio::spawn(async move {
                            let _ = core
                                .load_history(&inst, channel, HistoryAnchor::Latest)
                                .await;
                        });
                    }
                }
                GatewayEvent::Resumed => {
                    // Marks that failed while the connection was down.
                    let handle = handle.clone();
                    tokio::spawn(async move { send_read_marks(&handle).await });
                }
                GatewayEvent::Dispatch(mut event) => {
                    match event.as_mut() {
                        // Opened here, in order, so nothing else ever sees the sealed form.
                        ServerEvent::MessageCreate(m) | ServerEvent::MessageUpdate(m) => {
                            self.open_message(&inst, m).await;
                        }
                        ServerEvent::DevicesUpdate { user_id, devices } => {
                            self.devices_changed(&inst, *user_id, std::mem::take(devices));
                        }
                        ServerEvent::MessageDelete { id, channel_id } => {
                            self.index_remove(&inst, *id);
                            self.forget_message_pictures(&inst, *channel_id, *id);
                        }
                        ServerEvent::MessageDeleteBulk { ids, channel_id } => {
                            for id in ids.iter() {
                                self.index_remove(&inst, *id);
                                self.forget_message_pictures(&inst, *channel_id, *id);
                            }
                        }
                        ServerEvent::ChannelKeyRequest(request) => {
                            let _ = request;
                            self.key_requested(&inst);
                        }
                        ServerEvent::ChannelKeysDelivered { channel_id } => {
                            self.keys_delivered(&inst, *channel_id);
                        }
                        ServerEvent::ChannelKeyDeclined { channel_id, .. } => {
                            self.keys_delivered(&inst, *channel_id);
                        }
                        ServerEvent::ChannelKeyEpoch { channel_id, .. } => {
                            self.key_epoch_changed(&inst, *channel_id);
                        }
                        ServerEvent::SpaceBotsUpdate { space_id } => {
                            self.spawn_bots(&inst, *space_id);
                        }
                        ServerEvent::BotReply(reply) => {
                            // Not here: opening it may ask the server for the bot's keys.
                            let (core, inst, reply) =
                                (self.clone(), inst.clone(), reply.as_ref().clone());
                            tokio::spawn(async move { core.bot_replied(&inst, reply).await });
                        }
                        ServerEvent::KeyLinkUpdate { link, gone } => {
                            self.key_link_update(&inst, link.clone(), *gone);
                        }
                        ServerEvent::ReactionAdd(reaction)
                        | ServerEvent::ReactionRemove(reaction) => {
                            if !self.open_reaction_event(&inst, reaction) {
                                continue;
                            }
                        }
                        _ => {}
                    }
                    self.dispatch(&inst, *event);
                }
            }
        }
    }

    fn dispatch(&self, inst: &str, event: ServerEvent) {
        let now = now_ms();
        match &event {
            ServerEvent::CallRing {
                channel_id,
                caller_id,
            } => self.emit(CoreEvent::IncomingCall {
                inst: inst.to_owned(),
                channel: *channel_id,
                caller: *caller_id,
            }),
            ServerEvent::CallRingStop { channel_id } => self.emit(CoreEvent::CallRingStopped {
                inst: inst.to_owned(),
                channel: *channel_id,
            }),
            ServerEvent::CallDeclined {
                channel_id,
                user_id,
            } => self.emit(CoreEvent::CallDeclined {
                inst: inst.to_owned(),
                channel: *channel_id,
                user: *user_id,
            }),
            ServerEvent::SpaceCreate(snapshot) if snapshot.members.len() >= SNAPSHOT_MEMBER_CAP => {
                self.spawn_members(inst, snapshot.space.id);
            }
            _ => {}
        }
        match &event {
            // A press is mostly answered by changing the message it was under.
            ServerEvent::MessageCreate(m) | ServerEvent::MessageUpdate(m)
                if m.author.bot.is_some() =>
            {
                let (channel, bot) = (m.channel_id, m.author.id);
                self.with_store(inst, |s| s.bot_wrote(channel, bot));
                self.changed(inst, [Changed::Asides(channel)]);
            }
            ServerEvent::DmCreate(c) => {
                if let Some(bot) = c.recipients.iter().find(|u| u.bot.is_some()) {
                    self.spawn_dm_bot(inst, bot.id);
                }
            }
            _ => {}
        }
        let followed = match &event {
            ServerEvent::MessageCreate(m)
                if self
                    .inner
                    .followed
                    .lock_any()
                    .contains(&(inst.to_owned(), m.channel_id)) =>
            {
                Some(m.clone())
            }
            _ => None,
        };
        // The store takes the event: keep what the notification checks need, only when they run.
        let notify = self.notifications_enabled();
        let message = match &event {
            ServerEvent::MessageCreate(m) if notify => Some(m.clone()),
            _ => None,
        };
        // A message request notifies once, when it first arrives.
        let request = match &event {
            ServerEvent::DmCreate(dm) if dm.request && notify => {
                let first = self
                    .store()
                    .instance(inst)
                    .is_some_and(|s| !s.dms.get(&dm.id).is_some_and(|d| d.request));
                first.then(|| dm.clone())
            }
            _ => None,
        };
        let Some(changed) = self.with_store(inst, |s| s.apply(event, now)) else {
            return;
        };
        self.changed(inst, changed);
        if let Some(message) = followed {
            self.emit(CoreEvent::NewMessage {
                inst: inst.to_owned(),
                message: Box::new(message),
            });
        }
        if let Some(message) = message {
            self.maybe_notify(inst, &message, now);
        }
        if let Some(dm) = request {
            let notification = {
                let store = self.store();
                store
                    .instance(inst)
                    .filter(|_| !self.is_account_muted(inst) && !self.quiet_hours(now))
                    .and_then(|s| notify::request(s, &dm, self.account_presence(inst)))
            };
            if let Some(notification) = notification {
                self.emit(CoreEvent::Notification {
                    inst: inst.to_owned(),
                    notification,
                });
            }
        }
    }

    /// From now on new messages in these chats, and only these, come as [`CoreEvent::NewMessage`].
    pub fn follow_chats(&self, chats: HashSet<(InstanceId, Id)>) {
        *self.inner.followed.lock_any() = chats;
    }

    /// Whether `now` (Unix ms) is in the quiet hours of the settings.
    pub fn quiet_hours(&self, now: i64) -> bool {
        let offset = crate::time::local_offset_secs();
        let minute = ((now / 1000 + offset).rem_euclid(86_400) / 60) as u32;
        self.with_config(|c| {
            notify::quiet(
                &c.notifications.quiet_from,
                &c.notifications.quiet_to,
                minute,
            )
        })
    }

    /// Only called while notifications are on.
    fn maybe_notify(&self, inst: &str, message: &Message, now: i64) {
        let focused = {
            let focus = self.inner.focus.lock_any();
            focus.app_focused
                && focus
                    .visible
                    .iter()
                    .any(|(i, c)| i == inst && *c == message.channel_id)
        };
        if self.is_account_muted(inst) {
            return;
        }
        let presence = self.account_presence(inst);
        let store = self.store();
        let Some(s) = store.instance(inst) else {
            return;
        };
        if self.quiet_hours(now) {
            return;
        }
        let keyword =
            self.with_config(|c| notify::has_keyword(&c.notifications.keywords, &message.content));
        if let Some(notification) = notify::check_with(s, message, focused, presence, now, keyword)
        {
            drop(store);
            if !self.first_notice(inst, message.id) {
                return;
            }
            self.emit(CoreEvent::Notification {
                inst: inst.to_owned(),
                notification,
            });
        }
    }

    /// Whether `message` on `inst`'s server has not been notified about yet; remembers it. Two
    /// accounts on one server both get a message they can both see (#100).
    fn first_notice(&self, inst: &str, message: Id) -> bool {
        let server = self.server_address(inst);
        let mut notified = self.inner.notified.lock_any();
        if notified.iter().any(|(s, m)| *m == message && *s == server) {
            return false;
        }
        if notified.len() >= NOTIFIED_KEPT {
            notified.pop_front();
        }
        notified.push_back((server, message));
        true
    }

    fn spawn_members(&self, inst: &str, space: Id) {
        let Some(handle) = self.handle(inst) else {
            return;
        };
        let core = self.clone();
        let inst = inst.to_owned();
        tokio::spawn(async move {
            match handle.rest.all_members(space).await {
                Ok(members) => {
                    if core.with_store(&inst, |s| s.set_members(space, members)) == Some(true) {
                        core.changed(&inst, [Changed::Members(space)]);
                    }
                }
                Err(err) => tracing::warn!("loading members of {space}: {err}"),
            }
        });
    }

    // ---- focus ----------------------------------------------------------------------------

    /// The channels shown in visible panes, for notifications and window trimming.
    pub fn set_visible_channels(&self, channels: impl IntoIterator<Item = (InstanceId, Id)>) {
        let now = now_ms();
        let visible: HashSet<_> = channels.into_iter().collect();
        {
            let mut store = self.store_mut();
            for (inst, channel) in &visible {
                if let Some(s) = store.instances.get_mut(inst) {
                    s.window_mut(*channel).last_viewed = now;
                }
            }
        }
        self.inner.focus.lock_any().visible = visible;
    }

    pub fn set_app_focused(&self, focused: bool) {
        self.inner.focus.lock_any().app_focused = focused;
    }

    fn visible_channels(&self, inst: &str) -> Vec<Id> {
        self.inner
            .focus
            .lock_any()
            .visible
            .iter()
            .filter(|(i, _)| i == inst)
            .map(|(_, c)| *c)
            .collect()
    }

    /// Opens a channel: loads the latest page if nothing is loaded yet. A voice channel has no
    /// messages to load.
    pub async fn open_channel(&self, inst: &str, channel: Id) -> Result<()> {
        let loaded = self
            .with_store(inst, |s| {
                if s.channel(channel)
                    .is_some_and(|c| !crate::view::has_chat(c.kind))
                {
                    return true;
                }
                let w = s.window_mut(channel);
                w.last_viewed = now_ms();
                w.loaded
            })
            .ok_or_else(|| CoreError::UnknownInstance(inst.to_owned()))?;
        if !loaded {
            self.load_history(inst, channel, HistoryAnchor::Latest)
                .await?;
        }
        Ok(())
    }

    // ---- messages -------------------------------------------------------------------------

    pub async fn load_history(&self, inst: &str, channel: Id, anchor: HistoryAnchor) -> Result<()> {
        let handle = self.handle_or_err(inst)?;
        let key = (channel, anchor);
        let mut result = {
            let mut active = handle.history.lock_any();
            if let Some(sender) = active.get(&key) {
                sender.subscribe()
            } else {
                let (sender, receiver) = tokio::sync::watch::channel(None);
                active.insert(key, sender);
                let core = self.clone();
                let handle = handle.clone();
                let inst = inst.to_owned();
                tokio::spawn(async move {
                    use futures_util::FutureExt as _;
                    // A panic still ends the request, or every later load of it would wait forever.
                    let fetched = std::panic::AssertUnwindSafe(
                        core.fetch_history(&inst, &handle, channel, anchor),
                    )
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err(CoreError::Io("loading history failed".into())));
                    if let Some(sender) = handle.history.lock_any().remove(&key) {
                        sender.send_replace(Some(fetched));
                    }
                });
                receiver
            }
        };
        result
            .wait_for(Option::is_some)
            .await
            .map_err(|e| CoreError::Io(e.to_string()))?
            .clone()
            .unwrap()
    }

    async fn fetch_history(
        &self,
        inst: &str,
        handle: &Arc<InstanceHandle>,
        channel: Id,
        anchor: HistoryAnchor,
    ) -> Result<()> {
        let rest = &handle.rest;
        let mut query = HistoryQuery {
            limit: Some(PAGE),
            ..HistoryQuery::default()
        };
        match anchor {
            HistoryAnchor::Latest => {}
            HistoryAnchor::Before(id) => query.before = Some(id),
            HistoryAnchor::After(id) => query.after = Some(id),
            HistoryAnchor::Around(id) => query.around = Some(id),
        }
        let mut page = rest.messages(channel, &query).await?;
        self.open_messages(inst, &mut page).await;
        if !self
            .handle(inst)
            .is_some_and(|current| Arc::ptr_eq(&current, handle))
        {
            return Err(CoreError::NotSignedIn);
        }
        self.with_store(inst, |s| s.merge_history(channel, anchor, page, PAGE));
        self.changed(inst, [Changed::Messages(channel)]);
        Ok(())
    }

    /// Moves channels in the store right away (the result of [`crate::view::move_channel`]),
    /// before the server answers. Returns the channels as they were, for
    /// [`Self::restore_channels`] when the server refuses the move.
    pub fn apply_channel_moves(
        &self,
        inst: &str,
        moves: &[hermes_proto::api::ChannelPosition],
    ) -> Vec<hermes_proto::models::Channel> {
        let Some((old, changed)) = self.with_store(inst, |s| s.apply_channel_moves(moves)) else {
            return Vec::new();
        };
        self.changed(inst, changed);
        old
    }

    /// Undoes [`Self::apply_channel_moves`].
    pub fn restore_channels(&self, inst: &str, old: Vec<hermes_proto::models::Channel>) {
        if let Some(changed) = self.with_store(inst, |s| s.restore_channels(old)) {
            self.changed(inst, changed);
        }
    }

    pub async fn edit_message(
        &self,
        inst: &str,
        channel: Id,
        message: Id,
        content: &str,
    ) -> Result<()> {
        self.refuse_feed(inst, channel)?;
        let request = if self.channel_is_encrypted(inst, channel) {
            let (attachments, reply_to) = {
                let store = self.store();
                let found = store
                    .instance(inst)
                    .and_then(|s| s.window(channel))
                    .and_then(|w| w.messages.iter().find(|m| m.id == message));
                (
                    found.map(|m| m.attachments.clone()).unwrap_or_default(),
                    found.and_then(|m| m.reply_to.as_ref().map(|r| r.id)),
                )
            };
            let envelope = self
                .seal(
                    inst,
                    channel,
                    content,
                    &attachments,
                    reply_to,
                    Some(message),
                    Vec::new(),
                )
                .await?;
            hermes_proto::api::EditMessageRequest {
                content: String::new(),
                e2ee: Some(envelope),
                mentions: (!self.channel_is_private(inst, channel))
                    .then(|| markup::extract_mentions(content)),
            }
        } else {
            hermes_proto::api::EditMessageRequest {
                content: content.to_owned(),
                e2ee: None,
                mentions: None,
            }
        };
        let mut updated = self
            .rest(inst)?
            .edit_message(channel, message, &request)
            .await?;
        self.open_message(inst, &mut updated).await;
        let changed = self.with_store(inst, |s| {
            s.apply(ServerEvent::MessageUpdate(updated), now_ms())
        });
        self.changed(inst, changed.unwrap_or_default());
        Ok(())
    }

    /// Takes one file off a message. The text is what a message is about, so it stays; with no
    /// text and no other file nothing would be left, and the whole message is deleted. The server
    /// cannot read an encrypted message, so that is decided here.
    pub async fn remove_attachment(
        &self,
        inst: &str,
        channel: Id,
        message: Id,
        attachment: Id,
    ) -> Result<()> {
        let encrypted = self.channel_is_encrypted(inst, channel);
        let (last_thing, reseal) = {
            let store = self.store();
            let s = store.instance(inst);
            let me = s.and_then(|s| s.me_id());
            let found = s
                .and_then(|s| s.window(channel))
                .and_then(|w| w.messages.iter().find(|m| m.id == message));
            (
                found.is_some_and(|m| {
                    m.content.trim().is_empty() && m.attachments.iter().all(|a| a.id == attachment)
                }),
                // My encrypted message is sealed again without the file: that marks it edited
                // (the server cannot), and its envelope no longer names the file.
                found
                    .filter(|m| Some(m.author.id) == me)
                    .filter(|_| encrypted)
                    .map(|m| m.content.clone()),
            )
        };
        if last_thing {
            return self.delete_message(inst, channel, message).await;
        }
        self.forget_message_pictures(inst, channel, message);
        let response = self
            .rest(inst)?
            .remove_attachment(channel, message, attachment)
            .await?;
        let event = match response.message {
            Some(mut updated) => {
                self.open_message(inst, &mut updated).await;
                ServerEvent::MessageUpdate(updated)
            }
            None => {
                self.index_remove(inst, message);
                ServerEvent::MessageDelete {
                    id: message,
                    channel_id: channel,
                }
            }
        };
        let kept = matches!(event, ServerEvent::MessageUpdate(_));
        let changed = self.with_store(inst, |s| s.apply(event, now_ms()));
        self.changed(inst, changed.unwrap_or_default());
        if let Some(content) = reseal.filter(|_| kept) {
            self.edit_message(inst, channel, message, &content).await?;
        }
        Ok(())
    }

    pub async fn delete_message(&self, inst: &str, channel: Id, message: Id) -> Result<()> {
        self.rest(inst)?.delete_message(channel, message).await?;
        self.index_remove(inst, message);
        self.forget_message_pictures(inst, channel, message);
        let changed = self.with_store(inst, |s| {
            s.apply(
                ServerEvent::MessageDelete {
                    id: message,
                    channel_id: channel,
                },
                now_ms(),
            )
        });
        self.changed(inst, changed.unwrap_or_default());
        Ok(())
    }

    pub async fn react(&self, inst: &str, channel: Id, message: Id, emoji: &str) -> Result<()> {
        let emoji = self.reaction_form(inst, channel, message, emoji);
        Ok(self.rest(inst)?.react(channel, message, &emoji).await?)
    }

    /// Opens the thread of a message, starting it if there is none yet.
    pub async fn open_thread(&self, inst: &str, channel: Id, message: Id) -> Result<()> {
        let thread = self.rest(inst)?.open_thread(channel, message).await?;
        self.take_thread(inst, channel, message, thread)?;
        self.load_thread_root(inst, channel, message).await
    }

    /// A thread known only by its ID (from a search or a saved message), and its message.
    pub async fn find_thread(&self, inst: &str, id: Id) -> Result<()> {
        let known = self.ruling_channel(inst, id);
        let channel = if known == id {
            let thread = self.rest(inst)?.thread(id).await?;
            let parent = thread.channel.parent_id.unwrap_or(id);
            self.take_thread(inst, parent, id, thread)?;
            parent
        } else {
            known
        };
        self.load_thread_root(inst, channel, id).await
    }

    fn take_thread(&self, inst: &str, channel: Id, id: Id, thread: Thread) -> Result<()> {
        // What is written in it is sealed for this channel: the server can't name another.
        if thread.channel.id != id || thread.channel.parent_id != Some(channel) {
            return Err(CoreError::Refused("The server sent another thread".into()));
        }
        let changed = self.with_store(inst, |s| {
            s.apply(ServerEvent::ThreadUpdate(thread), now_ms())
        });
        self.changed(inst, changed.unwrap_or_default());
        if self.ruling_channel(inst, id) == channel {
            Ok(())
        } else {
            Err(CoreError::Refused("This thread can't be opened".into()))
        }
    }

    async fn load_thread_root(&self, inst: &str, channel: Id, id: Id) -> Result<()> {
        let loaded = |s: &InstanceStore| s.thread_root(id).is_some();
        if self.store().instance(inst).is_some_and(loaded) {
            return Ok(());
        }
        let query = HistoryQuery {
            around: Some(id),
            limit: Some(1),
            ..HistoryQuery::default()
        };
        let found = self.rest(inst)?.messages(channel, &query).await?;
        if let Some(mut root) = found.into_iter().find(|m| m.id == id) {
            self.open_message(inst, &mut root).await;
            self.with_store(inst, |s| s.thread_roots.insert(id, root));
            self.changed(inst, [Changed::Messages(id)]);
        }
        Ok(())
    }

    /// A channel's threads, those written in last first.
    pub async fn threads(&self, inst: &str, channel: Id) -> Result<Vec<ThreadListing>> {
        let mut listed = self.rest(inst)?.threads(channel).await?;
        listed.retain(|l| l.thread.channel.parent_id == Some(channel));
        for listing in &mut listed {
            self.open_message(inst, &mut listing.root).await;
            let (thread, root) = (listing.thread.clone(), listing.root.clone());
            self.with_store(inst, |s| {
                if s.insert_thread(thread) {
                    s.thread_roots.insert(root.id, root);
                }
            });
        }
        Ok(listed)
    }

    /// Makes `choices` all my votes in the poll; none takes them back.
    pub async fn vote(&self, inst: &str, channel: Id, message: Id, choices: Vec<u8>) -> Result<()> {
        Ok(self.rest(inst)?.vote(channel, message, choices).await?)
    }

    pub async fn close_poll(&self, inst: &str, channel: Id, message: Id) -> Result<()> {
        Ok(self.rest(inst)?.close_poll(channel, message).await?)
    }

    pub async fn unreact(&self, inst: &str, channel: Id, message: Id, emoji: &str) -> Result<()> {
        let emoji = self.reaction_form(inst, channel, message, emoji);
        Ok(self.rest(inst)?.unreact(channel, message, &emoji).await?)
    }

    /// Who reacted to a message, by emoji. What this client can't read is left out.
    pub async fn reactors(
        &self,
        inst: &str,
        channel: Id,
        message: Id,
    ) -> Result<Vec<hermes_proto::models::ReactedWith>> {
        let mut found = self.rest(inst)?.reactors(channel, message).await?;
        let store = self.store();
        let key = store
            .instance(inst)
            .and_then(|s| s.window(channel)?.get(message)?.message_key.clone());
        found.retain_mut(|r| {
            if !r.emoji.starts_with(crate::e2ee::REACTION_PREFIX) {
                return true;
            }
            let opened = (key.as_deref()).and_then(|k| crate::e2ee::open_reaction(k, &r.emoji));
            opened.map(|emoji| r.emoji = emoji).is_some()
        });
        Ok(found)
    }

    /// An emoji as the server gets it on this message: sealed if the message is.
    fn reaction_form(&self, inst: &str, channel: Id, message: Id, emoji: &str) -> String {
        let store = self.store();
        let key = store
            .instance(inst)
            .and_then(|s| s.window(channel)?.get(message)?.message_key.clone());
        match key {
            Some(key) => crate::e2ee::seal_reaction(&key, emoji).unwrap_or_else(|err| {
                tracing::warn!("could not seal a reaction: {err}");
                emoji.to_owned()
            }),
            None => emoji.to_owned(),
        }
    }

    /// Opens a reaction from the gateway. `false` if this client cannot show it.
    fn open_reaction_event(
        &self,
        inst: &str,
        reaction: &mut hermes_proto::gateway::ReactionEvent,
    ) -> bool {
        if !reaction.emoji.starts_with(crate::e2ee::REACTION_PREFIX) {
            return true;
        }
        let store = self.store();
        let opened = store
            .instance(inst)
            .and_then(|s| s.window(reaction.channel_id)?.get(reaction.message_id))
            .and_then(|m| m.message_key.as_deref())
            .and_then(|key| crate::e2ee::open_reaction(key, &reaction.emoji));
        match opened {
            Some(emoji) => {
                reaction.emoji = emoji;
                true
            }
            None => false,
        }
    }

    /// Marks a channel read up to `message`: shown at once, sent to the server after 1 s
    /// (only the newest mark of a burst is sent). A mark that could not be sent is kept and sent
    /// again after the next reconnect. With syncing off it is kept on this device instead.
    pub fn mark_read(&self, inst: &str, channel: Id, message: Id) {
        let Some(handle) = self.handle(inst) else {
            return;
        };
        let already = self
            .with_store(inst, |s| {
                if s.channel(channel)
                    .is_some_and(|c| !crate::view::has_chat(c.kind))
                {
                    return true;
                }
                let read = s.read_states.get(&channel);
                if read.is_some_and(|r| r.last_read_id >= message && r.mention_count == 0) {
                    return true;
                }
                s.read_states.insert(
                    channel,
                    hermes_proto::models::ReadState {
                        channel_id: channel,
                        last_read_id: message,
                        mention_count: 0,
                    },
                );
                false
            })
            .unwrap_or(true);
        if already {
            return;
        }
        self.changed(inst, [Changed::ReadState(channel)]);
        if !self.with_config(|c| c.privacy.send_read_marks) {
            self.keep_read_mark(inst, channel, message);
            return;
        }
        {
            let mut marks = handle.read_marks.lock_any();
            let mark = marks.entry(channel).or_insert(message);
            *mark = (*mark).max(message);
        }
        if !handle.read_debounce.swap(true, Ordering::SeqCst) {
            tokio::spawn(async move {
                tokio::time::sleep(READ_DEBOUNCE).await;
                handle.read_debounce.store(false, Ordering::SeqCst);
                send_read_marks(&handle).await;
            });
        }
    }

    /// After `ready`: read marks the server does not have yet (not sent, or kept on this device
    /// with syncing off) still count, and waiting ones are sent again.
    fn restore_read_marks(&self, inst: &str, handle: &Arc<InstanceHandle>) {
        let mut marks: Vec<(Id, Id)> = handle
            .read_marks
            .lock_any()
            .iter()
            .map(|(c, m)| (*c, *m))
            .collect();
        let sync = self.config().privacy.send_read_marks;
        if !sync {
            marks.extend(self.inner.local_reads.lock_any().of(inst));
        }
        if marks.is_empty() {
            return;
        }
        self.with_store(inst, |s| s.merge_read_marks(&marks));
        if sync {
            let handle = handle.clone();
            tokio::spawn(async move { send_read_marks(&handle).await });
        }
    }

    /// Sends every waiting read mark now (the app is closing or losing the focus).
    pub async fn flush_read_marks(&self) {
        let handles: Vec<_> = self.inner.instances.lock_any().values().cloned().collect();
        futures_util::future::join_all(handles.iter().map(|h| send_read_marks(h))).await;
    }

    /// [`flush_read_marks`](Self::flush_read_marks), waiting at most `timeout`: for the UI
    /// thread right before the app quits. Needs a tokio runtime entered on this thread.
    pub fn flush_read_marks_blocking(&self, timeout: Duration) {
        let pending = self
            .inner
            .instances
            .lock_any()
            .values()
            .any(|h| !h.read_marks.lock_any().is_empty());
        if !pending {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let core = self.clone();
        tokio::spawn(async move {
            core.flush_read_marks().await;
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(timeout);
    }

    /// Keeps a read mark on this device (syncing is off); the file is written off this thread.
    fn keep_read_mark(&self, inst: &str, channel: Id, message: Id) {
        let changed = self
            .inner
            .local_reads
            .lock_any()
            .set(inst, channel, message);
        if !changed {
            return;
        }
        let core = self.clone();
        tokio::task::spawn_blocking(move || {
            // Saved under the lock, so the last write has the newest marks.
            if let Err(err) = core.inner.local_reads.lock_any().save() {
                tracing::warn!("read marks: {err}");
            }
        });
    }

    /// Puts a channel back to unread from `message` on.
    pub fn mark_unread(&self, inst: &str, channel: Id, message: Id) {
        let Some(handle) = self.handle(inst) else {
            return;
        };
        // A waiting read mark would undo this.
        handle.read_marks.lock_any().remove(&channel);
        let before = Id(message.0.saturating_sub(1));
        self.with_store(inst, |s| {
            let mention_count = s.read_states.get(&channel).map_or(0, |r| r.mention_count);
            s.read_states.insert(
                channel,
                hermes_proto::models::ReadState {
                    channel_id: channel,
                    last_read_id: before,
                    mention_count,
                },
            );
        });
        self.changed(inst, [Changed::ReadState(channel)]);
        if self.config().privacy.send_read_marks {
            tokio::spawn(async move {
                if let Err(err) = handle.rest.ack(channel, before).await {
                    tracing::info!("ack {channel}: {err}");
                }
            });
        } else {
            self.keep_read_mark(inst, channel, before);
        }
    }

    /// Whether this instance connects when Hermes starts.
    pub fn set_autoconnect(&self, inst: &str, autoconnect: bool) -> Result<()> {
        self.update_config(|config| {
            for entry in config.instances.iter_mut().filter(|e| e.id == inst) {
                entry.autoconnect = autoconnect;
            }
        })
    }

    /// Tells others I am typing (at most every 8 s per channel).
    pub fn typing(&self, inst: &str, channel: Id) {
        let Some(handle) = self.handle(inst) else {
            return;
        };
        {
            let mut sent = handle.typing_sent.lock_any();
            let now = Instant::now();
            if sent
                .get(&channel)
                .is_some_and(|t| now.duration_since(*t) < TYPING_THROTTLE)
            {
                return;
            }
            sent.insert(channel, now);
        }
        let invisible = self.account_presence(inst) == PresenceStatus::Invisible;
        if invisible || !self.config().privacy.send_typing {
            return;
        }
        tokio::spawn(async move {
            let _ = handle.rest.typing(channel).await;
        });
    }

    /// Uploads a file; attach the result to a [`Draft`].
    pub async fn upload(&self, inst: &str, path: &Path) -> Result<Attachment> {
        self.upload_with_info(inst, path, &crate::secure::FileInfo::default())
            .await
    }

    /// [`Core::upload`] with what was measured of it: a sound's waveform, a length, a video's
    /// size and poster. A poster the server will not take is left out (an older server).
    pub async fn upload_with_info(
        &self,
        inst: &str,
        path: &Path,
        info: &crate::secure::FileInfo,
    ) -> Result<Attachment> {
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| CoreError::Io(format!("{}: {e}", path.display())))?;
        let filename = path
            .file_name()
            .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
        let content_type = content_type(&filename);
        let rest = self.rest(inst)?;
        let measured = crate::rest::Measured {
            waveform: info.waveform.as_deref(),
            duration_ms: info.duration_ms,
            size: info.size.filter(|_| content_type.starts_with("video/")),
        };
        let mut attachment = rest
            .upload_measured(&filename, content_type, bytes, measured)
            .await?;
        if let Some(poster) = info.poster.clone() {
            match rest.set_poster(attachment.id, poster).await {
                Ok(()) => attachment.has_thumb = true,
                Err(err) => tracing::debug!("poster of {filename} not kept: {err}"),
            }
        }
        Ok(attachment)
    }

    /// Expires typing indicators every second and trims idle message windows every minute.
    fn spawn_ticker(&self) {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            let mut n = 0u64;
            loop {
                tick.tick().await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let core = Core { inner };
                let now = now_ms();
                n += 1;
                let mut changes = Vec::new();
                {
                    let visible: Vec<(InstanceId, Id)> = core
                        .inner
                        .focus
                        .lock_any()
                        .visible
                        .iter()
                        .cloned()
                        .collect();
                    let mut store = core.store_mut();
                    for (inst, s) in &mut store.instances {
                        for channel in s.expire_typing(now) {
                            changes.push((inst.clone(), Changed::Typing(channel)));
                        }
                        if n.is_multiple_of(60) {
                            let keep: Vec<Id> = visible
                                .iter()
                                .filter(|(i, _)| i == inst)
                                .map(|(_, c)| *c)
                                .collect();
                            for channel in s.trim_windows(now, &keep) {
                                changes.push((inst.clone(), Changed::Messages(channel)));
                            }
                        }
                    }
                }
                for (inst, what) in changes {
                    core.changed(&inst, [what]);
                }
            }
        });
    }
}

/// A content type from the file extension (the server detects images itself).
pub fn content_type(filename: &str) -> &'static str {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "apng" => "image/apng",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        "txt" | "log" | "md" => "text/plain",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "mp4" => "video/mp4",
        "m4v" => "video/x-m4v",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "ogv" => "video/ogg",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "3gp" => "video/3gpp",
        "wma" => "audio/x-ms-wma",
        "aiff" => "audio/aiff",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_are_v4() {
        let a = uuid_v4();
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(a, uuid_v4());
    }

    /// #100: an account shows its own status, else the shared one; going idle reaches one
    /// that chose Online for itself.
    #[test]
    fn accounts_show_their_own_status() {
        use PresenceStatus::*;
        assert_eq!(account_presence(Dnd, ""), Dnd);
        assert_eq!(account_presence(Online, "invisible"), Invisible);
        assert_eq!(account_presence(Idle, "online"), Idle);
        assert_eq!(account_presence(Idle, "dnd"), Dnd);
    }

    fn two_accounts() -> ClientConfig {
        let host = HostPort::parse("example.com").unwrap();
        ClientConfig {
            instances: vec![
                InstanceEntry::new("example.com".into(), host.clone(), "alice".into()),
                InstanceEntry::new("bob@example.com".into(), host, "bob".into()),
                InstanceEntry::new(
                    "other.org".into(),
                    HostPort::parse("other.org").unwrap(),
                    "alice".into(),
                ),
            ],
            ..ClientConfig::default()
        }
    }

    /// #100: a message two of my accounts on one server both get notifies once.
    #[tokio::test]
    async fn one_message_notifies_once_per_server() {
        let (core, _events) = Core::new(two_accounts(), CoreOptions::in_memory("t"));
        assert!(core.first_notice("example.com", Id(7)));
        assert!(!core.first_notice("bob@example.com", Id(7)));
        assert!(
            core.first_notice("other.org", Id(7)),
            "another server's message 7"
        );
        assert!(core.same_server("example.com", "bob@example.com"));
        assert!(!core.same_server("example.com", "other.org"));
        assert_eq!(core.server_address("bob@example.com"), "example.com");
        assert_eq!(core.account_label("bob@example.com"), "bob · example.com");
    }

    #[tokio::test]
    async fn accounts_pause_mute_and_keep_a_status() {
        let (core, _events) = Core::new(two_accounts(), CoreOptions::in_memory("t"));
        core.set_account_muted("other.org", true).unwrap();
        assert!(core.is_account_muted("other.org") && !core.is_account_muted("example.com"));
        core.set_paused("other.org", true).unwrap();
        assert!(core.is_paused("other.org"));
        core.set_own_presence("example.com", Some(PresenceStatus::Dnd))
            .unwrap();
        assert_eq!(core.account_presence("example.com"), PresenceStatus::Dnd);
        assert_eq!(core.account_presence("other.org"), PresenceStatus::Online);
        assert_eq!(core.own_presence("other.org"), None);
        core.set_own_presence("example.com", None).unwrap();
        assert_eq!(core.own_presence("example.com"), None);
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type("Cat.PNG"), "image/png");
        assert_eq!(content_type("notes"), "application/octet-stream");
        assert_eq!(content_type("clip.MKV"), "video/x-matroska");
        assert_eq!(content_type("clip.mov"), "video/quicktime");
        assert_eq!(content_type("song.flac"), "audio/flac");
    }

    #[tokio::test]
    async fn waiting_store_changes_are_not_queued_twice() {
        use futures_util::StreamExt;

        let changed = |inst: &str, what| CoreEvent::StoreChanged {
            inst: inst.into(),
            what,
        };
        let (core, mut events) = Core::new(ClientConfig::default(), CoreOptions::in_memory("t"));
        let m1 = Changed::Messages(Id(1));
        core.changed("a", [m1, m1, Changed::Dms]);
        core.changed("a", [m1]);
        core.emit(changed("a", Changed::Dms));
        core.changed("b", [m1]);
        // A meter reading does not stop the folding.
        core.emit(CoreEvent::InputLevel {
            db: -20.0,
            open: true,
        });
        core.changed("b", [m1]);
        // Other events are never folded, and changes after one come after it.
        core.emit(CoreEvent::Error("x".into()));
        core.emit(CoreEvent::Error("x".into()));
        core.changed("a", [m1]);
        let mut got = Vec::new();
        while let Some(event) = events.try_recv() {
            got.push(event);
        }
        assert_eq!(
            got,
            [
                changed("a", m1),
                changed("a", Changed::Dms),
                changed("b", m1),
                CoreEvent::InputLevel {
                    db: -20.0,
                    open: true,
                },
                CoreEvent::Error("x".into()),
                CoreEvent::Error("x".into()),
                changed("a", m1),
            ]
        );

        // Once received (through any of the three ways), the same change is reported again.
        core.changed("a", [m1]);
        assert_eq!(events.recv().await, Some(changed("a", m1)));
        core.changed("a", [m1]);
        assert_eq!(events.next().await, Some(changed("a", m1)));
        core.changed("a", [m1]);
        assert_eq!(events.try_recv(), Some(changed("a", m1)));
        assert_eq!(events.try_recv(), None);
    }
}
