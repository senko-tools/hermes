//! REST client for `/api/v1` (PLAN.md section 10): one typed method per endpoint.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use hermes_proto::api::{
    AckRequest, AddFriendRequest, AdminUser, AdminUserPatch, AuthResponse, BanRequest,
    CallRingRequest, ChangePasswordRequest, ChangeUsernameRequest, ChannelPosition,
    CreateChannelRequest, CreateDmRequest, CreateInviteRequest, CreateRoleRequest,
    CreateSpaceRequest, EditMessageRequest, HistoryQuery, InstanceResponse, LoginRequest,
    NotificationSettingRequest, OverrideRequest, PreloginRequest, PreloginResponse,
    RegisterRequest, RemoveAttachmentResponse, RolePosition, SearchQuery, SearchResponse,
    SendMessageRequest, SessionInfo, SessionPatch, TimeoutRequest, TransferSpaceRequest,
    UpdateChannelRequest, UpdateMeRequest, UpdateMemberRequest, UpdatePrivacyRequest,
    UpdateRoleRequest, UpdateSpaceRequest, UserProfile, VoiceJoinRequest, VoiceJoinResponse,
    VoiceSelfStateRequest, VoiceStatePatchRequest,
};
use hermes_proto::api::{CreateWebhookRequest, CreatedWebhook};
use hermes_proto::bots::{
    BotCallRequest, BotChannelKeys, BotEditRequest, BotProfile, BotReplyRequest, BotSelf,
    BotSendRequest, BotToken, CreateBotRequest, OwnBot, PutSpaceBotRequest, SetBotKeyRequest,
    SetCommandsRequest, SpaceBot, UpdateBotRequest,
};
use hermes_proto::compat::Lenient;
use hermes_proto::e2ee::{
    ChannelKeysResponse, DeclineKeyRequest, DeliverKeysRequest, DeviceQuery, KeyBackup, KeyLink,
    KeyLinkStep, KeyMembers, KeyPolicy, KeyPolicyOverride, KeyRequest, PutKeyBackup,
    RegisterDeviceRequest, RequestAllKeysRequest, RequestKeysRequest, SealedChannelKey,
    SignedLetterbox, StartEpochRequest, StartKeyLink, UserDevices,
};
use hermes_proto::gateway::SpaceSnapshot;
use hermes_proto::id::Id;
use hermes_proto::models::Relationship;
use hermes_proto::models::{
    Attachment, AuditEntry, Ban, Channel, CurrentUser, Invite, Member, Message, PrivacySettings,
    Role, Space, Thread, ThreadListing, Webhook,
};
use hermes_proto::{ApiError, ErrorBody, ErrorCode};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::address::HostPort;
use crate::tls::{self, Trust};

/// Requests that take longer fail (uploads have their own, longer limit).
const TIMEOUT: Duration = Duration::from_secs(30);
/// Connecting, TLS included. Short, since a failed connect is tried once more (see `send`).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// The most a server may send in answer: a hostile one must not be able to fill the memory.
const MAX_JSON_BYTES: usize = 64 << 20;
const MAX_ERROR_BYTES: usize = 64 << 10;
const MAX_THUMBNAIL_BYTES: usize = 32 << 20;
const MAX_FILE_BYTES: usize = 8 << 30;
const MAX_MEMBER_PAGES: usize = 2000;

/// The body of `res`, or an error once it goes past `max` bytes.
async fn read_capped(mut res: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    let too_large = || Error::Decode("the answer is too large".to_owned());
    let declared = res.content_length().unwrap_or(0);
    if declared > max as u64 {
        return Err(too_large());
    }
    let mut out = Vec::with_capacity(declared as usize);
    let watched = crate::progress::Progress::watched();
    if let Some(watched) = &watched {
        watched.expect(declared);
    }
    while let Some(chunk) = res.chunk().await.map_err(network)? {
        if let Some(watched) = &watched {
            watched.add(chunk.len());
        }
        if out.len() + chunk.len() > max {
            return Err(too_large());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// `bytes` as a body that says to `watched` how much of it was taken.
fn counted(bytes: Vec<u8>, watched: std::sync::Arc<crate::progress::Progress>) -> reqwest::Body {
    const PIECE: usize = 64 * 1024;
    let bytes = tokio_tungstenite::tungstenite::Bytes::from(bytes);
    let pieces = futures_util::stream::unfold(0, move |at| {
        let (bytes, watched) = (bytes.clone(), watched.clone());
        async move {
            let end = (at + PIECE).min(bytes.len());
            (at < end).then(|| {
                watched.add(end - at);
                (Ok::<_, std::io::Error>(bytes.slice(at..end)), end)
            })
        }
    });
    reqwest::Body::wrap_stream(pieces)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The server answered with an error body.
    Api(ApiError),
    /// No answer: connection refused, DNS, timeout, TLS (also a changed certificate).
    Network(String),
    /// An answer that could not be understood.
    Decode(String),
}

impl Error {
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Error::Api(e) => Some(e.code),
            _ => None,
        }
    }

    /// Whether the server, or a proxy before it, has trouble that may pass: it said neither yes
    /// nor no.
    pub fn is_temporary(&self) -> bool {
        match self {
            Error::Network(_) | Error::Decode(_) => true,
            Error::Api(e) => matches!(e.code, ErrorCode::RateLimited | ErrorCode::Internal),
        }
    }

    /// Whether retrying later may succeed (the request may not have reached the server).
    pub fn is_network(&self) -> bool {
        matches!(self, Error::Network(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api(e) => f.write_str(&e.message),
            Error::Network(e) => write!(f, "could not reach the server: {e}"),
            Error::Decode(e) => write!(f, "unexpected answer from the server: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The text shown for an error: lets a front end that reports errors as text write `?`.
impl From<Error> for String {
    fn from(e: Error) -> String {
        e.to_string()
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// What an uploader measured of a sound or video, sent with it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Measured<'a> {
    /// A sound's loudness, a byte per bar.
    pub waveform: Option<&'a [u8]>,
    pub duration_ms: Option<u64>,
    /// A video's picture size.
    pub size: Option<(u32, u32)>,
}

fn network(err: reqwest::Error) -> Error {
    // The full chain names the real cause (e.g. a fingerprint mismatch inside the TLS error).
    let mut text = err.to_string();
    let mut source = std::error::Error::source(&err);
    while let Some(s) = source {
        text.push_str(": ");
        text.push_str(&s.to_string());
        source = s.source();
    }
    Error::Network(text)
}

/// Why the server at `host` can't be used, in plain words with what to try, from the error of
/// the first request to it.
pub fn plain_words(host: &crate::address::HostPort, err: &Error) -> String {
    let at = host.display();
    let text = match err {
        Error::Network(text) => text,
        // Something answers, but not like Hermes.
        Error::Decode(_) => {
            return format!(
                "There is something at {at}, but it is not a Hermes server. Check the address."
            );
        }
        Error::Api(_) => return format!("{at}: {err}"),
    };
    let has = |any: &[&str]| any.iter().any(|t| text.contains(t));
    // The numbers are what the system says in any language: Windows, Linux, macOS.
    if has(&["could not look up", "dns error"]) {
        format!(
            "No server is called {}. Check the spelling. If it is right, look whether other \
             websites open.",
            host.host
        )
    } else if has(&["os error 10061", "os error 111)", "os error 61)"]) {
        format!(
            "Nothing answers at {at}. The server may be off, or it has another port: ask whoever \
             runs it. If it is behind a website, add :443 to the address."
        )
    } else if has(&[
        "timed out",
        "deadline has elapsed",
        "os error 10060",
        "os error 110)",
        "os error 60)",
    ]) {
        format!(
            "{at} does not answer. The server may be off, or a firewall is in the way. Try again \
             in a minute, then ask whoever runs it."
        )
    } else if has(&["InvalidContentType", "corrupt message"]) {
        format!(
            "{at} answers without encryption, so Hermes does not use it. The port may be wrong: \
             ask whoever runs the server."
        )
    } else if has(&[
        "os error 10051",
        "os error 10065",
        "os error 101)",
        "os error 113)",
    ]) {
        "This computer can't get there. Look whether the internet connection works.".to_owned()
    } else {
        format!("{at}: {err}")
    }
}

/// Percent-encodes one path segment or header value (everything but unreserved characters).
pub fn encode(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(b >> 4)] as char);
            out.push(HEX[usize::from(b & 0xf)] as char);
        }
    }
    out
}

/// At most this much of a body that is not an error JSON goes into [`Error::Decode`] (a proxy's
/// error page can be a whole HTML document, and the message is shown to the user).
const MAX_ERROR_TEXT: usize = 300;

/// `HTTP <status>: <start of the body>` for an answer that is not an error JSON.
fn unexpected(status: StatusCode, body: &[u8]) -> Error {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    let mut out = format!("HTTP {status}");
    if !text.is_empty() {
        out.push_str(": ");
        match text.char_indices().nth(MAX_ERROR_TEXT) {
            Some((cut, _)) => {
                out.push_str(&text[..cut]);
                out.push('…');
            }
            None => out.push_str(text),
        }
    }
    Error::Decode(out)
}

/// A REST client for one instance, optionally signed in.
#[derive(Debug, Clone)]
pub struct Rest {
    http: reqwest::Client,
    base: Arc<str>,
    token: Option<Arc<str>>,
    /// How far the server's clock is ahead of this computer's, in ms, as of its last answer.
    ahead: Arc<AtomicI64>,
}

/// A clock is taken to be wrong from here on.
pub const CLOCK_WRONG_MS: i64 = 5 * 60 * 1000;

/// Unix ms of an HTTP `Date` (`Sun, 06 Nov 1994 08:49:37 GMT`).
fn http_date(text: &str) -> Option<i64> {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let mut parts = text.split_once(", ")?.1.split(' ');
    let day: i64 = parts.next()?.parse().ok()?;
    let month = MONTHS.find(parts.next()?)? as i64 / 3 + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.splitn(3, ':').map(|n| n.parse::<i64>().ok());
    let (h, m, s) = (clock.next()??, clock.next()??, clock.next()??);
    // Days since 1970, with the year starting in March.
    let (y, m2) = (year - i64::from(month <= 2), (month + 9) % 12);
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (m2 * 306 + 5) / 10 + day - 1 - 719_468;
    Some((((days * 24 + h) * 60 + m) * 60 + s) * 1000)
}

impl Rest {
    pub fn new(host: &HostPort, trust: Trust) -> Result<Self> {
        let config = tls::client_config(trust, true).map_err(|e| Error::Network(e.to_string()))?;
        Self::with_tls((*config).clone(), host)
    }

    pub(crate) fn with_tls(config: rustls::ClientConfig, host: &HostPort) -> Result<Self> {
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(config)
            .dns_resolver(crate::net::Resolver)
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("hermes-client-core/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(network)?;
        Ok(Rest {
            http,
            base: format!("{}/api/v1", host.url()).into(),
            token: None,
            ahead: Arc::default(),
        })
    }

    /// [`Rest::with_tls`] that connects to `addr` only, whatever `host` resolves to: for testing
    /// each of a server's addresses (diagnostics). The certificate is still checked for `host`.
    pub(crate) fn with_tls_at(
        config: rustls::ClientConfig,
        host: &HostPort,
        addr: std::net::SocketAddr,
        timeout: Duration,
    ) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .use_preconfigured_tls(config)
            .connect_timeout(timeout)
            .timeout(timeout)
            .user_agent(concat!("hermes-client-core/", env!("CARGO_PKG_VERSION")));
        // An IP address is already the one address; a name is made to resolve to `addr`.
        if host.host.parse::<std::net::IpAddr>().is_err() {
            builder = builder.resolve(&host.host, addr);
        }
        let http = builder.build().map_err(network)?;
        Ok(Rest {
            http,
            base: format!("{}/api/v1", host.url()).into(),
            token: None,
            ahead: Arc::default(),
        })
    }

    /// The same client, sending `token`.
    pub fn with_token(&self, token: &str) -> Self {
        Rest {
            token: Some(token.into()),
            ..self.clone()
        }
    }

    /// How far the server's clock is ahead of this computer's, when that is far enough for one of
    /// them to be wrong.
    pub fn clock_off(&self) -> Option<i64> {
        let ahead = self.ahead.load(Ordering::Relaxed);
        (ahead.abs() > CLOCK_WRONG_MS).then_some(ahead)
    }

    /// The time to write into what is encrypted. Others compare it with the server's: by a clock
    /// that is wrong here, they would take a message for an old one sent again.
    pub fn now_ms(&self) -> i64 {
        now_ms() + self.clock_off().unwrap_or(0)
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .timeout(TIMEOUT);
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        req
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let (http, req) = req.build_split();
        let req = req.map_err(network)?;
        // The name is looked up before reqwest's connect timeout starts, which a slow DNS server
        // would otherwise use up (see `net`); reqwest's own lookup then answers from memory.
        if let Some(host) = req.url().domain() {
            crate::net::warm(host)
                .await
                .map_err(|err| Error::Network(format!("could not look up {host}: {err}")))?;
        }
        // A connect error means the request never left, so it can be sent again; by then the
        // host's other address family goes first (see `net`).
        let again = req.try_clone();
        let res = match http.execute(req).await {
            Ok(res) => res,
            Err(err) if err.is_connect() => {
                let host = err
                    .url()
                    .and_then(|u| u.host_str())
                    .unwrap_or("")
                    .to_owned();
                let first = network(err);
                crate::net::connect_failed(&host, &first.to_string());
                match again {
                    Some(again) => http.execute(again).await.map_err(network)?,
                    // A streamed body cannot be sent twice.
                    None => return Err(first),
                }
            }
            Err(err) => return Err(network(err)),
        };
        let date = res.headers().get(reqwest::header::DATE);
        if let Some(at) = date.and_then(|d| d.to_str().ok()).and_then(http_date) {
            self.ahead.store(at - now_ms(), Ordering::Relaxed);
        }
        if res.status().is_success() {
            return Ok(res);
        }
        let status = res.status();
        let bytes = read_capped(res, MAX_ERROR_BYTES).await?;
        match serde_json::from_slice::<ErrorBody>(&bytes) {
            Ok(body) => Err(Error::Api(body.error)),
            Err(_) => Err(unexpected(status, &bytes)),
        }
    }

    async fn json<T: DeserializeOwned>(&self, req: reqwest::RequestBuilder) -> Result<T> {
        let res = self.send(req).await?;
        let bytes = read_capped(res, MAX_JSON_BYTES).await?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Decode(e.to_string()))
    }

    async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T> {
        let mut req = self.request(method, path);
        if let Some(body) = body {
            req = req.json(body);
        }
        self.json(req).await
    }

    async fn empty<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<()> {
        let mut req = self.request(method, path);
        if let Some(body) = body {
            req = req.json(body);
        }
        let res = self.send(req).await?;
        debug_assert!(res.status() == StatusCode::NO_CONTENT || res.status().is_success());
        Ok(())
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.call::<(), T>(Method::GET, path, None).await
    }

    // ---- instance and auth ---------------------------------------------------------------

    pub async fn instance(&self) -> Result<InstanceResponse> {
        self.get("/instance").await
    }

    pub async fn register(&self, req: &RegisterRequest) -> Result<AuthResponse> {
        self.call(Method::POST, "/auth/register", Some(req)).await
    }

    /// How `username`'s password is turned into what [`Self::login`] sends.
    pub async fn prelogin(&self, username: &str) -> Result<PreloginResponse> {
        let req = PreloginRequest {
            username: username.to_owned(),
        };
        self.call(Method::POST, "/auth/prelogin", Some(&req)).await
    }

    pub async fn login(&self, req: &LoginRequest) -> Result<AuthResponse> {
        self.call(Method::POST, "/auth/login", Some(req)).await
    }

    pub async fn logout(&self) -> Result<()> {
        self.empty::<()>(Method::POST, "/auth/logout", None).await
    }

    pub async fn sessions(&self) -> Result<Vec<SessionInfo>> {
        self.get("/auth/sessions").await
    }

    /// Renames a session, or (the current one) updates what its device says about itself.
    pub async fn update_session(&self, id: Id, patch: &SessionPatch) -> Result<()> {
        self.empty(Method::PATCH, &format!("/auth/sessions/{id}"), Some(patch))
            .await
    }

    pub async fn delete_session(&self, id: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/auth/sessions/{id}"), None)
            .await
    }

    pub async fn me(&self) -> Result<CurrentUser> {
        self.get("/users/@me").await
    }

    pub async fn update_me(&self, req: &UpdateMeRequest) -> Result<CurrentUser> {
        self.call(Method::PATCH, "/users/@me", Some(req)).await
    }

    /// Publishes this device's public keys.
    pub async fn register_device(&self, req: &RegisterDeviceRequest) -> Result<()> {
        self.empty(Method::PUT, "/users/@me/devices", Some(req))
            .await
    }

    /// My keys sealed with my recovery key; `None` when I have none there.
    pub async fn key_backup(&self) -> Result<Option<KeyBackup>> {
        match self.get("/users/@me/key-backup").await {
            Err(Error::Api(e)) if e.code == ErrorCode::NotFound => Ok(None),
            other => other.map(Some),
        }
    }

    /// Replaces my key backup; the answer has no `data`.
    pub async fn put_key_backup(&self, req: &PutKeyBackup) -> Result<KeyBackup> {
        self.call(Method::PUT, "/users/@me/key-backup", Some(req))
            .await
    }

    pub async fn delete_key_backup(&self) -> Result<()> {
        self.empty::<()>(Method::DELETE, "/users/@me/key-backup", None)
            .await
    }

    /// Asks my other devices for my keys.
    pub async fn start_key_link(&self, req: &StartKeyLink) -> Result<KeyLink> {
        self.call(Method::POST, "/users/@me/key-links", Some(req))
            .await
    }

    pub async fn key_links(&self) -> Result<Vec<KeyLink>> {
        self.get("/users/@me/key-links").await
    }

    pub async fn step_key_link(&self, id: Id, step: &KeyLinkStep) -> Result<KeyLink> {
        self.call(
            Method::PATCH,
            &format!("/users/@me/key-links/{id}"),
            Some(step),
        )
        .await
    }

    pub async fn end_key_link(&self, id: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/users/@me/key-links/{id}"), None)
            .await
    }

    /// The devices of these users, revoked ones included.
    pub async fn query_devices(&self, users: &[Id]) -> Result<Vec<UserDevices>> {
        let req = DeviceQuery {
            user_ids: users.to_vec(),
        };
        self.call(Method::POST, "/users/devices", Some(&req)).await
    }

    pub async fn channel_keys(&self, channel: Id, device: &str) -> Result<ChannelKeysResponse> {
        self.get(&format!(
            "/channels/{channel}/keys?device={}",
            encode(device)
        ))
        .await
    }

    pub async fn channel_key_members(&self, channel: Id) -> Result<KeyMembers> {
        self.get(&format!("/channels/{channel}/keys/members")).await
    }

    pub async fn start_channel_epoch(&self, channel: Id, req: &StartEpochRequest) -> Result<()> {
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/keys/epochs"),
            Some(req),
        )
        .await
    }

    pub async fn deliver_channel_keys(
        &self,
        channel: Id,
        keys: Vec<SealedChannelKey>,
    ) -> Result<()> {
        let req = DeliverKeysRequest { keys };
        self.empty(
            Method::PUT,
            &format!("/channels/{channel}/keys"),
            Some(&req),
        )
        .await
    }

    pub async fn request_channel_keys(&self, channel: Id, req: &RequestKeysRequest) -> Result<()> {
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/keys/requests"),
            Some(req),
        )
        .await
    }

    /// Turns a waiting device down, for someone who may approve.
    pub async fn decline_key_request(&self, channel: Id, req: &DeclineKeyRequest) -> Result<()> {
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/keys/requests/decline"),
            Some(req),
        )
        .await
    }

    /// Asks for every channel key this device lacks at once (`features::KEY_SAFETY`).
    pub async fn request_all_keys(&self, req: &RequestAllKeysRequest) -> Result<()> {
        self.empty(Method::POST, "/users/@me/key-requests", Some(req))
            .await
    }

    pub async fn waiting_key_requests(&self) -> Result<Vec<KeyRequest>> {
        self.get("/users/@me/key-requests").await
    }

    pub async fn space_key_policy(&self, space: Id) -> Result<KeyPolicy> {
        self.get(&format!("/spaces/{space}/key-policy")).await
    }

    pub async fn set_space_key_policy(&self, space: Id, policy: KeyPolicy) -> Result<()> {
        self.empty(
            Method::PUT,
            &format!("/spaces/{space}/key-policy"),
            Some(&policy),
        )
        .await
    }

    pub async fn channel_key_policy(&self, channel: Id) -> Result<KeyPolicyOverride> {
        self.get(&format!("/channels/{channel}/key-policy")).await
    }

    pub async fn set_channel_key_policy(
        &self,
        channel: Id,
        policy: KeyPolicyOverride,
    ) -> Result<()> {
        self.empty(
            Method::PUT,
            &format!("/channels/{channel}/key-policy"),
            Some(&policy),
        )
        .await
    }

    /// Changes my username (not my display name); needs my password.
    pub async fn change_username(&self, req: &ChangeUsernameRequest) -> Result<CurrentUser> {
        self.call(Method::POST, "/users/@me/username", Some(req))
            .await
    }

    pub async fn friends(&self) -> Result<Vec<Relationship>> {
        self.get("/users/@me/friends").await
    }

    /// Sends a friend request to `name#1234`, or accepts theirs if they already asked.
    pub async fn add_friend(&self, handle: &str) -> Result<Relationship> {
        let req = AddFriendRequest {
            handle: handle.to_owned(),
        };
        self.call(Method::POST, "/users/@me/friends", Some(&req))
            .await
    }

    pub async fn accept_friend(&self, user: Id) -> Result<Relationship> {
        self.call::<(), _>(Method::PUT, &format!("/users/@me/friends/{user}"), None)
            .await
    }

    /// Removes a friend, declines a request or takes mine back.
    pub async fn remove_friend(&self, user: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/users/@me/friends/{user}"), None)
            .await
    }

    pub async fn user(&self, id: Id) -> Result<UserProfile> {
        self.get(&format!("/users/{id}")).await
    }

    /// Messages mentioning me, newest first.
    pub async fn mentions(&self, before: Option<Id>, limit: u32) -> Result<Vec<Message>> {
        let before = before.map_or_else(String::new, |id| format!("&before={id}"));
        self.get::<Lenient<Message>>(&format!("/users/@me/mentions?limit={limit}{before}"))
            .await
            .map(|l| l.0)
    }

    pub async fn set_notification_setting(
        &self,
        target: Id,
        req: &NotificationSettingRequest,
    ) -> Result<()> {
        self.empty(
            Method::PUT,
            &format!("/users/@me/notification-settings/{target}"),
            Some(req),
        )
        .await
    }

    pub async fn delete_notification_setting(&self, target: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/users/@me/notification-settings/{target}"),
            None,
        )
        .await
    }

    /// Full-text search, newest first.
    pub async fn search(&self, query: &SearchQuery) -> Result<SearchResponse> {
        let mut params = vec![format!("q={}", encode(&query.q))];
        for (name, value) in [
            ("space_id", query.space_id),
            ("channel_id", query.channel_id),
            ("author_id", query.author_id),
            ("before", query.before),
            ("after", query.after),
        ] {
            if let Some(id) = value {
                params.push(format!("{name}={id}"));
            }
        }
        if let Some(has) = query.has {
            params.push(format!("has={}", has.as_str()));
        }
        if let Some(limit) = query.limit {
            params.push(format!("limit={limit}"));
        }
        self.get(&format!("/search?{}", params.join("&"))).await
    }

    pub async fn admin_users(&self, after: Option<Id>, limit: u32) -> Result<Vec<AdminUser>> {
        let after = after.map_or_else(String::new, |id| format!("&after={id}"));
        self.get(&format!("/admin/users?limit={limit}{after}"))
            .await
    }

    pub async fn admin_update_user(&self, user: Id, req: &AdminUserPatch) -> Result<()> {
        self.empty(Method::PATCH, &format!("/admin/users/{user}"), Some(req))
            .await
    }

    /// Instance owners only: deletes an account after the grace period, or with `now` at once.
    pub async fn admin_delete_user(&self, user: Id, now: bool) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/admin/users/{user}?now={now}"),
            None,
        )
        .await
    }

    pub async fn change_password(&self, req: &ChangePasswordRequest) -> Result<()> {
        self.empty(Method::POST, "/users/@me/password", Some(req))
            .await
    }

    // ---- spaces, members, bans, audit log ------------------------------------------------

    pub async fn create_space(&self, name: &str) -> Result<SpaceSnapshot> {
        let req = CreateSpaceRequest { name: name.into() };
        self.call(Method::POST, "/spaces", Some(&req)).await
    }

    pub async fn update_space(&self, space: Id, req: &UpdateSpaceRequest) -> Result<Space> {
        self.call(Method::PATCH, &format!("/spaces/{space}"), Some(req))
            .await
    }

    pub async fn delete_space(&self, space: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/spaces/{space}"), None)
            .await
    }

    pub async fn transfer_space(&self, space: Id, user_id: Id) -> Result<()> {
        let req = TransferSpaceRequest { user_id };
        self.empty(
            Method::POST,
            &format!("/spaces/{space}/transfer"),
            Some(&req),
        )
        .await
    }

    /// One page of members, ordered by user ID.
    pub async fn members(&self, space: Id, after: Option<Id>, limit: u32) -> Result<Vec<Member>> {
        let after = after.map_or_else(String::new, |id| format!("&after={id}"));
        self.get::<Lenient<Member>>(&format!("/spaces/{space}/members?limit={limit}{after}"))
            .await
            .map(|l| l.0)
    }

    /// All members, page by page.
    pub async fn all_members(&self, space: Id) -> Result<Vec<Member>> {
        let mut all = Vec::new();
        let mut after = None;
        // A server that never stops answering must not keep this going for ever.
        for _ in 0..MAX_MEMBER_PAGES {
            let page = self.members(space, after, 100).await?;
            let done = page.len() < 100;
            after = page.last().map(|m| m.user.id);
            all.extend(page);
            if done || after.is_none() {
                break;
            }
        }
        Ok(all)
    }

    /// `user` may be `None` for `@me`.
    pub async fn update_member(
        &self,
        space: Id,
        user: Option<Id>,
        req: &UpdateMemberRequest,
    ) -> Result<Member> {
        let user = user.map_or_else(|| "@me".to_owned(), |u| u.to_string());
        self.call(
            Method::PATCH,
            &format!("/spaces/{space}/members/{user}"),
            Some(req),
        )
        .await
    }

    pub async fn two_factor(&self) -> Result<hermes_proto::api::TwoFactorStatus> {
        self.get("/users/@me/2fa").await
    }

    pub async fn two_factor_begin(
        &self,
        password: String,
    ) -> Result<hermes_proto::api::TwoFactorSecret> {
        self.call(
            Method::POST,
            "/users/@me/2fa/begin",
            Some(&hermes_proto::api::TwoFactorPassword { password }),
        )
        .await
    }

    pub async fn two_factor_confirm(&self, code: String) -> Result<()> {
        self.empty(
            Method::POST,
            "/users/@me/2fa/confirm",
            Some(&hermes_proto::api::TwoFactorCode { code }),
        )
        .await
    }

    pub async fn two_factor_disable(&self, password: String, code: String) -> Result<()> {
        self.empty(
            Method::POST,
            "/users/@me/2fa/disable",
            Some(&hermes_proto::api::TwoFactorDisable { password, code }),
        )
        .await
    }

    pub async fn mail_register_code(
        &self,
        req: &hermes_proto::api::EmailCodeRequest,
    ) -> Result<()> {
        self.empty(Method::POST, "/auth/email-code", Some(req))
            .await
    }

    pub async fn ask_password_reset(&self, req: &hermes_proto::api::ResetRequest) -> Result<()> {
        self.empty(Method::POST, "/auth/reset", Some(req)).await
    }

    pub async fn finish_password_reset(
        &self,
        req: &hermes_proto::api::ResetPasswordRequest,
    ) -> Result<hermes_proto::api::ResetResponse> {
        self.call(Method::POST, "/auth/reset/finish", Some(req))
            .await
    }

    pub async fn email(&self) -> Result<hermes_proto::api::EmailAddress> {
        self.get("/users/@me/email").await
    }

    pub async fn set_email(&self, email: String, password: String) -> Result<()> {
        let req = hermes_proto::api::SetEmailRequest { email, password };
        self.empty(Method::POST, "/users/@me/email", Some(&req))
            .await
    }

    pub async fn confirm_email(&self, code: String) -> Result<()> {
        let req = hermes_proto::api::TwoFactorCode { code };
        self.call::<_, hermes_proto::api::EmailAddress>(
            Method::POST,
            "/users/@me/email/confirm",
            Some(&req),
        )
        .await
        .map(drop)
    }

    pub async fn remove_email(&self, password: String) -> Result<()> {
        let req = hermes_proto::api::RemoveEmailRequest { password };
        self.empty(Method::POST, "/users/@me/email/remove", Some(&req))
            .await
    }

    pub async fn admin_test_email(&self, email: String) -> Result<()> {
        let req = hermes_proto::api::AdminTestEmailRequest { email };
        self.empty(Method::POST, "/admin/email/test", Some(&req))
            .await
    }

    pub async fn blocks(&self) -> Result<Vec<Id>> {
        self.get("/users/@me/blocks").await
    }

    pub async fn block(&self, user: Id) -> Result<()> {
        self.empty::<()>(Method::PUT, &format!("/users/@me/blocks/{user}"), None)
            .await
    }

    pub async fn unblock(&self, user: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/users/@me/blocks/{user}"), None)
            .await
    }

    /// Everything the server holds about me, as readable JSON.
    pub async fn export_account(&self) -> Result<Vec<u8>> {
        let data: serde_json::Value = self.get("/users/@me/export").await?;
        serde_json::to_vec_pretty(&data).map_err(|e| Error::Decode(e.to_string()))
    }

    pub async fn delete_account(&self, password: String, delete_messages: bool) -> Result<()> {
        self.empty(
            Method::POST,
            "/users/@me/delete",
            Some(&hermes_proto::api::DeleteAccountRequest {
                password,
                delete_messages,
            }),
        )
        .await
    }

    pub async fn report(
        &self,
        channel: Id,
        message: Id,
        reason: String,
        excerpt: String,
    ) -> Result<()> {
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/messages/{message}/report"),
            Some(&hermes_proto::api::ReportRequest { reason, excerpt }),
        )
        .await
    }

    pub async fn reports(&self, space: Id) -> Result<Vec<hermes_proto::models::Report>> {
        self.get(&format!("/spaces/{space}/reports")).await
    }

    pub async fn resolve_report(&self, space: Id, report: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/spaces/{space}/reports/{report}"),
            None,
        )
        .await
    }

    pub async fn bulk_delete(&self, channel: Id, ids: Vec<Id>) -> Result<()> {
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/messages/bulk-delete"),
            Some(&hermes_proto::api::BulkDeleteRequest { ids }),
        )
        .await
    }

    pub async fn admin_log(&self) -> Result<Vec<hermes_proto::api::AdminLogEntry>> {
        self.get("/admin/log").await
    }

    pub async fn admin_settings(&self) -> Result<hermes_proto::api::AdminSettings> {
        self.get("/admin/settings").await
    }

    /// Numbers about the running server (instance admins; servers with
    /// `features::SERVER_HEALTH`).
    pub async fn admin_health(&self) -> Result<hermes_proto::api::ServerHealth> {
        self.get("/admin/health").await
    }

    /// What the server's host should look at (instance admins; servers with
    /// `features::SERVER_CHECKS`).
    pub async fn admin_checks(&self) -> Result<Vec<hermes_proto::api::HealthCheck>> {
        self.get("/admin/checks").await
    }

    pub async fn set_admin_settings(
        &self,
        settings: &hermes_proto::api::UpdateAdminSettings,
    ) -> Result<hermes_proto::api::AdminSettings> {
        self.call(Method::PATCH, "/admin/settings", Some(settings))
            .await
    }

    /// `seconds` of only being able to read; 0 ends it.
    pub async fn timeout(
        &self,
        space: Id,
        user: Id,
        seconds: u32,
        reason: Option<String>,
    ) -> Result<()> {
        self.empty(
            Method::PUT,
            &format!("/spaces/{space}/members/{user}/timeout"),
            Some(&hermes_proto::api::TimeoutRequest { seconds, reason }),
        )
        .await
    }

    pub async fn kick(&self, space: Id, user: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/spaces/{space}/members/{user}"),
            None,
        )
        .await
    }

    pub async fn leave_space(&self, space: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/spaces/{space}/members/@me"),
            None,
        )
        .await
    }

    pub async fn bans(&self, space: Id) -> Result<Vec<Ban>> {
        self.get(&format!("/spaces/{space}/bans")).await
    }

    pub async fn ban(&self, space: Id, user: Id, req: &BanRequest) -> Result<()> {
        self.empty(
            Method::PUT,
            &format!("/spaces/{space}/bans/{user}"),
            Some(req),
        )
        .await
    }

    pub async fn unban(&self, space: Id, user: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/spaces/{space}/bans/{user}"),
            None,
        )
        .await
    }

    pub async fn audit_log(
        &self,
        space: Id,
        before: Option<Id>,
        limit: u32,
    ) -> Result<Vec<AuditEntry>> {
        let before = before.map_or_else(String::new, |id| format!("&before={id}"));
        self.get::<Lenient<AuditEntry>>(&format!("/spaces/{space}/audit-log?limit={limit}{before}"))
            .await
            .map(|l| l.0)
    }

    // ---- roles ----------------------------------------------------------------------------

    pub async fn create_role(&self, space: Id, req: &CreateRoleRequest) -> Result<Role> {
        self.call(Method::POST, &format!("/spaces/{space}/roles"), Some(req))
            .await
    }

    pub async fn update_role(&self, space: Id, role: Id, req: &UpdateRoleRequest) -> Result<Role> {
        self.call(
            Method::PATCH,
            &format!("/spaces/{space}/roles/{role}"),
            Some(req),
        )
        .await
    }

    pub async fn create_emoji(
        &self,
        space: Id,
        req: &hermes_proto::api::CreateEmojiRequest,
    ) -> Result<hermes_proto::models::CustomEmoji> {
        self.call(Method::POST, &format!("/spaces/{space}/emojis"), Some(req))
            .await
    }

    pub async fn rename_emoji(
        &self,
        space: Id,
        emoji: Id,
        name: &str,
    ) -> Result<hermes_proto::models::CustomEmoji> {
        let req = hermes_proto::api::UpdateEmojiRequest { name: name.into() };
        let path = format!("/spaces/{space}/emojis/{emoji}");
        self.call(Method::PATCH, &path, Some(&req)).await
    }

    pub async fn delete_emoji(&self, space: Id, emoji: Id) -> Result<()> {
        let path = format!("/spaces/{space}/emojis/{emoji}");
        self.empty::<()>(Method::DELETE, &path, None).await
    }

    pub async fn delete_role(&self, space: Id, role: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/spaces/{space}/roles/{role}"),
            None,
        )
        .await
    }

    pub async fn reorder_roles(&self, space: Id, order: &[RolePosition]) -> Result<Vec<Role>> {
        self.call(
            Method::PUT,
            &format!("/spaces/{space}/roles/order"),
            Some(&order),
        )
        .await
    }

    // ---- channels -------------------------------------------------------------------------

    pub async fn create_channel(&self, space: Id, req: &CreateChannelRequest) -> Result<Channel> {
        self.call(
            Method::POST,
            &format!("/spaces/{space}/channels"),
            Some(req),
        )
        .await
    }

    pub async fn reorder_channels(
        &self,
        space: Id,
        order: &[ChannelPosition],
    ) -> Result<Vec<Channel>> {
        self.call(
            Method::PUT,
            &format!("/spaces/{space}/channels/order"),
            Some(&order),
        )
        .await
    }

    pub async fn update_channel(&self, channel: Id, req: &UpdateChannelRequest) -> Result<Channel> {
        self.call(Method::PATCH, &format!("/channels/{channel}"), Some(req))
            .await
    }

    /// Deletes a channel; on a group DM this leaves it.
    pub async fn delete_channel(&self, channel: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/channels/{channel}"), None)
            .await
    }

    pub async fn set_override(&self, channel: Id, role: Id, req: &OverrideRequest) -> Result<()> {
        self.empty(
            Method::PUT,
            &format!("/channels/{channel}/overrides/{role}"),
            Some(req),
        )
        .await
    }

    pub async fn delete_override(&self, channel: Id, role: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/channels/{channel}/overrides/{role}"),
            None,
        )
        .await
    }

    // ---- messages -------------------------------------------------------------------------

    /// History, oldest first.
    pub async fn messages(&self, channel: Id, query: &HistoryQuery) -> Result<Vec<Message>> {
        let mut params = vec![format!("limit={}", query.limit())];
        for (name, value) in [
            ("before", query.before),
            ("after", query.after),
            ("around", query.around),
        ] {
            if let Some(id) = value {
                params.push(format!("{name}={id}"));
            }
        }
        self.get::<Lenient<Message>>(&format!(
            "/channels/{channel}/messages?{}",
            params.join("&")
        ))
        .await
        .map(|l| l.0)
    }

    pub async fn message(&self, channel: Id, message: Id) -> Result<Message> {
        self.get(&format!("/channels/{channel}/messages/{message}"))
            .await
    }

    pub async fn send_message(&self, channel: Id, req: &SendMessageRequest) -> Result<Message> {
        self.call(
            Method::POST,
            &format!("/channels/{channel}/messages"),
            Some(req),
        )
        .await
    }

    pub async fn edit_message(
        &self,
        channel: Id,
        message: Id,
        req: &EditMessageRequest,
    ) -> Result<Message> {
        self.call(
            Method::PATCH,
            &format!("/channels/{channel}/messages/{message}"),
            Some(req),
        )
        .await
    }

    /// Takes one file off a message; `message: None` back when that left nothing of it.
    pub async fn remove_attachment(
        &self,
        channel: Id,
        message: Id,
        attachment: Id,
    ) -> Result<RemoveAttachmentResponse> {
        self.call::<(), _>(
            Method::DELETE,
            &format!("/channels/{channel}/messages/{message}/attachments/{attachment}"),
            None,
        )
        .await
    }

    pub async fn delete_message(&self, channel: Id, message: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/channels/{channel}/messages/{message}"),
            None,
        )
        .await
    }

    pub async fn pin(&self, channel: Id, message: Id) -> Result<()> {
        self.empty::<()>(
            Method::PUT,
            &format!("/channels/{channel}/messages/{message}/pin"),
            None,
        )
        .await
    }

    pub async fn unpin(&self, channel: Id, message: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/channels/{channel}/messages/{message}/pin"),
            None,
        )
        .await
    }

    pub async fn pins(&self, channel: Id) -> Result<Vec<Message>> {
        self.get::<Lenient<Message>>(&format!("/channels/{channel}/pins"))
            .await
            .map(|l| l.0)
    }

    pub async fn react(&self, channel: Id, message: Id, emoji: &str) -> Result<()> {
        let path = format!(
            "/channels/{channel}/messages/{message}/reactions/{}",
            encode(emoji)
        );
        self.empty::<()>(Method::PUT, &path, None).await
    }

    /// Who reacted to a message, by emoji as the server has it.
    pub async fn reactors(
        &self,
        channel: Id,
        message: Id,
    ) -> Result<Vec<hermes_proto::models::ReactedWith>> {
        self.get(&format!("/channels/{channel}/messages/{message}/reactions"))
            .await
    }

    /// The thread of a message, started if there is none yet.
    pub async fn open_thread(&self, channel: Id, message: Id) -> Result<Thread> {
        let path = format!("/channels/{channel}/messages/{message}/thread");
        self.call::<(), _>(Method::POST, &path, None).await
    }

    pub async fn thread(&self, id: Id) -> Result<Thread> {
        self.get(&format!("/threads/{id}")).await
    }

    pub async fn threads(&self, channel: Id) -> Result<Vec<ThreadListing>> {
        self.get::<Lenient<ThreadListing>>(&format!("/channels/{channel}/threads"))
            .await
            .map(|l| l.0)
    }

    // ---- bots ------------------------------------------------------------------------------

    pub async fn own_bots(&self) -> Result<Vec<OwnBot>> {
        self.get("/users/@me/bots").await
    }

    pub async fn create_bot(&self, req: &CreateBotRequest) -> Result<OwnBot> {
        self.call(Method::POST, "/users/@me/bots", Some(req)).await
    }

    pub async fn update_bot(&self, bot: Id, req: &UpdateBotRequest) -> Result<OwnBot> {
        self.call(Method::PATCH, &format!("/users/@me/bots/{bot}"), Some(req))
            .await
    }

    pub async fn delete_bot(&self, bot: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/users/@me/bots/{bot}"), None)
            .await
    }

    pub async fn set_bot_key(&self, bot: Id, req: &SetBotKeyRequest) -> Result<BotToken> {
        let path = format!("/users/@me/bots/{bot}/key");
        self.call(Method::PUT, &path, Some(req)).await
    }

    /// By ID or name.
    pub async fn bot(&self, bot: &str) -> Result<BotProfile> {
        self.get(&format!("/bots/{}", encode(bot))).await
    }

    pub async fn space_bots(&self, space: Id) -> Result<Vec<SpaceBot>> {
        self.get(&format!("/spaces/{space}/bots")).await
    }

    pub async fn put_space_bot(
        &self,
        space: Id,
        bot: Id,
        req: &PutSpaceBotRequest,
    ) -> Result<SpaceBot> {
        self.call(
            Method::PUT,
            &format!("/spaces/{space}/bots/{bot}"),
            Some(req),
        )
        .await
    }

    pub async fn remove_space_bot(&self, space: Id, bot: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/spaces/{space}/bots/{bot}"), None)
            .await
    }

    /// Starts a channel's next key, and lets a bot read what is written with it.
    pub async fn let_bot_read(&self, channel: Id, bot: Id, req: &StartEpochRequest) -> Result<()> {
        let path = format!("/channels/{channel}/bots/{bot}/reading");
        self.empty(Method::PUT, &path, Some(req)).await
    }

    pub async fn stop_bot_reading(&self, channel: Id, bot: Id) -> Result<()> {
        let path = format!("/channels/{channel}/bots/{bot}/reading");
        self.empty::<()>(Method::DELETE, &path, None).await
    }

    pub async fn call_bot(&self, channel: Id, bot: Id, req: &BotCallRequest) -> Result<()> {
        let path = format!("/channels/{channel}/bots/{bot}/calls");
        self.empty(Method::POST, &path, Some(req)).await
    }

    pub async fn put_letterbox(&self, channel: Id, signed: &SignedLetterbox) -> Result<()> {
        let path = format!("/channels/{channel}/letterbox");
        self.empty(Method::PUT, &path, Some(signed)).await
    }

    // What a bot itself may ask for; a person's token gets nowhere here.

    pub async fn bot_self(&self) -> Result<BotSelf> {
        self.get("/bot").await
    }

    pub async fn set_bot_commands(&self, req: &SetCommandsRequest) -> Result<()> {
        self.empty(Method::PUT, "/bot/commands", Some(req)).await
    }

    pub async fn bot_kick(&self, space: Id, user: Id) -> Result<()> {
        let path = format!("/bot/spaces/{space}/members/{user}");
        self.empty(Method::DELETE, &path, None::<&()>).await
    }

    pub async fn bot_timeout(&self, space: Id, user: Id, req: &TimeoutRequest) -> Result<()> {
        let path = format!("/bot/spaces/{space}/members/{user}/timeout");
        self.empty(Method::PUT, &path, Some(req)).await
    }

    pub async fn bot_ban(&self, space: Id, user: Id, req: &BanRequest) -> Result<()> {
        let path = format!("/bot/spaces/{space}/bans/{user}");
        self.empty(Method::PUT, &path, Some(req)).await
    }

    pub async fn bot_unban(&self, space: Id, user: Id) -> Result<()> {
        let path = format!("/bot/spaces/{space}/bans/{user}");
        self.empty(Method::DELETE, &path, None::<&()>).await
    }

    pub async fn query_devices_as_bot(&self, users: &[Id]) -> Result<Vec<UserDevices>> {
        let req = DeviceQuery {
            user_ids: users.to_vec(),
        };
        self.call(Method::POST, "/bot/devices", Some(&req)).await
    }

    pub async fn bot_send(&self, channel: Id, req: &BotSendRequest) -> Result<Message> {
        let path = format!("/bot/channels/{channel}/messages");
        self.call(Method::POST, &path, Some(req)).await
    }

    pub async fn bot_edit(
        &self,
        channel: Id,
        message: Id,
        req: &BotEditRequest,
    ) -> Result<Message> {
        let path = format!("/bot/channels/{channel}/messages/{message}");
        self.call(Method::PATCH, &path, Some(req)).await
    }

    pub async fn bot_delete(&self, channel: Id, message: Id) -> Result<()> {
        let path = format!("/bot/channels/{channel}/messages/{message}");
        self.empty::<()>(Method::DELETE, &path, None).await
    }

    pub async fn bot_channel_keys(&self, channel: Id, device: &str) -> Result<BotChannelKeys> {
        let device = encode(device);
        self.get(&format!("/bot/channels/{channel}/keys?device={device}"))
            .await
    }

    pub async fn bot_reply(&self, call: &str, req: &BotReplyRequest) -> Result<()> {
        let path = format!("/bot/calls/{}/replies", encode(call));
        self.empty(Method::POST, &path, Some(req)).await
    }

    pub async fn webhooks(&self, channel: Id) -> Result<Vec<Webhook>> {
        self.get(&format!("/channels/{channel}/webhooks")).await
    }

    pub async fn create_webhook(&self, channel: Id, name: &str) -> Result<CreatedWebhook> {
        let path = format!("/channels/{channel}/webhooks");
        let req = CreateWebhookRequest { name: name.into() };
        self.call(Method::POST, &path, Some(&req)).await
    }

    pub async fn delete_webhook(&self, channel: Id, webhook: Id) -> Result<()> {
        let path = format!("/channels/{channel}/webhooks/{webhook}");
        self.empty::<()>(Method::DELETE, &path, None).await
    }

    /// Where another program posts to.
    pub fn webhook_address(&self, webhook: Id, token: &str) -> String {
        format!("{}/webhooks/{webhook}/{token}", self.base)
    }

    pub async fn vote(&self, channel: Id, message: Id, choices: Vec<u8>) -> Result<()> {
        let path = format!("/channels/{channel}/messages/{message}/poll/votes");
        let body = hermes_proto::api::VoteRequest { choices };
        self.empty(Method::PUT, &path, Some(&body)).await
    }

    pub async fn close_poll(&self, channel: Id, message: Id) -> Result<()> {
        let path = format!("/channels/{channel}/messages/{message}/poll/close");
        self.empty::<()>(Method::POST, &path, None).await
    }

    pub async fn unreact(&self, channel: Id, message: Id, emoji: &str) -> Result<()> {
        let path = format!(
            "/channels/{channel}/messages/{message}/reactions/{}",
            encode(emoji)
        );
        self.empty::<()>(Method::DELETE, &path, None).await
    }

    /// Removes someone else's reaction (`MANAGE_MESSAGES`).
    pub async fn remove_reaction(
        &self,
        channel: Id,
        message: Id,
        emoji: &str,
        user: Id,
    ) -> Result<()> {
        let path = format!(
            "/channels/{channel}/messages/{message}/reactions/{}/{user}",
            encode(emoji)
        );
        self.empty::<()>(Method::DELETE, &path, None).await
    }

    pub async fn typing(&self, channel: Id) -> Result<()> {
        self.empty::<()>(Method::POST, &format!("/channels/{channel}/typing"), None)
            .await
    }

    pub async fn ack(&self, channel: Id, message_id: Id) -> Result<()> {
        let req = AckRequest { message_id };
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/ack"),
            Some(&req),
        )
        .await
    }

    // ---- attachments ----------------------------------------------------------------------

    pub async fn upload(
        &self,
        filename: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Attachment> {
        self.upload_measured(filename, content_type, bytes, Measured::default())
            .await
    }

    /// An upload with what was measured of a sound or video.
    pub async fn upload_measured(
        &self,
        filename: &str,
        content_type: &str,
        bytes: Vec<u8>,
        measured: Measured<'_>,
    ) -> Result<Attachment> {
        let Measured {
            waveform,
            duration_ms,
            size,
        } = measured;
        let mut req = self
            .request(Method::POST, "/attachments")
            .timeout(UPLOAD_TIMEOUT)
            .header("content-type", content_type)
            .header("x-filename", encode(filename));
        if let Some(waveform) = waveform.filter(|w| !w.is_empty()) {
            let hex: String = waveform.iter().map(|b| format!("{b:02x}")).collect();
            req = req.header("x-waveform", hex);
        }
        if let Some(ms) = duration_ms {
            req = req.header("x-duration-ms", ms.to_string());
        }
        if let Some((width, height)) = size {
            req = req
                .header("x-width", width.to_string())
                .header("x-height", height.to_string());
        }
        self.json(match crate::progress::Progress::watched() {
            Some(watched) => {
                // The server is told the size, as it is for a body in one piece.
                let length = bytes.len();
                watched.expect(length as u64);
                req.header(reqwest::header::CONTENT_LENGTH, length)
                    .body(counted(bytes, watched))
            }
            None => req.body(bytes),
        })
        .await
    }

    /// Sends a video's poster (a picture of it), as its uploader.
    pub async fn set_poster(&self, attachment: Id, picture: Vec<u8>) -> Result<()> {
        let req = self
            .request(Method::PUT, &format!("/attachments/{attachment}/thumb"))
            .timeout(UPLOAD_TIMEOUT)
            .body(picture);
        self.send(req).await.map(|_| ())
    }

    pub async fn download(&self, attachment: Id, filename: &str) -> Result<Vec<u8>> {
        let req = self
            .request(
                Method::GET,
                &format!("/attachments/{attachment}/{}", encode(filename)),
            )
            .timeout(UPLOAD_TIMEOUT);
        let res = self.send(req).await?;
        read_capped(res, MAX_FILE_BYTES).await
    }

    /// Bytes `start..=end` of a stored file: media reads what it plays, not the whole file.
    pub async fn download_range(
        &self,
        attachment: Id,
        filename: &str,
        start: u64,
        end: u64,
    ) -> Result<Vec<u8>> {
        let req = self
            .request(
                Method::GET,
                &format!("/attachments/{attachment}/{}", encode(filename)),
            )
            .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
            .timeout(UPLOAD_TIMEOUT);
        let res = self.send(req).await?;
        if res.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(Error::Decode(format!(
                "the server sent HTTP {} for a part of a file",
                res.status()
            )));
        }
        read_capped(res, (end - start + 1) as usize).await
    }

    pub async fn thumbnail(&self, attachment: Id) -> Result<Vec<u8>> {
        let res = self
            .send(self.request(Method::GET, &format!("/attachments/{attachment}/thumb")))
            .await?;
        read_capped(res, MAX_THUMBNAIL_BYTES).await
    }

    // ---- DMs ------------------------------------------------------------------------------

    pub async fn dms(&self) -> Result<Vec<Channel>> {
        self.get::<Lenient<Channel>>("/dms").await.map(|l| l.0)
    }

    /// One recipient reuses the 1:1 DM; more create a group DM.
    pub async fn create_dm(&self, recipient_ids: Vec<Id>) -> Result<Channel> {
        let req = CreateDmRequest { recipient_ids };
        self.call(Method::POST, "/dms", Some(&req)).await
    }

    /// Accepts a message request: it becomes a normal DM.
    pub async fn accept_dm(&self, dm: Id) -> Result<Channel> {
        self.call::<(), _>(Method::POST, &format!("/dms/{dm}/accept"), None)
            .await
    }

    pub async fn privacy(&self) -> Result<PrivacySettings> {
        self.get("/users/@me/privacy").await
    }

    pub async fn update_privacy(&self, req: &UpdatePrivacyRequest) -> Result<PrivacySettings> {
        self.call(Method::PATCH, "/users/@me/privacy", Some(req))
            .await
    }

    /// Closes a 1:1 DM for me: it leaves my list until a message or call reopens it.
    pub async fn close_dm(&self, dm: Id) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/dms/{dm}"), None)
            .await
    }

    pub async fn add_recipient(&self, dm: Id, user: Id) -> Result<()> {
        self.empty::<()>(Method::PUT, &format!("/dms/{dm}/recipients/{user}"), None)
            .await
    }

    pub async fn remove_recipient(&self, dm: Id, user: Id) -> Result<()> {
        self.empty::<()>(
            Method::DELETE,
            &format!("/dms/{dm}/recipients/{user}"),
            None,
        )
        .await
    }

    // ---- invites --------------------------------------------------------------------------

    pub async fn create_invite(&self, space: Id, req: &CreateInviteRequest) -> Result<Invite> {
        self.call(Method::POST, &format!("/spaces/{space}/invites"), Some(req))
            .await
    }

    pub async fn invites(&self, space: Id) -> Result<Vec<Invite>> {
        self.get(&format!("/spaces/{space}/invites")).await
    }

    pub async fn invite_preview(&self, code: &str) -> Result<Invite> {
        self.get(&format!("/invites/{}", encode(code))).await
    }

    pub async fn join_invite(&self, code: &str) -> Result<SpaceSnapshot> {
        self.call::<(), _>(Method::POST, &format!("/invites/{}", encode(code)), None)
            .await
    }

    pub async fn delete_invite(&self, code: &str) -> Result<()> {
        self.empty::<()>(Method::DELETE, &format!("/invites/{}", encode(code)), None)
            .await
    }

    // ---- voice ----------------------------------------------------------------------------

    pub async fn voice_join(&self, req: &VoiceJoinRequest) -> Result<VoiceJoinResponse> {
        self.call(Method::POST, "/voice/join", Some(req)).await
    }

    pub async fn voice_self_state(&self, req: &VoiceSelfStateRequest) -> Result<()> {
        self.empty(Method::PATCH, "/voice/@me", Some(req)).await
    }

    /// Server mute/deafen, move (`channel_id: Some(Some(id))`) or disconnect (`Some(None)`).
    pub async fn update_voice_state(
        &self,
        space: Id,
        user: Id,
        req: &VoiceStatePatchRequest,
    ) -> Result<()> {
        self.empty(
            Method::PATCH,
            &format!("/spaces/{space}/voice-states/{user}"),
            Some(req),
        )
        .await
    }

    /// Rings the DM's recipients (all of them when `user_ids` is `None`).
    pub async fn ring(&self, channel: Id, user_ids: Option<Vec<Id>>) -> Result<()> {
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/call/ring"),
            Some(&CallRingRequest { user_ids }),
        )
        .await
    }

    /// Stops a call from ringing me, on all my devices. The caller is told that I declined, or
    /// with `silently` nothing at all.
    pub async fn decline_call(&self, channel: Id, silently: bool) -> Result<()> {
        let how = if silently { "silence" } else { "decline" };
        self.empty(
            Method::POST,
            &format!("/channels/{channel}/call/{how}"),
            None::<&()>,
        )
        .await
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_clock_is_read_and_followed_when_this_one_is_wrong() {
        let at = |text| http_date(text);
        assert_eq!(at("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777_000));
        assert_eq!(at("Thu, 29 Feb 2024 00:00:00 GMT"), Some(1_709_164_800_000));
        assert_eq!(at("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(at("yesterday"), None);
        let host = HostPort::parse("127.0.0.1:1").unwrap();
        let rest = Rest::new(&host, Trust::Ca).unwrap();
        rest.ahead.store(-60_000, Ordering::Relaxed);
        assert_eq!(rest.clock_off(), None, "a minute is not wrong");
        rest.ahead.store(-7_200_000, Ordering::Relaxed);
        assert!((now_ms() - 7_200_000 - rest.now_ms()).abs() < 1000);
    }

    #[test]
    fn encoding() {
        assert_eq!(encode("😀"), "%F0%9F%98%80");
        assert_eq!(encode("a b/c.png"), "a%20b%2Fc.png");
        assert_eq!(encode("Ab-9_~."), "Ab-9_~.");
        assert_eq!(encode("\n\u{ff}"), "%0A%C3%BF");
    }

    #[test]
    fn unexpected_answers_are_cut_short() {
        let text = |e: Error| match e {
            Error::Decode(t) => t,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            text(unexpected(StatusCode::BAD_GATEWAY, b"")),
            "HTTP 502 Bad Gateway"
        );
        assert_eq!(
            text(unexpected(StatusCode::BAD_GATEWAY, b" upstream down\n")),
            "HTTP 502 Bad Gateway: upstream down"
        );
        let page = "é".repeat(5000);
        let cut = text(unexpected(StatusCode::BAD_GATEWAY, page.as_bytes()));
        assert_eq!(
            cut.chars().count(),
            "HTTP 502 Bad Gateway: ".len() + MAX_ERROR_TEXT + 1
        );
        assert!(cut.ends_with("é…"));
    }
}
