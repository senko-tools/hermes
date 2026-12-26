//! REST request and response bodies (PLAN.md section 10) that are not plain models.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
/// A setting of the server: a number, a text, or yes and no.
pub use serde_json::Value as SettingValue;

use crate::gateway::InstanceLimits;
use crate::id::Id;
use crate::models::{ChannelKind, CurrentUser, DmFrom, Message, NotificationLevel, User, Webhook};
use crate::permissions::Permissions;

/// A field of a `PATCH` body that can be cleared: absent = unchanged (`None`), `null` = clear
/// (`Some(None)`), a value = set (`Some(Some(v))`). Use with
/// `#[serde(default, deserialize_with = "patch", skip_serializing_if = "Option::is_none")]`.
pub type Patch<T> = Option<Option<T>>;

/// Deserializes a present field (even `null`) as `Some`, so a missing field stays `None`.
pub fn patch<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Patch<T>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// `?before&after&limit` of list endpoints (PLAN.md section 10, "Pagination").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pagination {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl Pagination {
    pub const DEFAULT_LIMIT: u32 = 50;
    pub const MAX_LIMIT: u32 = 100;

    /// `limit` with the default applied, clamped to `1..=MAX_LIMIT`.
    pub fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(Self::DEFAULT_LIMIT)
            .clamp(1, Self::MAX_LIMIT)
    }
}

/// `registration.mode` of an instance: who may create an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationMode {
    Open,
    #[default]
    InviteOnly,
    Closed,
}

/// Whether a server uses email addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailMode {
    #[default]
    Off,
    /// Whoever wants to can add one.
    Optional,
    /// New accounts need one.
    Required,
}

/// `POST /auth/email-code`: mails a code to register with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailCodeRequest {
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
}

/// `GET /users/@me/email`: my confirmed address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailAddress {
    pub email: Option<String>,
}

/// `POST /users/@me/email`: mails a code to the new address, for `/users/@me/email/confirm`
/// ([`TwoFactorCode`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetEmailRequest {
    pub email: String,
    pub password: String,
}

/// `POST /users/@me/email/remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveEmailRequest {
    pub password: String,
}

/// `POST /auth/reset`: mails a code for a new password, if there is such an account and it has
/// an address. The answer does not say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetRequest {
    /// A name or an email address.
    pub login: String,
}

/// `POST /auth/reset/finish`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetPasswordRequest {
    pub code: String,
    /// As in [`RegisterRequest`]: with `kdf`, the sign-in secret.
    pub new_password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<PasswordKdf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetResponse {
    /// Whose password it was, to sign in with.
    pub username: String,
}

/// `POST /admin/email/test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminTestEmailRequest {
    pub email: String,
}

/// `GET /instance` (no auth): what a client shows when adding an instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceResponse {
    pub name: String,
    pub description: String,
    /// Server version (`CARGO_PKG_VERSION`).
    pub version: String,
    pub protocol_version: u32,
    /// A mode from a newer server reads as `invite_only`.
    #[serde(deserialize_with = "crate::compat::or_default")]
    pub registration_mode: RegistrationMode,
    pub limits: InstanceLimits,
    pub voice: InstanceVoice,
    /// What this server can do beyond protocol 2 ([`crate::compat::features`]). Older servers
    /// send none.
    #[serde(default)]
    pub features: Vec<String>,
    /// For how many days a deleted account can be restored by signing in; 0 = deleted at once
    /// (also what older servers mean).
    #[serde(default)]
    pub deletion_grace_days: u32,
    #[serde(default, deserialize_with = "crate::compat::or_default")]
    pub email: EmailMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceVoice {
    pub enabled: bool,
}

/// How a password is turned into the secrets of docs/e2ee.md, "Easy sign-in": Argon2id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordKdf {
    /// 16 bytes, base64.
    pub salt: String,
    pub memory_kib: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl PasswordKdf {
    const MEMORY_KIB: u32 = 64 * 1024;
    const PASSES: u32 = 3;

    /// Today's settings.
    pub fn with_salt(salt: String) -> PasswordKdf {
        PasswordKdf {
            salt,
            memory_kib: Self::MEMORY_KIB,
            passes: Self::PASSES,
            lanes: 1,
        }
    }

    /// Whether it is as strong as today's settings and not absurd: a server must not be able to
    /// make guessing cheap, or a device run out of memory.
    pub fn is_acceptable(&self) -> bool {
        self.salt.len() == 24
            && (Self::MEMORY_KIB..=1024 * 1024).contains(&self.memory_kib)
            && (Self::PASSES..=16).contains(&self.passes)
            && (1..=8).contains(&self.lanes)
    }
}

/// `POST /auth/prelogin`: how to sign in as someone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreloginRequest {
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreloginResponse {
    /// Missing: an account from before, which sends the password itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<PasswordKdf>,
}

/// `POST /auth/register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
    pub device_name: String,
    /// What tells this device apart in the list of sessions (newer clients).
    #[serde(default, skip_serializing_if = "DeviceDetails::is_empty")]
    pub device: DeviceDetails,
    /// `password` is the sign-in secret made with these settings, not the password itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<PasswordKdf>,
    /// The key of the account's backup, locked with the password: an empty backup starts with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_lock: Option<String>,
    /// Where the server needs one, or the person wants one: with the code mailed to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_code: Option<String>,
}

/// What a client says about the device a session runs on, so the person can tell their
/// sessions apart. Each part is optional and at most 64 characters; servers drop anything else.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceDetails {
    /// The app and its version, e.g. "Hermes 1.5.0".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    /// The system, e.g. "Windows 10" or "Arch Linux".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// The computer's name; clients send it only when the person allows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

impl DeviceDetails {
    pub const MAX_CHARS: usize = 64;

    pub fn is_empty(&self) -> bool {
        self.client_version.is_none() && self.os.is_none() && self.hostname.is_none()
    }
}

/// `POST /auth/login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    pub device_name: String,
    #[serde(default, skip_serializing_if = "DeviceDetails::is_empty")]
    pub device: DeviceDetails,
    /// The code from an authenticator, on accounts that have two-factor login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp: Option<String>,
    /// Restores an account waiting to be deleted (`ACCOUNT_PENDING_DELETION`) and signs in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restore: bool,
    /// `password` is the sign-in secret (`POST /auth/prelogin`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub derived: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorStatus {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorPassword {
    pub password: String,
}

/// To put in an authenticator app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorSecret {
    pub secret: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorCode {
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoFactorDisable {
    pub password: String,
    pub code: String,
}

/// `POST /users/@me/delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteAccountRequest {
    pub password: String,
    #[serde(default)]
    pub delete_messages: bool,
}

/// `POST /channels/{id}/messages/{mid}/report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportRequest {
    pub reason: String,
    /// What the reporter shows of it: the server cannot read an encrypted message.
    #[serde(default)]
    pub excerpt: String,
}

impl ReportRequest {
    pub const MAX_REASON_CHARS: usize = 300;
    pub const MAX_EXCERPT_CHARS: usize = 2000;
}

/// `POST /channels/{id}/messages/bulk-delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkDeleteRequest {
    pub ids: Vec<Id>,
}

impl BulkDeleteRequest {
    pub const MAX_IDS: usize = 100;
}

/// `GET /admin/users/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminUserDetail {
    pub created_at: i64,
    pub last_online_at: Option<i64>,
    pub sessions: u32,
    pub storage_bytes: u64,
    pub spaces: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// `GET /admin/log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminLogEntry {
    pub id: Id,
    pub actor_id: Id,
    pub target_id: Option<Id>,
    pub action: String,
    pub details: String,
    pub created_at: i64,
}

/// `GET /admin/settings`, and the answer to a `PATCH`: what an instance admin can change while
/// the server runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminSettings {
    pub registration_mode: RegistrationMode,
    /// Whether an account an instance owner deletes loses its messages too. The same as
    /// `accounts.delete_messages_on_removal` in `values`, which older servers do not send.
    #[serde(default)]
    pub delete_messages_on_removal: bool,
    /// The settings, by their key in the config file (`limits.max_pins_per_channel`).
    #[serde(default)]
    pub values: BTreeMap<String, serde_json::Value>,
    /// What the config file says, for those that were changed from it.
    #[serde(default)]
    pub file_values: BTreeMap<String, serde_json::Value>,
    /// The keys only an instance owner may change: they delete things.
    #[serde(default)]
    pub owner_only: Vec<String>,
}

/// `PATCH /admin/settings`: only what is there changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateAdminSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration_mode: Option<RegistrationMode>,
    /// By key; null goes back to the config file's.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, serde_json::Value>,
}

/// `GET /admin/health` (instance admins, #103): numbers about the running server, so choices
/// such as splitting the voice lock are made on measurements. Counts are as of the request;
/// timings and sizes are since the server started. Every field has a default, so a client can
/// read the answer of a server that reports more or less.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerHealth {
    pub uptime_secs: u64,
    pub gateway: GatewayHealth,
    pub voice: VoiceHealth,
    pub storage: StorageHealth,
}

/// `GET /admin/checks` (instance admins): what a host should know, and what to do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheck {
    pub level: HealthLevel,
    /// What was looked at: `Voice`, `Backup`.
    pub about: String,
    pub text: String,
    /// What to do; empty when nothing.
    #[serde(default)]
    pub fix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    Good,
    /// Worth a look.
    Advice,
    /// Something does not work.
    Problem,
    #[serde(other)]
    Unknown,
}

/// The gateway part of [`ServerHealth`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayHealth {
    /// Sessions the server keeps, connected or waiting to be resumed.
    pub sessions: u32,
    /// Of those, the ones with an open WebSocket.
    pub connections: u32,
    /// Events waiting to be written to the busiest connection.
    pub queue_max: u32,
    /// Events waiting to be written, over all connections.
    pub queue_total: u64,
    /// Events one connection may have waiting before it is closed (4009).
    pub queue_capacity: u32,
    /// Size of the last `ready` sent, in bytes; 0 before the first.
    pub ready_bytes_last: u64,
    /// The largest `ready` sent since the server started, in bytes.
    pub ready_bytes_max: u64,
}

/// The voice part of [`ServerHealth`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceHealth {
    /// Open QUIC connections, in a room or not.
    pub connections: u32,
    pub rooms: u32,
    /// People in voice, over all rooms.
    pub members: u32,
    /// Screen shares running.
    pub shares: u32,
    /// The voice registry lock, taken for every audio packet and video frame.
    pub lock: LockTimes,
}

/// How long a lock was waited for and held, in nanoseconds. Percentiles come from power-of-two
/// buckets, so they are upper bounds: `wait_p50_ns: 128` means half the waits took at most
/// 128 ns. Maxima are exact.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LockTimes {
    /// How many times the lock was taken.
    pub samples: u64,
    pub wait_p50_ns: u64,
    pub wait_p99_ns: u64,
    pub wait_max_ns: u64,
    pub hold_p50_ns: u64,
    pub hold_p99_ns: u64,
    pub hold_max_ns: u64,
}

/// The storage part of [`ServerHealth`], in bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageHealth {
    /// The database file and its write-ahead log.
    pub database_bytes: u64,
    /// Uploaded files.
    pub attachment_bytes: u64,
}

/// Response of register and login. `token` is sent as `Authorization: Bearer <token>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResponse {
    pub token: String,
    pub user: CurrentUser,
}

/// One entry of `GET /auth/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: Id,
    pub device_name: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    /// The session making the request.
    pub current: bool,
    /// What the device said about itself (older servers and sessions: empty).
    #[serde(default)]
    pub device: DeviceDetails,
    /// The address it was last used from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ip: Option<String>,
    /// The name the person gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `PATCH /auth/sessions/{id}`: renames one of my sessions, or (for the current one) updates
/// what its device says about itself. Absent fields stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPatch {
    /// `Some(None)` or an empty name clears it.
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub label: Patch<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceDetails>,
}

/// `POST /users/@me/password`. Revokes all other sessions, unless told to keep them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
    /// `new_password` is the sign-in secret made with these settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kdf: Option<PasswordKdf>,
    /// The key backup with its new password lock, saved together with the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<crate::e2ee::PutKeyBackup>,
    /// The person's password stays the same; only what is sent for it changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_sessions: bool,
}

/// `PATCH /users/@me`. A field set to `null` clears it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateMeRequest {
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Patch<String>,
    /// From an image upload.
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub avatar_id: Patch<Id>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_text: Patch<String>,
    /// The profile banner, from an image upload.
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub banner_id: Patch<Id>,
    /// "About me" (the `bio` feature); a few lines.
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub bio: Patch<String>,
}

/// The largest file an avatar, a profile banner or a server icon may be.
pub const PICTURE_MAX_BYTES: u64 = 10 * 1024 * 1024;

impl UpdateMeRequest {
    pub const DISPLAY_NAME_CHARS: (usize, usize) = (1, 32);
    pub const STATUS_TEXT_CHARS: usize = 128;
    pub const BIO_CHARS: usize = 190;
    pub const BIO_LINES: usize = 6;
}

/// `GET /users/{id}`: the user and the spaces we share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfile {
    #[serde(flatten)]
    pub user: User,
    pub mutual_space_ids: Vec<Id>,
    /// When they were last online (Unix ms), if known. Being idle or invisible does not count,
    /// except for writing in a server or going into a server's voice channel.
    #[serde(default)]
    pub last_online_at: Option<i64>,
    /// Their "About me". Older servers send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
}

/// `PUT /users/@me/notification-settings/{target_id}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationSettingRequest {
    pub level: NotificationLevel,
    /// `None` = not muted, `-1` = forever, otherwise until this Unix ms.
    #[serde(default)]
    pub muted_until: Option<i64>,
}

/// How search results are ordered (`GET /search?sort=`, `search_rank`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchSort {
    /// Newest first; later pages go on with `before`.
    #[default]
    Newest,
    /// Best matches first; later pages go on with `offset`.
    Relevance,
}

/// What a found message must have (`GET /search?has=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchHas {
    /// Any attachment.
    File,
    /// An attached picture.
    Image,
    /// A web link in its text.
    Link,
    /// An attached video (this and the ones below: `search_kinds`).
    Video,
    /// An attached sound: music or a voice message.
    Sound,
    /// A poll.
    Poll,
    /// Pinned in its channel.
    Pinned,
}

impl SearchHas {
    pub const ALL: [SearchHas; 7] = [
        SearchHas::File,
        SearchHas::Image,
        SearchHas::Link,
        SearchHas::Video,
        SearchHas::Sound,
        SearchHas::Poll,
        SearchHas::Pinned,
    ];

    /// What to ask a server from before `search_kinds` for: at least what is meant.
    pub const fn for_older_servers(self) -> Option<Self> {
        match self {
            SearchHas::Video | SearchHas::Sound => Some(SearchHas::File),
            SearchHas::Poll | SearchHas::Pinned => None,
            known => Some(known),
        }
    }

    /// Whether an opened message has it.
    pub fn matches(self, m: &Message) -> bool {
        let attached = |kind: &str| {
            m.attachments
                .iter()
                .any(|a| a.content_type.starts_with(kind))
        };
        match self {
            SearchHas::File => !m.attachments.is_empty(),
            SearchHas::Image => attached("image/"),
            SearchHas::Video => attached("video/"),
            SearchHas::Sound => attached("audio/"),
            SearchHas::Link => m.content.contains("http://") || m.content.contains("https://"),
            SearchHas::Poll => m.poll.is_some(),
            SearchHas::Pinned => m.pinned,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            SearchHas::File => "file",
            SearchHas::Image => "image",
            SearchHas::Link => "link",
            SearchHas::Video => "video",
            SearchHas::Sound => "sound",
            SearchHas::Poll => "poll",
            SearchHas::Pinned => "pinned",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim().to_lowercase();
        Self::ALL
            .into_iter()
            .find(|h| h.as_str() == name || (name == "files" && *h == SearchHas::File))
    }
}

/// `GET /search`. With the `search_filters` feature the words may be left out when a filter is
/// given (`author_id`, `before`, `after` or `has`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Id>,
    /// Only messages newer than this (`search_filters`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Id>,
    /// Only messages with this (`search_filters`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has: Option<SearchHas>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The order (`search_rank`); newest first without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SearchSort>,
    /// Results to skip, for later pages sorted by relevance (`search_rank`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
}

impl SearchQuery {
    /// Whether anything besides the words narrows the search.
    pub fn has_filters(&self) -> bool {
        self.author_id.is_some()
            || self.before.is_some()
            || self.after.is_some()
            || self.has.is_some()
    }
}

/// The answer of `GET /search`: newest first, or best first when asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub messages: Vec<Message>,
    /// All matches the user may see (the page holds at most `limit`).
    pub total: u64,
}

/// `GET /admin/users` entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminUser {
    #[serde(flatten)]
    pub user: User,
    pub disabled: bool,
    pub instance_admin: bool,
    /// Made only with the server's command line; nobody can disable, demote or delete an owner
    /// through the API.
    #[serde(default)]
    pub instance_owner: bool,
    /// When a deleted account goes for good, while it can still be restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletes_at: Option<i64>,
}

/// The query of `DELETE /admin/users/{id}` (instance owners only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminDeleteUserRequest {
    /// Skip the grace period (`InstanceResponse::deletion_grace_days`).
    #[serde(default)]
    pub now: bool,
}

/// `PATCH /admin/users/{id}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminUserPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_admin: Option<bool>,
    /// Lets the account go without a `#1234` tag (`true`), or gives it one again (`false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagless: Option<bool>,
}

/// `POST /users/@me/username`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeUsernameRequest {
    pub username: String,
    pub current_password: String,
}

/// `POST /users/@me/friends`: `handle` is `name#1234`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddFriendRequest {
    pub handle: String,
}

/// `POST /spaces/{id}/invites`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateInviteRequest {
    /// `None` or `0` = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    /// `None` = the instance's default (7 days unless set), `0` = never expires; at most the
    /// instance's maximum (30 days unless set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

impl CreateInviteRequest {
    /// Lifetime used when `expires_in_secs` is absent, unless the instance sets its own.
    pub const DEFAULT_EXPIRES_IN_SECS: u64 = 7 * 24 * 60 * 60;
    /// Longest lifetime other than "never", unless the instance sets its own.
    pub const MAX_EXPIRES_IN_SECS: u64 = 30 * 24 * 60 * 60;
}

/// `POST /spaces`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSpaceRequest {
    pub name: String,
}

/// The largest picture of a server's own emoji: all of a chat's are loaded as they are drawn.
pub const EMOJI_MAX_BYTES: u64 = 512 * 1024;

/// `POST /spaces/{id}/emojis`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateEmojiRequest {
    pub name: String,
    /// An image the caller uploaded.
    pub picture_id: Id,
}

/// `PATCH /spaces/{id}/emojis/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateEmojiRequest {
    pub name: String,
}

/// `PATCH /spaces/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSpaceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Patch<String>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub icon_id: Patch<Id>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub afk: Patch<crate::models::AfkChannel>,
}

/// `POST /spaces/{id}/transfer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferSpaceRequest {
    pub user_id: Id,
}

/// `PATCH /spaces/{id}/members/{uid}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateMemberRequest {
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub nickname: Patch<String>,
    /// The complete new list of explicitly assigned roles (never `@everyone`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_ids: Option<Vec<Id>>,
}

/// `PUT /spaces/{id}/members/{uid}/timeout`: the member may only read for this long; 0 ends it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutRequest {
    pub seconds: u32,
    /// For the audit log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl TimeoutRequest {
    /// 28 days.
    pub const MAX_SECONDS: u32 = 28 * 24 * 60 * 60;
}

/// `PUT /spaces/{id}/bans/{uid}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BanRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Ends the ban by itself after this many hours; none = until lifted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_hours: Option<u32>,
    /// Soft-deletes the user's messages in the space from the last N hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_messages_hours: Option<u32>,
}

impl BanRequest {
    pub const MAX_DELETE_MESSAGES_HOURS: u32 = 168;
}

/// `POST /spaces/{id}/roles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateRoleRequest {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hoist: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentionable: Option<bool>,
    /// Empty when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Permissions>,
}

/// `PATCH /spaces/{id}/roles/{rid}`. The position changes only through `PUT …/roles/order`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRoleRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub color: Patch<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hoist: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentionable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Permissions>,
}

/// One entry of `PUT /spaces/{id}/roles/order`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePosition {
    pub id: Id,
    pub position: i32,
}

/// `POST /spaces/{id}/channels`. Only `text`, `voice` and `category` are allowed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateChannelRequest {
    pub kind: ChannelKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Voice only; `voice.default_bitrate` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u32>,
    /// Voice only; absent or 0 = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_limit: Option<u32>,
    /// Who may do what in it, from the start: a private channel is never open to everyone, not
    /// even for a moment. Needs `MANAGE_ROLES`. They replace what the category says for the same
    /// role. Older servers do not know this: the answer shows whether it was heard.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<crate::models::Override>,
}

/// `PATCH /channels/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateChannelRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub topic: Patch<String>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_id: Patch<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u32>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_limit: Patch<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slowmode_secs: Option<u32>,
}

impl UpdateChannelRequest {
    /// The longest slow mode, unless the instance sets its own.
    pub const MAX_SLOWMODE_SECS: u32 = 6 * 60 * 60;
}

/// One entry of `PUT /spaces/{id}/channels/order`. `parent_id`: absent = unchanged, `null` = top
/// level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelPosition {
    pub id: Id,
    pub position: i32,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_id: Patch<Id>,
}

/// `PUT /channels/{id}/overrides/{role_id}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideRequest {
    pub allow: Permissions,
    pub deny: Permissions,
}

/// `GET /channels/{id}/messages`: at most one of `before`, `after` and `around`. Without any,
/// the newest messages. Results are oldest first ("newest last").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Id>,
    /// The message itself plus messages before and after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub around: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl HistoryQuery {
    /// `limit` with the default applied, clamped to `1..=Pagination::MAX_LIMIT`.
    pub fn limit(&self) -> u32 {
        Pagination {
            limit: self.limit,
            ..Pagination::default()
        }
        .limit()
    }
}

/// `POST /channels/{id}/messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessageRequest {
    /// Raw markup; may be empty only when there are attachments.
    #[serde(default)]
    pub content: String,
    /// Client-generated (a UUID), echoed back to the author's sessions.
    pub nonce: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<Id>,
    /// Own uploads that are not attached to a message yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<Id>,
    /// The encrypted message: `content` must be empty then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2ee: Option<crate::e2ee::Envelope>,
    /// Who an encrypted message mentions, since the server cannot read it to find out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentions: Option<crate::models::Mentions>,
    /// Makes the message a poll; it can't be edited then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll: Option<NewPoll>,
}

/// [`SendMessageRequest::poll`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPoll {
    /// Empty when the message is encrypted: they are inside its envelope then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    pub count: u8,
    #[serde(default)]
    pub multiple: bool,
    /// `None`: until someone ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u32>,
}

impl NewPoll {
    pub const MIN_OPTIONS: usize = 2;
    pub const MAX_OPTIONS: usize = 10;
    pub const MAX_OPTION_CHARS: usize = 100;
    pub const MAX_DURATION_SECS: u32 = 366 * 24 * 60 * 60;
}

/// `POST /channels/{id}/webhooks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWebhookRequest {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedWebhook {
    pub webhook: Webhook,
    /// Whoever has it can post. Only shown now: the server keeps its hash.
    pub token: String,
}

/// `POST /webhooks/{id}/{token}`, from another program.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostWebhookRequest {
    /// `text`, as Slack's webhooks call it, works too.
    #[serde(alias = "text")]
    pub content: String,
    /// Shown instead of the webhook's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// `PUT /channels/{id}/messages/{mid}/poll/votes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteRequest {
    /// All my choices, from 0; empty takes my vote back.
    pub choices: Vec<u8>,
}

impl SendMessageRequest {
    pub const MAX_NONCE_CHARS: usize = 64;
    /// Files a message can carry, unless the instance sets its own
    /// ([`crate::gateway::InstanceLimits::max_files`]).
    pub const MAX_FILES: usize = 10;
    /// Uploads it can link: its files, and the encrypted preview of each.
    pub const MAX_ATTACHMENTS: usize = 2 * Self::MAX_FILES;
}

/// `PATCH /channels/{id}/messages/{mid}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMessageRequest {
    #[serde(default)]
    pub content: String,
    /// The encrypted message: `content` must be empty then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2ee: Option<crate::e2ee::Envelope>,
    /// Who an encrypted message mentions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentions: Option<crate::models::Mentions>,
}

/// `DELETE /channels/{id}/messages/{mid}/attachments/{aid}`: one file taken off a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveAttachmentResponse {
    /// The message as it is now; `None` when nothing was left of it and it was deleted.
    pub message: Option<Message>,
}

/// `POST /channels/{id}/ack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckRequest {
    pub message_id: Id,
}

/// `POST /dms`: one other user reuses (or creates) the 1:1 DM, two or more create a group DM.
/// The caller is implicit; listing them is allowed and ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateDmRequest {
    pub recipient_ids: Vec<Id>,
}

/// `PATCH /users/@me/privacy`: only the fields given change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePrivacyRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_from: Option<DmFrom>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_requests: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_last_online: Option<bool>,
}

/// `POST /voice/join`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceJoinRequest {
    pub channel_id: Id,
    #[serde(default)]
    pub self_mute: bool,
    #[serde(default)]
    pub self_deaf: bool,
}

/// Where to connect for voice: `host:port` over UDP, certificate pinned to `cert_sha256`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuicEndpoint {
    pub host: String,
    pub port: u16,
    /// `"3F:A9:…"`.
    pub cert_sha256: String,
}

/// Answer to `POST /voice/join`: a single-use token for `auth` or `switch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceJoinResponse {
    pub token: String,
    pub expires_in_secs: u64,
    pub quic: QuicEndpoint,
}

/// `PATCH /voice/@me`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceSelfStateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_mute: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_deaf: Option<bool>,
}

/// `PATCH /spaces/{id}/voice-states/{uid}`. `channel_id: null` disconnects the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceStatePatchRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_mute: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_deaf: Option<bool>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel_id: Patch<Id>,
}

/// `POST /channels/{id}/call/ring`. Without `user_ids`, every recipient not in the call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallRingRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_ids: Option<Vec<Id>>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::models::User;

    #[test]
    fn server_health_reads_partial_answers() {
        let health: ServerHealth = serde_json::from_value(json!({
            "uptime_secs": 90,
            "voice": { "rooms": 2, "lock": { "wait_max_ns": 5000 } },
            "something_newer": true
        }))
        .unwrap();
        assert_eq!(health.uptime_secs, 90);
        assert_eq!(health.voice.rooms, 2);
        assert_eq!(health.voice.lock.wait_max_ns, 5000);
        assert_eq!(health.gateway, GatewayHealth::default());
        let back: ServerHealth =
            serde_json::from_value(serde_json::to_value(&health).unwrap()).unwrap();
        assert_eq!(back, health);
    }

    #[test]
    fn register_invite_code_is_optional() {
        let req: RegisterRequest = serde_json::from_value(json!({
            "username": "senko", "password": "hunter22", "device_name": "PC"
        }))
        .unwrap();
        assert_eq!(req.invite_code, None);
        assert!(
            serde_json::to_value(&req)
                .unwrap()
                .get("invite_code")
                .is_none()
        );
    }

    #[test]
    fn auth_response_flattens_the_user() {
        let res = AuthResponse {
            token: "hms_x".into(),
            user: CurrentUser {
                user: User {
                    id: Id(5),
                    username: "senko".into(),
                    discriminator: None,
                    display_name: None,
                    avatar: None,
                    status_text: None,
                    banner: None,
                    bot: None,
                },
                instance_admin: true,
                instance_owner: false,
            },
        };
        let value = serde_json::to_value(&res).unwrap();
        assert_eq!(value["user"]["id"], "5");
        assert_eq!(value["user"]["instance_admin"], true);
        assert_eq!(serde_json::from_value::<AuthResponse>(value).unwrap(), res);
    }

    #[test]
    fn patch_fields_tell_absent_from_null() {
        let req: UpdateSpaceRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(req, UpdateSpaceRequest::default());
        let req: UpdateSpaceRequest =
            serde_json::from_value(json!({ "description": null, "icon_id": "7" })).unwrap();
        assert_eq!(req.description, Some(None));
        assert_eq!(req.icon_id, Some(Some(Id(7))));
        assert_eq!(req.name, None);
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            json!({ "description": null, "icon_id": "7" })
        );
    }

    #[test]
    fn channel_position_parent_is_a_patch() {
        let p: ChannelPosition =
            serde_json::from_value(json!({ "id": "1", "position": 2 })).unwrap();
        assert_eq!(p.parent_id, None);
        let p: ChannelPosition =
            serde_json::from_value(json!({ "id": "1", "position": 2, "parent_id": null })).unwrap();
        assert_eq!(p.parent_id, Some(None));
    }

    #[test]
    fn pagination_limit_is_clamped() {
        assert_eq!(Pagination::default().limit(), 50);
        let page = |limit| Pagination {
            limit: Some(limit),
            ..Pagination::default()
        };
        assert_eq!(page(0).limit(), 1);
        assert_eq!(page(500).limit(), 100);
    }

    #[test]
    fn send_message_defaults() {
        let req: SendMessageRequest = serde_json::from_value(json!({ "nonce": "n1" })).unwrap();
        assert_eq!(req.content, "");
        assert!(req.attachment_ids.is_empty());
        assert_eq!(req.reply_to_id, None);
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            json!({ "content": "", "nonce": "n1" })
        );
        assert!(serde_json::from_value::<SendMessageRequest>(json!({ "content": "hi" })).is_err());
    }

    #[test]
    fn create_invite_defaults() {
        let req: CreateInviteRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(req, CreateInviteRequest::default());
        assert_eq!(serde_json::to_value(&req).unwrap(), json!({}));
    }
}
