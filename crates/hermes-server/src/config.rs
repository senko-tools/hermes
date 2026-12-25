//! Server configuration: `hermes.toml` plus environment overrides (PLAN.md section 9.2).
//!
//! Sources, from lowest to highest priority:
//! 1. built-in defaults ([`Config::default`]),
//! 2. the TOML file (a missing file is not an error, so a container can use env vars only),
//! 3. `SERVER_PORT` as `network.port` (Pterodactyl/Pelican inject it, PLAN.md section 18.5),
//! 4. `HERMES__<SECTION>__<KEY>` environment variables, e.g. `HERMES__NETWORK__PORT=7700`.
//!
//! So `HERMES__NETWORK__PORT` always wins over `SERVER_PORT`, and `SERVER_PORT` wins over the
//! file: the egg's `init` writes `port = 7700` into the file, and the panel's allocation must
//! still apply.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};

use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
pub use hermes_proto::api::{EmailMode, RegistrationMode};
use serde::{Deserialize, Serialize};

/// The commented default `hermes.toml` written by `hermes-server init`.
pub const DEFAULT_TEMPLATE: &str = include_str!("default-config.toml");

/// Prefix of the environment variables that override config keys.
pub const ENV_PREFIX: &str = "HERMES__";

/// Port fallback injected by Pterodactyl/Pelican.
pub const SERVER_PORT_ENV: &str = "SERVER_PORT";

/// Opus accepts bitrates from 6 to 510 kbit/s.
const OPUS_BITRATE_RANGE: std::ops::RangeInclusive<u32> = 6_000..=510_000;

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub instance: InstanceConfig,
    pub network: NetworkConfig,
    pub tls: TlsConfig,
    pub storage: StorageConfig,
    pub registration: RegistrationConfig,
    pub limits: LimitsConfig,
    pub privacy: PrivacyConfig,
    pub accounts: AccountsConfig,
    pub bots: BotsConfig,
    pub voice: VoiceConfig,
    pub log: LogConfig,
    pub updates: UpdatesConfig,
    pub email: EmailConfig,
}

/// Email ([`crate::email`]): off, unless a mail provider's details are filled in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmailConfig {
    pub mode: EmailMode,
    /// The provider's SMTP server.
    #[serde(deserialize_with = "lossy::string")]
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: SmtpSecurity,
    /// Empty: no sign-in.
    #[serde(deserialize_with = "lossy::string")]
    pub smtp_user: String,
    /// The password alone in a file, so it is in no config or log.
    #[serde(deserialize_with = "lossy::path")]
    pub smtp_password_file: PathBuf,
    /// `Name <address>`, or just the address.
    #[serde(deserialize_with = "lossy::string")]
    pub from: String,
    /// PEM certificates of the authorities to trust; empty: the system's.
    #[serde(deserialize_with = "lossy::path")]
    pub ca_file: PathBuf,
}

impl Default for EmailConfig {
    fn default() -> Self {
        EmailConfig {
            mode: EmailMode::Off,
            smtp_host: String::new(),
            smtp_port: 587,
            smtp_security: SmtpSecurity::Starttls,
            smtp_user: String::new(),
            smtp_password_file: PathBuf::new(),
            from: String::new(),
            ca_file: PathBuf::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    /// Encrypted from after the greeting on (port 587).
    #[default]
    Starttls,
    /// Encrypted from the start (port 465).
    Tls,
    /// Not at all: only for a mail server on the same machine.
    None,
}

/// App updates hosted here (`api::updates`). They are signed: a host can hold one back, but not
/// change it, and nothing that is not signed is ever stored.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdatesConfig {
    pub enabled: bool,
    /// Take new releases (`make-update publish`).
    pub accept_uploads: bool,
    /// Base64 Ed25519 keys releases may be signed with; none = the ones built into the server.
    pub public_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InstanceConfig {
    #[serde(deserialize_with = "lossy::string")]
    pub name: String,
    #[serde(deserialize_with = "lossy::string")]
    pub description: String,
    /// Domain or public IP that clients use; needed for correct invite links.
    #[serde(deserialize_with = "lossy::string")]
    pub public_host: String,
    /// 0 = same as `network.port`; see [`Config::public_port`].
    pub public_port: u16,
}

impl Default for InstanceConfig {
    fn default() -> Self {
        Self {
            name: "Hermes".into(),
            description: String::new(),
            public_host: String::new(),
            public_port: 0,
        }
    }
}

/// `network.bind`: one address, or several.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Bind {
    One(IpAddr),
    Several(Vec<IpAddr>),
}

impl Bind {
    /// Every address, without repeats; `::` when the list is empty.
    pub fn addrs(&self) -> Vec<IpAddr> {
        let mut out: Vec<IpAddr> = Vec::new();
        let given = match self {
            Bind::One(ip) => std::slice::from_ref(ip),
            Bind::Several(ips) => ips.as_slice(),
        };
        for ip in given {
            if !out.contains(ip) {
                out.push(*ip);
            }
        }
        if out.is_empty() {
            out.push(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
        }
        out
    }

    /// The first address: what links and the health check use.
    pub fn first(&self) -> IpAddr {
        self.addrs()[0]
    }
}

impl From<IpAddr> for Bind {
    fn from(ip: IpAddr) -> Self {
        Bind::One(ip)
    }
}

impl std::str::FromStr for Bind {
    type Err = std::net::AddrParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse().map(Bind::One)
    }
}

impl fmt::Display for Bind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let addrs: Vec<String> = self.addrs().iter().map(IpAddr::to_string).collect();
        f.write_str(&addrs.join(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// Where to listen: one address or a list (`"::"`, `["0.0.0.0", "::"]`). `"::"` takes IPv4
    /// too (see [`crate::bind`]).
    pub bind: Bind,
    /// TCP (HTTPS/WSS) and UDP (QUIC voice) both use this port.
    pub port: u16,
    pub trusted_proxies: Vec<ProxyRange>,
}

/// A proxy's address, or a whole range of them (`10.0.0.0/8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProxyRange {
    addr: IpAddr,
    bits: u8,
}

impl ProxyRange {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr.to_canonical(), ip.to_canonical()) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.bits)).unwrap_or(0);
                u32::from(a) & mask == u32::from(b) & mask
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.bits))
                    .unwrap_or(0);
                u128::from(a) & mask == u128::from(b) & mask
            }
            _ => false,
        }
    }
}

impl std::str::FromStr for ProxyRange {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (ip, bits) = text
            .split_once('/')
            .map_or((text, None), |(a, b)| (a, Some(b)));
        let addr: IpAddr = ip
            .parse()
            .map_err(|_| format!("`{text}` is not an address or a range"))?;
        let max = if addr.to_canonical().is_ipv4() {
            32
        } else {
            128
        };
        let bits = match bits {
            None => max,
            Some(bits) => bits
                .parse::<u8>()
                .ok()
                .filter(|b| *b <= max)
                .ok_or_else(|| format!("`{text}` has an impossible range"))?,
        };
        Ok(ProxyRange { addr, bits })
    }
}

impl TryFrom<String> for ProxyRange {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl From<ProxyRange> for String {
    fn from(range: ProxyRange) -> String {
        let max = if range.addr.to_canonical().is_ipv4() {
            32
        } else {
            128
        };
        if range.bits == max {
            range.addr.to_string()
        } else {
            format!("{}/{}", range.addr, range.bits)
        }
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            bind: Bind::One(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
            port: 7700,
            trusted_proxies: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TlsConfig {
    pub mode: TlsMode,
    /// Empty = not set.
    #[serde(deserialize_with = "lossy::path")]
    pub cert_file: PathBuf,
    /// Empty = not set.
    #[serde(deserialize_with = "lossy::path")]
    pub key_file: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    #[default]
    SelfSigned,
    Files,
    /// Plain HTTP/WS, only behind a TLS-terminating reverse proxy.
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    #[serde(deserialize_with = "lossy::path")]
    pub data_dir: PathBuf,
    pub max_upload_mb: u32,
    /// 0 = unlimited.
    pub max_total_storage_gb: u32,
    /// What one person's uploads may take up in all. 0 = unlimited.
    pub max_user_storage_mb: u32,
    /// Whether the database (the text of messages) counts towards `max_total_storage_gb`.
    pub limit_includes_messages: bool,
    pub thumbnails: bool,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./data"),
            max_upload_mb: 25,
            max_total_storage_gb: 0,
            max_user_storage_mb: 10240,
            limit_includes_messages: false,
            thumbnails: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RegistrationConfig {
    pub mode: RegistrationMode,
    pub min_password_length: u32,
}

impl Default for RegistrationConfig {
    fn default() -> Self {
        Self {
            mode: RegistrationMode::InviteOnly,
            min_password_length: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// 0 = only instance admins may create spaces.
    pub max_spaces_per_user: u32,
    pub max_message_length: u32,
    pub max_group_dm_size: u32,
    /// Per user per channel.
    pub messages_per_5s: u32,
    /// Per session, REST.
    pub requests_per_second: u32,
    /// Per IP.
    pub login_attempts_per_minute: u32,
    /// Per person and kind of action (edits, reactions, typing and the like). The rarer kinds,
    /// such as calling or changing a password, get a fraction of this.
    pub actions_per_minute: u32,
    /// Open connections in all.
    pub max_connections: u32,
    /// Open connections from one address; 0 = no limit. Trusted proxies have none.
    pub max_connections_per_ip: u32,
    /// A session not used for this long ends; 0 = never.
    pub session_idle_days: u32,
    /// Only this many sessions per person are kept, the most recently used; 0 = no limit.
    pub max_sessions_per_user: u32,
    /// What can be limited without reading messages, even encrypted ones: 0 = no limit.
    pub max_mentions_per_message: u32,
    pub gateway_ops_per_minute: u32,
    /// Gateway sign-ins (identify or resume) per person; one address gets ten times this.
    pub gateway_identifies_per_minute: u32,
    /// REST requests being answered at once, in all; past it new ones get 503 straight away.
    /// Downloads and gateway connections are not counted.
    pub max_inflight_requests: u32,
    /// How long a dropped connection can come back and catch up.
    pub resume_window_secs: u32,
    pub resume_buffer_events: u32,
    /// How long an invite made without a lifetime lasts.
    pub invite_default_days: u32,
    /// The longest lifetime an invite may have, other than "never".
    pub invite_max_days: u32,
    /// Files one message can carry.
    pub max_files_per_message: u32,
    /// Different emoji on one message.
    pub max_reactions_per_message: u32,
    /// The longest slow mode a channel can have.
    pub max_slowmode_minutes: u32,
    /// Pinned messages in one channel.
    pub max_pins_per_channel: u32,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_spaces_per_user: 10,
            max_message_length: 4000,
            max_group_dm_size: 10,
            messages_per_5s: 5,
            requests_per_second: 30,
            login_attempts_per_minute: 5,
            actions_per_minute: 120,
            max_connections: 4096,
            max_connections_per_ip: 128,
            session_idle_days: 60,
            max_sessions_per_user: 64,
            max_mentions_per_message: 20,
            gateway_ops_per_minute: 120,
            gateway_identifies_per_minute: 12,
            max_inflight_requests: 512,
            resume_window_secs: 300,
            resume_buffer_events: 2000,
            invite_default_days: 7,
            invite_max_days: 30,
            max_files_per_message: 10,
            max_reactions_per_message: 20,
            max_slowmode_minutes: 360,
            max_pins_per_channel: 500,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrivacyConfig {
    pub dm_policy: DmPolicy,
    /// Refuse direct messages that are not end-to-end encrypted, so a client from before
    /// encryption gets an error instead of leaking what it sends.
    pub require_dm_encryption: bool,
    /// Refuse messages in server channels that are not end-to-end encrypted.
    pub require_channel_encryption: bool,
    /// Messages older than this are deleted for good; 0 = kept.
    pub message_retention_days: u32,
    /// What is left of deleted messages goes after this long; 0 = kept.
    pub deleted_message_retention_days: u32,
    /// Audit log entries older than this go; 0 = kept.
    pub audit_retention_days: u32,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        PrivacyConfig {
            dm_policy: DmPolicy::default(),
            require_dm_encryption: true,
            require_channel_encryption: true,
            message_retention_days: 0,
            deleted_message_retention_days: 0,
            audit_retention_days: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AccountsConfig {
    /// For how many days a deleted account can still be restored by signing in; 0 = deleted at
    /// once.
    pub deletion_grace_days: u32,
    /// Whether an account deleted by an instance owner loses its messages too.
    pub delete_messages_on_removal: bool,
}

impl Default for AccountsConfig {
    fn default() -> Self {
        AccountsConfig {
            deletion_grace_days: 14,
            delete_messages_on_removal: false,
        }
    }
}

/// Bots (docs/bots.md).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BotsConfig {
    /// Off: none can be made or added. Those there already go on.
    pub enabled: bool,
    pub who_can_create: WhoMakesBots,
    pub max_per_user: u32,
}

impl Default for BotsConfig {
    fn default() -> Self {
        BotsConfig {
            enabled: true,
            who_can_create: WhoMakesBots::Everyone,
            max_per_user: 10,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhoMakesBots {
    #[default]
    Everyone,
    Admins,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DmPolicy {
    #[default]
    SharedSpace,
    Anyone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VoiceConfig {
    pub enabled: bool,
    /// Bits/s, per new voice channel.
    pub default_bitrate: u32,
    pub max_bitrate: u32,
    pub max_users_per_room: u32,
    /// 0 = worked out; see [`Config::voice_port`].
    pub public_port: u16,
}

/// What the examples say where the host's own address belongs. Never a real one.
pub const PLACEHOLDER_HOST: &str = "your-domain.example";

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_bitrate: 64_000,
            max_bitrate: 128_000,
            max_users_per_room: 25,
            public_port: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    /// A level name or a `tracing_subscriber::EnvFilter` string.
    #[serde(deserialize_with = "lossy::string")]
    pub level: String,
    pub format: LogFormat,
    /// What else is shown at startup, on top of `level` (see [`LogTopic`]); the console's
    /// `log <topic> on|off` changes it while the server runs.
    pub topics: Vec<LogTopic>,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".into(),
            format: LogFormat::Pretty,
            topics: vec![LogTopic::Gateway, LogTopic::Voice, LogTopic::Auth],
        }
    }
}

/// A kind of event that can be shown in the log or hidden, whatever `log.level` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogTopic {
    /// Every TCP/TLS connection opened and closed, and handshakes that fail.
    Connections,
    /// Every HTTP request: method, path, status and time.
    Requests,
    /// Gateway sessions starting, resuming and ending.
    Gateway,
    /// Joining and leaving voice channels.
    Voice,
    /// Sign-ins, failed sign-ins, new accounts and sign-outs.
    Auth,
}

impl LogTopic {
    pub const ALL: [LogTopic; 5] = [
        LogTopic::Connections,
        LogTopic::Requests,
        LogTopic::Gateway,
        LogTopic::Voice,
        LogTopic::Auth,
    ];

    /// The name used in the config and the console.
    pub fn name(self) -> &'static str {
        match self {
            LogTopic::Connections => "connections",
            LogTopic::Requests => "requests",
            LogTopic::Gateway => "gateway",
            LogTopic::Voice => "voice",
            LogTopic::Auth => "auth",
        }
    }

    pub fn from_name(name: &str) -> Option<LogTopic> {
        LogTopic::ALL
            .into_iter()
            .find(|t| t.name().eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    #[default]
    Pretty,
    Json,
}

/// A loaded and validated configuration.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub config: Config,
    /// Whether the config file existed (if not, only defaults and env vars were used).
    pub file_found: bool,
    /// Problems that do not stop the server, e.g. an empty `instance.public_host`.
    pub warnings: Vec<String>,
}

/// Every problem found while loading or validating, so they can all be fixed in one go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub errors: Vec<String>,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, error) in self.errors.iter().enumerate() {
            if i > 0 {
                f.write_str("\n")?;
            }
            write!(f, "- {error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

/// Loads the config from `path` (if it exists) and the environment, then validates it.
pub fn load(path: &Path) -> Result<Loaded, ConfigError> {
    let file_found = path.exists();
    let server_port = server_port().map_err(|error| ConfigError {
        errors: vec![error],
    })?;
    let config = figment(path, file_found, server_port)
        .extract::<Config>()
        .map_err(|err| ConfigError {
            errors: err.into_iter().map(|e| explain(&e)).collect(),
        })?;
    let (errors, warnings) = config.check();
    if !errors.is_empty() {
        return Err(ConfigError { errors });
    }
    Ok(Loaded {
        config,
        file_found,
        warnings,
    })
}

/// What figment found wrong, with a guess for a misspelled name.
fn explain(err: &figment::Error) -> String {
    let figment::error::Kind::UnknownField(name, known) = &err.kind else {
        return err.to_string();
    };
    let mut path = err.path.clone();
    if path.last() != Some(name) {
        path.push(name.clone());
    }
    let from = (err.metadata.as_ref())
        .map(|m| match &m.source {
            Some(source) => format!(" in {source}"),
            None => format!(" in the {}", m.name),
        })
        .unwrap_or_default();
    let meant = match hermes_proto::closest::closest(name, known.iter().copied()) {
        Some(near) => format!("; did you mean `{near}`?"),
        None => String::new(),
    };
    format!("there is no setting `{}`{from}{meant}", path.join("."))
}

fn figment(path: &Path, file_found: bool, server_port: Option<u16>) -> Figment {
    let mut figment = Figment::from(Serialized::defaults(Config::default()));
    if file_found {
        // `file_exact`: `Toml::file` would also search parent directories.
        figment = figment.merge(Toml::file_exact(path));
    }
    if let Some(port) = server_port {
        figment = figment.merge(Serialized::default("network.port", port));
    }
    figment.merge(Env::prefixed(ENV_PREFIX).split("__"))
}

/// Reads `SERVER_PORT`; unset or empty means "not given".
fn server_port() -> Result<Option<u16>, String> {
    let Some(value) = std::env::var_os(SERVER_PORT_ENV) else {
        return Ok(None);
    };
    let value = value.to_string_lossy();
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    match value.parse::<u16>() {
        Ok(port) if port != 0 => Ok(Some(port)),
        _ => Err(format!(
            "{SERVER_PORT_ENV} must be a port number between 1 and 65535, got {value:?}"
        )),
    }
}

/// The longest `limits.max_slowmode_minutes` may be (a week): slow mode's memory of who sent
/// what keeps entries this long.
pub const MAX_SLOWMODE_MINUTES_CEILING: u32 = 7 * 24 * 60;

impl Config {
    /// The limits clients are told about (`GET /instance` and READY), the same ones the server
    /// holds them to.
    pub fn instance_limits(&self) -> hermes_proto::gateway::InstanceLimits {
        const DAY: u64 = 24 * 60 * 60;
        let limits = &self.limits;
        hermes_proto::gateway::InstanceLimits {
            max_upload_mb: self.storage.max_upload_mb,
            max_message_length: limits.max_message_length,
            channels_encrypted: self.privacy.require_channel_encryption,
            invite_default_secs: u64::from(limits.invite_default_days) * DAY,
            invite_max_secs: u64::from(limits.invite_max_days) * DAY,
            max_files: limits.max_files_per_message,
            max_reactions: limits.max_reactions_per_message,
            max_slowmode_secs: limits.max_slowmode_minutes.saturating_mul(60),
            max_pins: limits.max_pins_per_channel,
        }
    }

    /// The port clients connect to: `instance.public_port`, or `network.port` when that is 0.
    pub fn public_port(&self) -> u16 {
        match self.instance.public_port {
            0 => self.network.port,
            port => port,
        }
    }

    /// The UDP port clients reach voice at. Behind a web server (`tls.mode = "off"`) only the
    /// web pages come in at `instance.public_port`: nothing forwards voice, so it is the port
    /// Hermes itself listens on.
    pub fn voice_port(&self) -> u16 {
        match (self.voice.public_port, self.tls.mode) {
            (0, TlsMode::Off) => self.network.port,
            (0, _) => self.public_port(),
            (port, _) => port,
        }
    }

    /// Returns `(errors, warnings)`. The server must not start with errors.
    pub fn check(&self) -> (Vec<String>, Vec<String>) {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        let mut at_least_one = |key: &str, value: u32| {
            if value == 0 {
                errors.push(format!("{key} must be at least 1"));
            }
        };
        at_least_one("storage.max_upload_mb", self.storage.max_upload_mb);
        at_least_one(
            "registration.min_password_length",
            self.registration.min_password_length,
        );
        at_least_one("limits.max_message_length", self.limits.max_message_length);
        at_least_one("limits.messages_per_5s", self.limits.messages_per_5s);
        at_least_one(
            "limits.requests_per_second",
            self.limits.requests_per_second,
        );
        at_least_one(
            "limits.login_attempts_per_minute",
            self.limits.login_attempts_per_minute,
        );
        at_least_one(
            "limits.gateway_identifies_per_minute",
            self.limits.gateway_identifies_per_minute,
        );
        at_least_one(
            "limits.max_inflight_requests",
            self.limits.max_inflight_requests,
        );
        at_least_one("voice.max_users_per_room", self.voice.max_users_per_room);
        at_least_one(
            "limits.invite_default_days",
            self.limits.invite_default_days,
        );
        at_least_one("limits.invite_max_days", self.limits.invite_max_days);
        at_least_one(
            "limits.max_files_per_message",
            self.limits.max_files_per_message,
        );
        at_least_one(
            "limits.max_reactions_per_message",
            self.limits.max_reactions_per_message,
        );
        at_least_one(
            "limits.max_pins_per_channel",
            self.limits.max_pins_per_channel,
        );
        if self.limits.invite_default_days > self.limits.invite_max_days {
            errors
                .push("limits.invite_default_days must not be above limits.invite_max_days".into());
        }
        // Past these the numbers stop meaning much and start overflowing.
        if self.limits.invite_max_days > 3650 {
            errors.push("limits.invite_max_days must be at most 3650".into());
        }
        if self.limits.max_files_per_message > 100 {
            errors.push("limits.max_files_per_message must be at most 100".into());
        }
        if self.limits.max_slowmode_minutes > MAX_SLOWMODE_MINUTES_CEILING {
            errors.push("limits.max_slowmode_minutes must be at most 10080 (a week)".into());
        }

        if self.instance.name.trim().is_empty() {
            errors.push("instance.name must not be empty".into());
        }
        if self.instance.public_host.trim().is_empty() {
            warnings.push(
                "instance.public_host is empty: invite links will not work for other people \
                 until it is set to the domain or public IP clients use"
                    .into(),
            );
        }
        if self.instance.public_host.trim() == PLACEHOLDER_HOST {
            errors.push(format!(
                "instance.public_host is still the example `{PLACEHOLDER_HOST}`: set it to the \
                 domain or IP address people reach this server at"
            ));
        }
        if self.network.port == 0 {
            errors.push("network.port must be between 1 and 65535".into());
        }

        let cert_set = !self.tls.cert_file.as_os_str().is_empty();
        let key_set = !self.tls.key_file.as_os_str().is_empty();
        match self.tls.mode {
            TlsMode::Files => {
                if !cert_set {
                    errors.push("tls.cert_file must be set when tls.mode = \"files\"".into());
                }
                if !key_set {
                    errors.push("tls.key_file must be set when tls.mode = \"files\"".into());
                }
            }
            TlsMode::SelfSigned | TlsMode::Off if cert_set || key_set => {
                warnings.push(
                    "tls.cert_file and tls.key_file are ignored unless tls.mode = \"files\"".into(),
                );
            }
            TlsMode::SelfSigned | TlsMode::Off => {}
        }

        if self.storage.data_dir.as_os_str().is_empty() {
            errors.push("storage.data_dir must not be empty".into());
        }
        if self.limits.max_group_dm_size < 2 {
            errors.push("limits.max_group_dm_size must be at least 2".into());
        }

        for (key, value) in [
            ("voice.default_bitrate", self.voice.default_bitrate),
            ("voice.max_bitrate", self.voice.max_bitrate),
        ] {
            if !OPUS_BITRATE_RANGE.contains(&value) {
                errors.push(format!(
                    "{key} must be between {} and {} bits/s, got {value}",
                    OPUS_BITRATE_RANGE.start(),
                    OPUS_BITRATE_RANGE.end()
                ));
            }
        }
        if self.voice.default_bitrate > self.voice.max_bitrate {
            errors.push("voice.default_bitrate must not be greater than voice.max_bitrate".into());
        }

        let email = &self.email;
        if email.mode != EmailMode::Off {
            if email.smtp_host.trim().is_empty() {
                errors.push("email.smtp_host must be set to use email".into());
            }
            if let Err(problem) = crate::email::sender(&email.from) {
                errors.push(format!("email.from {problem}"));
            }
            let here = matches!(email.smtp_host.trim(), "localhost" | "127.0.0.1" | "::1");
            if email.smtp_security == SmtpSecurity::None && !here {
                errors.push(
                    "email.smtp_security = \"none\" is only for a mail server on this machine"
                        .into(),
                );
            }
            if !email.smtp_user.is_empty() && email.smtp_password_file.as_os_str().is_empty() {
                errors.push("email.smtp_password_file must be set with email.smtp_user".into());
            }
        }

        if self.updates.enabled {
            match crate::api::updates::keys(&self.updates.public_keys) {
                Err(bad) => errors.push(format!("updates.public_keys: {bad:?} is not a key")),
                Ok(keys) if keys.is_empty() && self.updates.accept_uploads => errors.push(
                    "updates.public_keys must be set when updates.accept_uploads = true".into(),
                ),
                Ok(_) => {}
            }
        }

        if let Err(err) = tracing_subscriber::EnvFilter::try_new(&self.log.level) {
            errors.push(format!(
                "log.level {:?} is not a valid level or filter: {err}",
                self.log.level
            ));
        }

        (errors, warnings)
    }
}

/// Env var values are parsed like TOML values, so `HERMES__INSTANCE__NAME=1337` arrives as a
/// number. These accept any scalar for string-like fields.
mod lossy {
    use std::fmt;
    use std::path::PathBuf;

    use serde::Deserializer;
    use serde::de::{self, Visitor};

    pub fn string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        deserializer.deserialize_any(LossyString)
    }

    pub fn path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        string(deserializer).map(PathBuf::from)
    }

    struct LossyString;

    impl Visitor<'_> for LossyString {
        type Value = String;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<String, E> {
            Ok(v.to_owned())
        }

        fn visit_string<E: de::Error>(self, v: String) -> Result<String, E> {
            Ok(v)
        }

        fn visit_bool<E: de::Error>(self, v: bool) -> Result<String, E> {
            Ok(v.to_string())
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<String, E> {
            Ok(v.to_string())
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<String, E> {
            Ok(v.to_string())
        }

        fn visit_i128<E: de::Error>(self, v: i128) -> Result<String, E> {
            Ok(v.to_string())
        }

        fn visit_u128<E: de::Error>(self, v: u128) -> Result<String, E> {
            Ok(v.to_string())
        }

        fn visit_f64<E: de::Error>(self, v: f64) -> Result<String, E> {
            Ok(v.to_string())
        }

        fn visit_char<E: de::Error>(self, v: char) -> Result<String, E> {
            Ok(v.to_string())
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::result_large_err,
    reason = "figment::Jail closures must return figment::Result"
)]
mod tests {
    use figment::Jail;

    use super::*;

    const FILE: &str = "hermes.toml";

    /// Runs `f` in a fresh temp dir without inherited `HERMES*` / `SERVER_PORT` variables.
    ///
    /// Other variables stay: the environment is process-wide, and on Windows other tests running
    /// in parallel cannot create sockets while `SystemRoot` is missing (WSA error 10106). So the
    /// environment is only cleared when a config variable is actually set, and everything else
    /// is put back right away; the jail restores all of it afterwards.
    fn jail(f: impl FnOnce(&mut Jail) -> figment::Result<()>) {
        Jail::expect_with(|jail| {
            let is_config = |key: &str| key.starts_with("HERMES") || key == SERVER_PORT_ENV;
            let vars: Vec<(String, String)> = std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect();
            if vars.iter().any(|(key, _)| is_config(key)) {
                jail.clear_env();
                for (key, value) in vars.into_iter().filter(|(key, _)| !is_config(key)) {
                    jail.set_env(key, value);
                }
            }
            f(jail)
        });
    }

    fn load_ok() -> Loaded {
        load(Path::new(FILE)).unwrap_or_else(|err| panic!("config should load:\n{err}"))
    }

    fn load_err() -> Vec<String> {
        load(Path::new(FILE))
            .expect_err("config should fail")
            .errors
    }

    #[test]
    fn template_parses_to_defaults() {
        let parsed: Config = toml::from_str(DEFAULT_TEMPLATE).unwrap();
        assert_eq!(parsed, Config::default());
    }

    #[test]
    fn defaults_match_plan() {
        let c = Config::default();
        assert_eq!(c.instance.name, "Hermes");
        assert_eq!(c.network.bind.to_string(), "::");
        assert_eq!(c.network.port, 7700);
        assert_eq!(c.tls.mode, TlsMode::SelfSigned);
        assert_eq!(c.storage.data_dir, PathBuf::from("./data"));
        assert_eq!(c.registration.mode, RegistrationMode::InviteOnly);
        assert_eq!(c.privacy.dm_policy, DmPolicy::SharedSpace);
        assert_eq!(c.voice.default_bitrate, 64_000);
        assert_eq!(c.log.format, LogFormat::Pretty);
    }

    #[test]
    fn missing_file_uses_defaults() {
        jail(|_| {
            let loaded = load_ok();
            assert!(!loaded.file_found);
            assert_eq!(loaded.config, Config::default());
            assert_eq!(loaded.warnings.len(), 1, "public_host warning");
            Ok(())
        });
    }

    #[test]
    fn file_overrides_defaults() {
        jail(|jail| {
            jail.create_file(
                FILE,
                r#"
                [instance]
                name = "Senko"
                public_host = "hermes.senko.tools"
                [network]
                bind = "::"
                port = 7800
                trusted_proxies = ["10.0.0.1"]
                [tls]
                mode = "off"
                "#,
            )?;
            let loaded = load_ok();
            assert!(loaded.file_found);
            assert!(loaded.warnings.is_empty());
            let c = loaded.config;
            assert_eq!(c.instance.name, "Senko");
            assert_eq!(c.network.bind.to_string(), "::");
            assert_eq!(c.network.port, 7800);
            assert_eq!(c.network.trusted_proxies.len(), 1);
            assert_eq!(c.tls.mode, TlsMode::Off);
            // Untouched sections keep their defaults.
            assert_eq!(c.voice, VoiceConfig::default());
            Ok(())
        });
    }

    #[test]
    fn env_overrides_file() {
        jail(|jail| {
            jail.create_file(FILE, "[network]\nport = 7800\n[tls]\nmode = \"off\"")?;
            jail.set_env("HERMES__NETWORK__PORT", 7900);
            jail.set_env("HERMES__TLS__MODE", "files");
            jail.set_env("HERMES__TLS__CERT_FILE", "/etc/hermes/cert.pem");
            jail.set_env("HERMES__TLS__KEY_FILE", "/etc/hermes/key.pem");
            jail.set_env("HERMES__INSTANCE__PUBLIC_HOST", "hermes.senko.tools");
            jail.set_env("HERMES__REGISTRATION__MODE", "open");
            jail.set_env("HERMES__NETWORK__TRUSTED_PROXIES", r#"["10.0.0.1", "::1"]"#);
            let c = load_ok().config;
            assert_eq!(c.network.port, 7900);
            assert_eq!(c.tls.mode, TlsMode::Files);
            assert_eq!(c.tls.cert_file, PathBuf::from("/etc/hermes/cert.pem"));
            assert_eq!(c.instance.public_host, "hermes.senko.tools");
            assert_eq!(c.registration.mode, RegistrationMode::Open);
            assert_eq!(c.network.trusted_proxies.len(), 2);
            Ok(())
        });
    }

    #[test]
    fn env_only_container() {
        jail(|jail| {
            jail.set_env("HERMES__INSTANCE__NAME", "Container");
            jail.set_env("HERMES__STORAGE__MAX_UPLOAD_MB", 100);
            jail.set_env("HERMES__VOICE__ENABLED", false);
            let loaded = load_ok();
            assert!(!loaded.file_found);
            assert_eq!(loaded.config.instance.name, "Container");
            assert_eq!(loaded.config.storage.max_upload_mb, 100);
            assert!(!loaded.config.voice.enabled);
            Ok(())
        });
    }

    #[test]
    fn env_values_that_look_like_numbers_still_fill_strings() {
        jail(|jail| {
            jail.set_env("HERMES__INSTANCE__NAME", 1337);
            jail.set_env("HERMES__INSTANCE__DESCRIPTION", true);
            jail.set_env("HERMES__INSTANCE__PUBLIC_HOST", "203.0.113.7");
            let c = load_ok().config;
            assert_eq!(c.instance.name, "1337");
            assert_eq!(c.instance.description, "true");
            assert_eq!(c.instance.public_host, "203.0.113.7");
            Ok(())
        });
    }

    #[test]
    fn empty_env_value_clears_a_string() {
        jail(|jail| {
            jail.create_file(FILE, "[instance]\npublic_host = \"example.org\"")?;
            jail.set_env("HERMES__INSTANCE__PUBLIC_HOST", "");
            assert_eq!(load_ok().config.instance.public_host, "");
            Ok(())
        });
    }

    #[test]
    fn server_port_overrides_file() {
        jail(|jail| {
            jail.create_file(FILE, "[network]\nport = 7700")?;
            jail.set_env("SERVER_PORT", 25565);
            assert_eq!(load_ok().config.network.port, 25565);
            Ok(())
        });
    }

    #[test]
    fn hermes_port_wins_over_server_port() {
        jail(|jail| {
            jail.set_env("SERVER_PORT", 25565);
            jail.set_env("HERMES__NETWORK__PORT", 7800);
            assert_eq!(load_ok().config.network.port, 7800);
            Ok(())
        });
    }

    #[test]
    fn invalid_server_port_is_an_error() {
        jail(|jail| {
            jail.set_env("SERVER_PORT", 70000);
            let errors = load_err();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].contains("SERVER_PORT"), "{errors:?}");
            Ok(())
        });
    }

    #[test]
    fn empty_server_port_is_ignored() {
        jail(|jail| {
            jail.set_env("SERVER_PORT", "");
            assert_eq!(load_ok().config.network.port, 7700);
            Ok(())
        });
    }

    #[test]
    fn voice_goes_around_the_web_server() {
        let mut c = Config::default();
        c.instance.public_port = 443;
        assert_eq!(c.voice_port(), 443, "both ports are forwarded alike");
        c.tls.mode = TlsMode::Off;
        assert_eq!(c.voice_port(), 7700, "a web server forwards no voice");
        c.voice.public_port = 9000;
        assert_eq!(c.voice_port(), 9000);
        c.instance.public_host = PLACEHOLDER_HOST.into();
        assert!(c.check().0[0].contains("still the example"));
    }

    #[test]
    fn public_port_falls_back_to_network_port() {
        let mut c = Config::default();
        assert_eq!(c.public_port(), 7700);
        c.instance.public_port = 443;
        assert_eq!(c.public_port(), 443);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        jail(|jail| {
            jail.create_file(FILE, "[network]\nprot = 7800")?;
            let errors = load_err();
            assert!(errors[0].contains("`network.prot`"), "{errors:?}");
            assert!(errors[0].contains("did you mean `port`?"), "{errors:?}");
            Ok(())
        });
        jail(|jail| {
            jail.set_env("HERMES__NETWROK__PORT", 7800);
            let errors = load_err();
            assert!(errors[0].contains("`netwrok`"), "{errors:?}");
            assert!(errors[0].contains("did you mean `network`?"), "{errors:?}");
            Ok(())
        });
    }

    #[test]
    fn bind_takes_one_address_or_a_list() {
        jail(|jail| {
            jail.create_file(FILE, "[network]\nbind = [\"0.0.0.0\", \"::\", \"0.0.0.0\"]")?;
            let bind = load_ok().config.network.bind;
            assert_eq!(bind.addrs().len(), 2, "repeats are dropped");
            assert_eq!(bind.to_string(), "0.0.0.0, ::");
            assert_eq!(bind.first().to_string(), "0.0.0.0");
            jail.create_file(FILE, "[network]\nbind = \"127.0.0.1\"")?;
            assert_eq!(load_ok().config.network.bind.to_string(), "127.0.0.1");
            jail.create_file(FILE, "[network]\nbind = []")?;
            assert_eq!(load_ok().config.network.bind.to_string(), "::");
            Ok(())
        });
    }

    #[test]
    fn bad_types_are_rejected() {
        jail(|jail| {
            jail.create_file(
                FILE,
                "[network]\nbind = \"localhost\"\n[tls]\nmode = \"letsencrypt\"",
            )?;
            let errors = load_err();
            assert!(!errors.is_empty());
            Ok(())
        });
    }

    #[test]
    fn syntax_errors_are_reported() {
        jail(|jail| {
            jail.create_file(FILE, "[network\nport = 1")?;
            assert!(!load_err().is_empty());
            Ok(())
        });
    }

    #[test]
    fn all_validation_errors_are_collected() {
        jail(|jail| {
            jail.create_file(
                FILE,
                r#"
                [instance]
                name = " "
                [network]
                port = 0
                [tls]
                mode = "files"
                [storage]
                data_dir = ""
                max_upload_mb = 0
                [registration]
                min_password_length = 0
                [limits]
                max_message_length = 0
                max_group_dm_size = 1
                messages_per_5s = 0
                requests_per_second = 0
                login_attempts_per_minute = 0
                [voice]
                default_bitrate = 600000
                max_bitrate = 1000
                max_users_per_room = 0
                [log]
                level = "info,=error"
                "#,
            )?;
            let errors = load_err();
            for key in [
                "instance.name",
                "network.port",
                "tls.cert_file",
                "tls.key_file",
                "storage.data_dir",
                "storage.max_upload_mb",
                "registration.min_password_length",
                "limits.max_message_length",
                "limits.max_group_dm_size",
                "limits.messages_per_5s",
                "limits.requests_per_second",
                "limits.login_attempts_per_minute",
                "voice.default_bitrate must be between",
                "voice.max_bitrate must be between",
                "voice.default_bitrate must not be greater",
                "voice.max_users_per_room",
                "log.level",
            ] {
                assert!(
                    errors.iter().any(|e| e.contains(key)),
                    "no error for {key}: {errors:#?}"
                );
            }
            assert_eq!(errors.len(), 17, "{errors:#?}");
            Ok(())
        });
    }

    #[test]
    fn tls_files_with_paths_is_valid() {
        jail(|jail| {
            jail.create_file(
                FILE,
                "[tls]\nmode = \"files\"\ncert_file = \"c.pem\"\nkey_file = \"k.pem\"",
            )?;
            assert_eq!(load_ok().config.tls.mode, TlsMode::Files);
            Ok(())
        });
    }

    #[test]
    fn unused_tls_paths_warn() {
        jail(|jail| {
            jail.create_file(FILE, "[tls]\ncert_file = \"c.pem\"")?;
            let warnings = load_ok().warnings;
            assert!(
                warnings.iter().any(|w| w.contains("ignored")),
                "{warnings:?}"
            );
            Ok(())
        });
    }

    #[test]
    fn effective_config_round_trips_through_toml() {
        let mut c = Config::default();
        c.network.trusted_proxies = vec!["10.0.0.1".parse().unwrap()];
        let text = toml::to_string_pretty(&c).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), c);
    }
}
