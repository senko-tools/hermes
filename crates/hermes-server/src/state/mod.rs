//! In-memory state cache (PLAN.md sections 4 and 9.4).
//!
//! All spaces, channels, roles, members, overrides, (lightweight) users, presences and voice
//! states live here, so permission checks never hit the database. Messages are not cached.
//! Lock rule: never hold the cache lock across an `.await`.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use axum::http::HeaderMap;
use hermes_proto::bots::{BotCommand, BotRead, BotReadEvent, GRANTABLE, Hears};
use hermes_proto::gateway::{ServerEvent, SpaceSnapshot};
use hermes_proto::id::Id;
use hermes_proto::models::{
    Channel, ChannelKind, CurrentUser, CustomEmoji, Member, Message, MessageKind, Presence,
    PresenceStatus, PrivacySettings, Relationship, RelationshipKind, Role, Space, SpacePreview,
    Status, Thread, User, VoiceState,
};
use hermes_proto::permissions::{self, Permissions};

use crate::config::{Config, ProxyRange};
use crate::db::Db;
use crate::db::bots::BotReadsRow;
use crate::db::state::Snapshot;
use crate::files::Files;
use crate::gateway::bus::{Audience, Gateway};
use crate::messages::Slowmode;
use crate::ratelimit::KeyedLimiter;
use crate::snowflake::Snowflake;
use crate::tls::Fingerprint;

/// Everything the request handlers share.
#[derive(Debug)]
pub struct AppState {
    /// The config file's, as the server started with.
    file_config: Config,
    /// What counts: the file's, with what admins changed in the app ([`crate::live_config`]).
    config: RwLock<Arc<Config>>,
    pub db: Db,
    pub ids: Snowflake,
    pub cache: RwLock<Cache>,
    /// Held by handlers that read the cache, write the database and then update the cache, so
    /// two such changes cannot interleave and leave the cache different from the database.
    /// Never take it while holding the cache lock.
    pub writes: tokio::sync::Mutex<()>,
    pub slowmode: Slowmode,
    /// `limits.messages_per_5s`, keyed by `(channel_id, user_id)`.
    pub message_limiter: KeyedLimiter<(Id, Id)>,
    /// Posts by webhook.
    pub webhook_limiter: KeyedLimiter<Id>,
    pub bot_calls: crate::api::bots::OpenCalls,
    /// Mails by address.
    pub mail_limiter: KeyedLimiter<String>,
    /// What the last test mail that went out was sent with ([`crate::email::is_tested`]).
    pub email_tested: std::sync::Mutex<Option<String>>,
    /// `limits.actions_per_minute`.
    pub action_limiter: KeyedLimiter<(Id, crate::ratelimit::Action)>,
    /// `limits.gateway_identifies_per_minute`, per person and per address.
    pub sign_in_limiter: KeyedLimiter<crate::ratelimit::SignInKey>,
    /// Sessions already looked up, so most requests do not ask the database who they are.
    pub sessions: crate::auth::SessionCache,
    /// Guesses at one account's password, wherever they come from.
    pub account_limiter: KeyedLimiter<String>,
    /// Who may register: the config, unless an admin changed it while the server runs.
    registration: std::sync::RwLock<crate::config::RegistrationMode>,
    /// Uploaded files on disk.
    pub files: Files,
    /// Who has been visibly online since when.
    pub last_online: crate::gateway::last_online::LastOnline,
    /// Gateway sessions and the EventBus.
    pub gateway: Gateway,
    /// Voice rooms, join tokens and the QUIC endpoint's address.
    pub voice: crate::voice::Voice,
    /// Device links waiting between one account's devices (`api::key_recovery`).
    pub key_links: crate::api::key_recovery::KeyLinks,
    /// Fingerprint of the self-signed HTTPS certificate, for invite links. Set by the caller of
    /// [`load`](Self::load) once TLS is set up.
    pub fingerprint: Option<Fingerprint>,
    /// When the state was loaded: the server's uptime starts here.
    pub started: std::time::Instant,
}

impl AppState {
    /// Opens the database in `storage.data_dir`, applies migrations and loads the cache.
    pub async fn load(config: Config) -> Result<Self, sqlx::Error> {
        let db = Db::open(&config.storage.data_dir).await?;
        let cache = load_from_db(&db).await?;
        let registration = crate::db::state::registration_override(&db.read)
            .await?
            .unwrap_or(config.registration.mode);
        let used = crate::db::attachments::total_size(&db.read).await?;
        let files = Files::open(&config.storage.data_dir, used)?;
        let voice = crate::voice::Voice::new(config.voice.enabled);
        let config_limits = config.limits.clone();
        let email_tested = crate::email::load_tested(&db.read).await?;
        let stored = crate::db::state::config_overrides(&db.read).await?;
        let live = crate::live_config::at_start(&config, stored);
        Ok(Self {
            file_config: config,
            config: RwLock::new(Arc::new(live)),
            db,
            ids: Snowflake::new(),
            cache: RwLock::new(cache),
            writes: tokio::sync::Mutex::new(()),
            slowmode: Slowmode::default(),
            message_limiter: KeyedLimiter::default(),
            webhook_limiter: KeyedLimiter::default(),
            bot_calls: Default::default(),
            mail_limiter: KeyedLimiter::default(),
            email_tested: std::sync::Mutex::new(email_tested),
            action_limiter: KeyedLimiter::default(),
            sign_in_limiter: KeyedLimiter::default(),
            sessions: Default::default(),
            account_limiter: KeyedLimiter::default(),
            registration: std::sync::RwLock::new(registration),
            files,
            last_online: Default::default(),
            gateway: Gateway::new(crate::gateway::bus::Timings {
                resume_window: std::time::Duration::from_secs(u64::from(
                    config_limits.resume_window_secs,
                )),
                resume_buffer: config_limits.resume_buffer_events as usize,
                ..Default::default()
            }),
            voice,
            key_links: Default::default(),
            fingerprint: None,
            started: std::time::Instant::now(),
        })
    }

    /// The config as it is now. Ask again after waiting for something: an admin can change it.
    pub fn config(&self) -> Arc<Config> {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn file_config(&self) -> &Config {
        &self.file_config
    }

    pub fn set_config(&self, config: Config) {
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(config);
    }

    /// For setting the server up, before it is shared.
    pub fn config_mut(&mut self) -> &mut Config {
        Arc::make_mut(self.config.get_mut().unwrap_or_else(|e| e.into_inner()))
    }

    /// Publishes a dispatch event to `audience`, resolved with the cache as it is now. Call it
    /// after the change is in the cache, and never while holding the cache lock.
    pub fn publish(&self, event: ServerEvent, audience: Audience) {
        self.publish_inner(&event, &audience, None);
    }

    /// [`publish`](Self::publish) to everyone in `audience` except `user_id`.
    pub fn publish_except(&self, event: ServerEvent, audience: Audience, user_id: Id) {
        self.publish_inner(&event, &audience, Some(user_id));
    }

    fn publish_inner(&self, event: &ServerEvent, audience: &Audience, except: Option<Id>) {
        let users = {
            let cache = self.cache();
            let mut users = audience.resolve(&cache, &self.gateway);
            if !cache.bots.is_empty() && !for_bots(&cache, event) {
                users.retain(|user| !cache.bots.contains_key(user));
            }
            users
        };
        self.gateway.send(&users, except, event);
        if matches!(audience, Audience::Channel(_)) {
            self.tell_readers(event);
        }
    }

    /// Passes what was written or deleted on to the bots that read the channel.
    fn tell_readers(&self, event: &ServerEvent) {
        match event {
            ServerEvent::MessageCreate(message) => {
                self.tell_readers_of(message.channel_id, Some(message), |message, permissions| {
                    Some(BotRead::Written {
                        message: Box::new(message?),
                        permissions,
                    })
                });
            }
            ServerEvent::MessageDelete { id, channel_id } => {
                self.tell_readers_deleted(*channel_id, vec![*id]);
            }
            ServerEvent::MessageDeleteBulk { ids, channel_id } => {
                self.tell_readers_deleted(*channel_id, ids.clone());
            }
            _ => {}
        }
    }

    fn tell_readers_deleted(&self, channel_id: Id, messages: Vec<Id>) {
        self.tell_readers_of(channel_id, None, |_, _| {
            Some(BotRead::Deleted {
                channel_id,
                messages,
            })
        });
    }

    /// The author changed what it says. Said by the edit itself: other changes to a message, like
    /// a pin, are the same event for people.
    pub fn tell_readers_edited(&self, message: &Message) {
        self.tell_readers_of(message.channel_id, Some(message), |message, permissions| {
            Some(BotRead::Edited {
                message: Box::new(message?),
                permissions,
            })
        });
    }

    fn tell_readers_of(
        &self,
        channel: Id,
        message: Option<&Message>,
        what: impl FnOnce(Option<Message>, Permissions) -> Option<BotRead>,
    ) {
        // Two bots would never stop answering each other.
        if message
            .is_some_and(|m| m.author.bot.is_some() || m.webhook || m.kind != MessageKind::Default)
        {
            return;
        }
        let (event, bots) = {
            let cache = self.cache();
            if cache.bot_reads.is_empty() {
                return;
            }
            let Some(ruling) = cache.ruling_channel(channel) else {
                return;
            };
            let bots = cache.readers(ruling.id);
            let (false, Some(space_id)) = (bots.is_empty(), ruling.space_id) else {
                return;
            };
            let permissions = message.map_or(Permissions::empty(), |m| {
                cache.channel_permissions(channel, m.author.id)
            });
            let Some(what) = what(message.map(for_a_bot), permissions) else {
                return;
            };
            let event = BotReadEvent {
                space_id,
                keys_of: ruling.id,
                what,
            };
            (ServerEvent::BotRead(Box::new(event)), bots)
        };
        self.gateway.send(&bots, None, &event);
    }

    /// Read access to the cache. A poisoned lock is still used: every write is a short,
    /// self-contained update, so the data stays consistent.
    pub fn cache(&self) -> RwLockReadGuard<'_, Cache> {
        self.cache.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cache_mut(&self) -> RwLockWriteGuard<'_, Cache> {
        self.cache.write().unwrap_or_else(|e| e.into_inner())
    }

    /// After REST sessions are deleted from the database: their tokens stop working at once and
    /// their gateway connections are closed (4011).
    pub fn revoke_sessions(&self, session_ids: &[Id]) {
        self.sessions.forget(session_ids);
        self.gateway.revoke(session_ids);
    }

    pub fn registration_mode(&self) -> crate::config::RegistrationMode {
        *self
            .registration
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_registration_mode(&self, mode: crate::config::RegistrationMode) {
        *self
            .registration
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
    }

    /// The client's IP; see [`client_ip`].
    pub fn client_ip(&self, peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
        client_ip(&self.config().network.trusted_proxies, peer, headers)
    }
}

/// The client's IP: the TCP peer, or, when the peer is one of `trusted` (proxies), the last
/// `X-Forwarded-For` entry that is not a trusted proxy. IPv4-mapped IPv6 addresses
/// (`::ffff:a.b.c.d`, seen on dual-stack sockets) are converted to plain IPv4.
pub fn client_ip(trusted: &[ProxyRange], peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|t| t.contains(*ip));
    let mut ip = peer.ip().to_canonical();
    if !is_trusted(&ip) {
        return ip;
    }
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .collect::<Vec<_>>();
    for entry in forwarded.iter().rev() {
        let Ok(hop) = entry.trim().parse::<IpAddr>() else {
            break;
        };
        ip = hop.to_canonical();
        if !is_trusted(&ip) {
            break;
        }
    }
    ip
}

pub async fn load_from_db(db: &Db) -> Result<Cache, sqlx::Error> {
    Ok(Cache::from_snapshot(
        crate::db::state::load(&db.read).await?,
    ))
}

/// Members included in a [`SpaceSnapshot`]; larger spaces lazy-load the rest via REST.
pub const SNAPSHOT_MEMBER_CAP: usize = 1000;

/// A friend request or friendship between two people.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedRelationship {
    pub requester: Id,
    pub created_at: i64,
    pub accepted_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedUser {
    /// For an account waiting to be deleted, what others see ([`deactivated`]), not the real
    /// profile, which stays in the database until the account is restored or purged.
    pub user: User,
    pub instance_admin: bool,
    /// Owners count as admins too (see [`Cache::is_instance_admin`]).
    pub instance_owner: bool,
    pub disabled: bool,
    /// Deleted and waiting out the grace period (Unix milliseconds of the request). Such an
    /// account keeps its rows but is left out of spaces, friends and blocks in the cache.
    pub deletion_requested_at: Option<i64>,
    pub privacy: PrivacySettings,
}

/// What an account waiting to be deleted shows as: its name stays reserved, its profile goes.
pub fn deactivated(user: &mut User) {
    user.display_name = Some("Deactivated account".to_owned());
    user.avatar = None;
    user.banner = None;
    user.status_text = None;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceState {
    pub space: Space,
    /// Sorted by position, then ID; includes `@everyone`.
    pub roles: Vec<Role>,
    pub members: HashMap<Id, MemberState>,
    /// Its own emoji, by name.
    pub emojis: Vec<CustomEmoji>,
    /// Reports nobody dealt with yet, with the channel each is about.
    pub reports: HashMap<Id, Id>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberState {
    pub nickname: Option<String>,
    /// Explicitly assigned roles, sorted; `@everyone` is implicit.
    pub role_ids: Vec<Id>,
    pub joined_at: i64,
    /// Until when they may only read (Unix milliseconds).
    pub timeout_until: Option<i64>,
    /// Muted or deafened by a moderator, in voice or not.
    pub voice_mute: bool,
    pub voice_deaf: bool,
}

/// Which channels belong to something, so that nothing has to look through all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Belong(HashMap<Id, HashSet<Id>>);

impl Belong {
    fn put(&mut self, to: Id, channel: Id) {
        self.0.entry(to).or_default().insert(channel);
    }

    fn take(&mut self, to: Id, channel: Id) {
        if let Some(there) = self.0.get_mut(&to) {
            there.remove(&channel);
            if there.is_empty() {
                self.0.remove(&to);
            }
        }
    }

    fn of(&self, to: Id) -> impl Iterator<Item = Id> + '_ {
        self.0.get(&to).into_iter().flatten().copied()
    }
}

/// What a bot hears of. Anything else would tell every bot in a server who is in it and when they
/// are there. Messages reach only those who may read them, so a bot gets its direct messages.
///
/// What is written in a channel it reads comes as a [`BotReadEvent`], without what others wrote
/// before.
fn for_bots(cache: &Cache, event: &ServerEvent) -> bool {
    let private =
        |channel: &Id| (cache.channels.get(channel)).is_some_and(|c| c.channel.kind.is_private());
    match event {
        ServerEvent::MessageCreate(m) | ServerEvent::MessageUpdate(m) => private(&m.channel_id),
        ServerEvent::MessageDelete { channel_id, .. } => private(channel_id),
        _ => matches!(
            event,
            ServerEvent::DmCreate(_)
                | ServerEvent::DmUpdate(_)
                | ServerEvent::DmDelete { .. }
                | ServerEvent::DevicesUpdate { .. }
                | ServerEvent::BotUpdate {}
                | ServerEvent::BotCall(_)
                | ServerEvent::BotEvent(_)
        ),
    }
}

/// A message without what it brings of others, which a bot may not have been let to read.
pub fn for_a_bot(message: &Message) -> Message {
    let mut message = message.clone();
    message.reply_to = None;
    message.reactions.clear();
    message.thread = None;
    message.nonce = None;
    message
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotState {
    pub owner: Id,
    /// Others may add it to their servers.
    pub public: bool,
    pub commands: Vec<BotCommand>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceBotState {
    pub added_by: Id,
    pub permissions: Permissions,
    pub hears: Hears,
}

/// What a member in a timeout cannot do.
const TIMED_OUT_LOSES: Permissions = Permissions::SEND_MESSAGES
    .union(Permissions::ADD_REACTIONS)
    .union(Permissions::SPEAK)
    .union(Permissions::STREAM);

/// `ready` has the threads written in within this time, at most this many of a server.
const RECENT_THREAD_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const RECENT_THREADS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelState {
    /// `overrides` is filled; `recipients` is always empty because users are cached once, in
    /// [`Cache::users`]. Use `recipient_ids`.
    pub channel: Channel,
    /// DM and group DM recipients, sorted.
    pub recipient_ids: Vec<Id>,
    /// Recipients who closed the DM, sorted: it is not listed for them until it reopens.
    pub closed: Vec<Id>,
    /// Recipients for whom the DM is a message request they have not accepted, sorted.
    pub requests: Vec<Id>,
    /// How many messages it has; only kept for threads.
    pub messages: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cache {
    pub users: HashMap<Id, CachedUser>,
    pub spaces: HashMap<Id, SpaceState>,
    /// Added, removed and given recipients only through the methods, which keep the lists below.
    pub channels: HashMap<Id, ChannelState>,
    /// By space, without threads.
    in_space: Belong,
    /// By channel.
    threads_in: Belong,
    /// By recipient, closed ones too.
    dms_with: Belong,
    /// Runtime only, keyed by user. Users without an entry are offline.
    pub presences: HashMap<Id, PresenceStatus>,
    /// Runtime only, keyed by user (one voice room per user).
    pub voice_states: HashMap<Id, VoiceState>,
    /// Friends and friend requests, under both people.
    pub relationships: HashMap<Id, HashMap<Id, CachedRelationship>>,
    /// Who each person has blocked.
    pub blocks: HashMap<Id, HashSet<Id>>,
    pub bots: HashMap<Id, BotState>,
    /// By space and bot.
    pub space_bots: HashMap<(Id, Id), SpaceBotState>,
    /// By channel and bot. Whether it still holds: [`Cache::bot_may_read`].
    pub bot_reads: HashMap<(Id, Id), BotReadsRow>,
}

impl CachedUser {
    pub fn current_user(&self) -> CurrentUser {
        CurrentUser {
            user: self.user.clone(),
            instance_admin: self.instance_admin || self.instance_owner,
            instance_owner: self.instance_owner,
        }
    }

    /// Neither disabled nor waiting to be deleted.
    pub fn active(&self) -> bool {
        !self.disabled && self.deletion_requested_at.is_none()
    }
}

impl SpaceState {
    /// A new space's state: `@everyone` must be in `roles`; members are added separately.
    pub fn new(space: Space, mut roles: Vec<Role>) -> Self {
        roles.sort_by_key(|r| (r.position, r.id));
        SpaceState {
            space,
            roles,
            members: HashMap::new(),
            emojis: Vec::new(),
            reports: HashMap::new(),
        }
    }

    pub fn role(&self, role_id: Id) -> Option<&Role> {
        self.roles.iter().find(|r| r.id == role_id)
    }

    /// Restores the sort order of `roles` after positions changed.
    pub fn sort_roles(&mut self) {
        self.roles.sort_by_key(|r| (r.position, r.id));
    }
}

impl Cache {
    /// Builds the cache from loaded rows. Rows that point at missing parents are skipped
    /// (foreign keys make that impossible in a healthy database).
    pub fn from_snapshot(mut s: Snapshot) -> Self {
        // Accounts waiting to be deleted keep their rows, but are in no space and have no
        // friends or blocks until they are restored.
        let pending: HashSet<Id> = s
            .users
            .iter()
            .filter(|r| r.deletion_requested_at.is_some())
            .map(|r| r.user.id)
            .collect();
        if !pending.is_empty() {
            s.relationships
                .retain(|r| !pending.contains(&r.user_low) && !pending.contains(&r.user_high));
            s.blocks
                .retain(|(a, b)| !pending.contains(a) && !pending.contains(b));
            s.members.retain(|m| !pending.contains(&m.user_id));
        }
        let mut cache = Cache {
            users: s
                .users
                .into_iter()
                .map(|r| {
                    let mut user = CachedUser {
                        user: r.user,
                        instance_admin: r.instance_admin,
                        instance_owner: r.instance_owner,
                        disabled: r.disabled,
                        deletion_requested_at: r.deletion_requested_at,
                        privacy: r.privacy,
                    };
                    if user.deletion_requested_at.is_some() {
                        deactivated(&mut user.user);
                    }
                    (user.user.id, user)
                })
                .collect(),
            ..Cache::default()
        };
        for r in s.relationships {
            cache.insert_relationship(
                r.user_low,
                r.user_high,
                CachedRelationship {
                    requester: r.requester,
                    created_at: r.created_at,
                    accepted_at: r.accepted_at,
                },
            );
        }

        for space in s.spaces {
            let state = SpaceState {
                space,
                roles: Vec::new(),
                members: HashMap::new(),
                emojis: Vec::new(),
                reports: HashMap::new(),
            };
            cache.spaces.insert(state.space.id, state);
        }
        for (space, afk) in s.afk {
            if let Some(space) = cache.spaces.get_mut(&space) {
                space.space.afk = Some(afk);
            }
        }
        for (space, report, channel) in s.reports {
            if let Some(space) = cache.spaces.get_mut(&space) {
                space.reports.insert(report, channel);
            }
        }
        for (user, blocked) in s.blocks {
            cache.blocks.entry(user).or_default().insert(blocked);
        }
        for (space, emoji) in s.emojis {
            if let Some(space) = cache.spaces.get_mut(&space) {
                space.emojis.push(emoji);
            }
        }
        for bot in s.bots {
            if let Some(user) = cache.users.get_mut(&bot.id) {
                user.user.bot = Some(bot.owner);
            }
            let state = BotState {
                owner: bot.owner,
                public: bot.public,
                commands: bot.commands,
                created_at: bot.created_at,
            };
            cache.bots.insert(bot.id, state);
        }
        for row in &s.space_bots {
            cache.insert_space_bot(row);
        }
        for row in s.bot_reads {
            cache.bot_reads.insert((row.channel_id, row.bot_id), row);
        }
        for role in s.roles {
            if let Some(space) = cache.spaces.get_mut(&role.space_id) {
                space.roles.push(role);
            }
        }
        for m in s.members {
            if let Some(space) = cache.spaces.get_mut(&m.space_id) {
                let member = MemberState {
                    nickname: m.nickname,
                    role_ids: Vec::new(),
                    joined_at: m.joined_at,
                    timeout_until: m.timeout_until,
                    voice_mute: m.voice_mute,
                    voice_deaf: m.voice_deaf,
                };
                space.members.insert(m.user_id, member);
            }
        }
        for mr in s.member_roles {
            if let Some(member) = cache
                .spaces
                .get_mut(&mr.space_id)
                .and_then(|space| space.members.get_mut(&mr.user_id))
            {
                member.role_ids.push(mr.role_id);
            }
        }
        for space in cache.spaces.values_mut() {
            space.roles.sort_by_key(|r| (r.position, r.id));
            for member in space.members.values_mut() {
                member.role_ids.sort();
            }
        }

        for channel in s.channels {
            let state = ChannelState {
                channel,
                recipient_ids: Vec::new(),
                closed: Vec::new(),
                requests: Vec::new(),
                messages: 0,
            };
            cache.channels.insert(state.channel.id, state);
        }
        for (channel_id, messages) in s.thread_messages {
            if let Some(state) = cache.channels.get_mut(&channel_id) {
                state.messages = messages;
            }
        }
        for (channel_id, o) in s.overrides {
            if let Some(state) = cache.channels.get_mut(&channel_id) {
                state.channel.overrides.push(o);
            }
        }
        for r in s.dm_recipients {
            if let Some(state) = cache.channels.get_mut(&r.channel_id) {
                state.recipient_ids.push(r.user_id);
                if r.closed {
                    state.closed.push(r.user_id);
                }
                if r.request {
                    state.requests.push(r.user_id);
                }
            }
        }
        for state in cache.channels.values_mut() {
            state.channel.overrides.sort_by_key(|o| o.role_id);
            state.recipient_ids.sort();
            state.closed.sort();
            state.requests.sort();
        }
        let ids: Vec<Id> = cache.channels.keys().copied().collect();
        for id in ids {
            cache.list_channel(id);
        }

        cache
    }

    fn list_channel(&mut self, id: Id) {
        let Some(state) = self.channels.get(&id) else {
            return;
        };
        let channel = &state.channel;
        if channel.kind == ChannelKind::Thread {
            if let Some(parent) = channel.parent_id {
                self.threads_in.put(parent, id);
            }
        } else if let Some(space) = channel.space_id {
            self.in_space.put(space, id);
        }
        for &user in &state.recipient_ids {
            self.dms_with.put(user, id);
        }
    }

    /// Takes out a channel, and the threads in it.
    pub fn remove_channel(&mut self, id: Id) {
        let threads: Vec<Id> = self.threads_in.of(id).collect();
        for id in threads.into_iter().chain([id]) {
            let Some(state) = self.channels.remove(&id) else {
                continue;
            };
            if let Some(parent) = state.channel.parent_id {
                self.threads_in.take(parent, id);
            }
            if let Some(space) = state.channel.space_id {
                self.in_space.take(space, id);
                if let Some(space) = self.spaces.get_mut(&space) {
                    space.space.afk = space.space.afk.filter(|afk| afk.channel_id != id);
                }
            }
            for user in state.recipient_ids {
                self.dms_with.take(user, id);
            }
        }
    }

    pub fn add_recipient(&mut self, channel: Id, user: Id, request: bool) {
        let Some(c) = self.channels.get_mut(&channel) else {
            return;
        };
        if let Err(at) = c.recipient_ids.binary_search(&user) {
            c.recipient_ids.insert(at, user);
        }
        if request && let Err(at) = c.requests.binary_search(&user) {
            c.requests.insert(at, user);
        }
        self.dms_with.put(user, channel);
    }

    pub fn remove_recipient(&mut self, channel: Id, user: Id) {
        if let Some(c) = self.channels.get_mut(&channel) {
            for list in [&mut c.recipient_ids, &mut c.closed, &mut c.requests] {
                list.retain(|&id| id != user);
            }
        }
        self.dms_with.take(user, channel);
    }

    pub fn insert_user(&mut self, user: CachedUser) {
        self.users.insert(user.user.id, user);
    }

    pub fn insert_space(&mut self, space: SpaceState) {
        self.spaces.insert(space.space.id, space);
    }

    /// Adds a space or DM channel. `channel.recipients` is ignored (see [`ChannelState`]).
    pub fn insert_channel(&mut self, mut channel: Channel, mut recipient_ids: Vec<Id>) {
        channel.recipients.clear();
        channel.overrides.sort_by_key(|o| o.role_id);
        recipient_ids.sort();
        let id = channel.id;
        self.channels.insert(
            id,
            ChannelState {
                channel,
                recipient_ids,
                closed: Vec::new(),
                requests: Vec::new(),
                messages: 0,
            },
        );
        self.list_channel(id);
    }

    /// Adds a member without roles. Does nothing if the space is not cached.
    pub fn insert_member(&mut self, space_id: Id, user_id: Id, joined_at: i64) {
        if let Some(space) = self.spaces.get_mut(&space_id) {
            space.members.insert(
                user_id,
                MemberState {
                    nickname: None,
                    role_ids: Vec::new(),
                    joined_at,
                    timeout_until: None,
                    voice_mute: false,
                    voice_deaf: false,
                },
            );
        }
    }

    /// Removes a space, its channels and its bots' places in it.
    pub fn remove_space(&mut self, space_id: Id) {
        self.spaces.remove(&space_id);
        let channels: Vec<Id> = self.in_space.of(space_id).collect();
        for id in channels {
            self.remove_channel(id);
        }
        self.space_bots.retain(|(space, _), _| *space != space_id);
        self.bot_reads.retain(|_, r| r.space_id != space_id);
    }

    pub fn remove_member(&mut self, space_id: Id, user_id: Id) {
        if let Some(space) = self.spaces.get_mut(&space_id) {
            space.members.remove(&user_id);
        }
        if self.space_bots.remove(&(space_id, user_id)).is_some() {
            self.bot_reads
                .retain(|_, r| r.bot_id != user_id || r.space_id != space_id);
        }
    }

    /// Whether a bot reads a channel: somebody let it, who still manages the server and sees the
    /// channel.
    pub fn bot_may_read(&self, channel: Id, bot: Id) -> bool {
        let Some(there) = self.bot_reads.get(&(channel, bot)) else {
            return false;
        };
        let by = there.allowed_by;
        self.space_bots.contains_key(&(there.space_id, bot))
            && self.bot_active(bot)
            && !self.bots.contains_key(&by)
            && self
                .space_permissions(there.space_id, by)
                .contains(Permissions::MANAGE_SPACE)
            && self
                .channel_permissions(channel, by)
                .contains(Permissions::VIEW_CHANNEL)
    }

    /// The bots that read a channel.
    pub fn readers(&self, channel: Id) -> HashSet<Id> {
        (self.bot_reads.keys())
            .filter(|(c, bot)| *c == channel && self.bot_may_read(channel, *bot))
            .map(|(_, bot)| *bot)
            .collect()
    }

    /// The channels a bot reads in a space.
    pub fn read_by(&self, space: Id, bot: Id) -> Vec<Id> {
        let mut found: Vec<Id> = (self.bot_reads.values())
            .filter(|r| r.space_id == space && r.bot_id == bot)
            .map(|r| r.channel_id)
            .filter(|channel| self.bot_may_read(*channel, bot))
            .collect();
        found.sort();
        found
    }

    pub fn insert_space_bot(&mut self, row: &crate::db::bots::SpaceBotRow) {
        self.space_bots.insert(
            (row.space_id, row.bot_id),
            SpaceBotState {
                added_by: row.added_by,
                permissions: row.permissions,
                hears: row.hears,
            },
        );
    }

    /// The bots of a space that are told of this, as long as whoever added them could see it.
    pub fn bots_hearing(&self, space_id: Id, moderation: bool) -> Vec<Id> {
        (self.space_bots.iter())
            .filter(|((space, bot), there)| {
                let member = (self.spaces.get(space))
                    .is_some_and(|s| s.members.contains_key(&there.added_by));
                *space == space_id
                    && self.bot_active(*bot)
                    && member
                    && if moderation {
                        there.hears.moderation
                            && self
                                .space_permissions(*space, there.added_by)
                                .contains(Permissions::VIEW_AUDIT_LOG)
                    } else {
                        there.hears.joins
                    }
            })
            .map(|((_, bot), _)| *bot)
            .collect()
    }

    /// The bots in a space.
    pub fn bots_of(&self, space_id: Id) -> Vec<Id> {
        (self.space_bots.keys())
            .filter(|(space, _)| *space == space_id)
            .map(|(_, bot)| *bot)
            .collect()
    }

    /// Whether a bot is in use: its owner's account has to be, too.
    pub fn bot_active(&self, bot: Id) -> bool {
        let active = |id| self.users.get(&id).is_some_and(CachedUser::active);
        active(bot) && self.bots.get(&bot).is_some_and(|b| active(b.owner))
    }

    pub fn may_add_bot(&self, bot: Id, user_id: Id) -> bool {
        self.bot_active(bot)
            && (self.bots.get(&bot)).is_some_and(|b| b.public || b.owner == user_id)
    }

    /// What a bot may do in a space: what it was allowed, as far as whoever allowed it still
    /// may themselves.
    pub fn bot_space_rights(&self, space_id: Id, bot: Id) -> Permissions {
        self.held_to(space_id, bot, |by| self.space_permissions(space_id, by))
    }

    /// The same in one channel, or a thread in it. It says nothing about reading: see
    /// [`Self::channel_permissions`].
    pub fn bot_rights(&self, channel_id: Id, bot: Id) -> Permissions {
        let space = (self.channels.get(&channel_id)).and_then(|c| c.channel.space_id);
        let Some(space_id) = space else {
            return Permissions::empty();
        };
        self.held_to(space_id, bot, |by| {
            let theirs = self.channel_permissions(channel_id, by);
            if theirs.contains(Permissions::VIEW_CHANNEL) {
                theirs
            } else {
                Permissions::empty()
            }
        })
    }

    fn held_to(&self, space: Id, bot: Id, theirs: impl Fn(Id) -> Permissions) -> Permissions {
        let Some(there) = self.space_bots.get(&(space, bot)) else {
            return Permissions::empty();
        };
        let timed_out = (self.spaces.get(&space))
            .and_then(|s| s.members.get(&bot))
            .and_then(|m| m.timeout_until)
            .is_some_and(|until| until > crate::time::now_ms());
        if !self.bot_active(bot) || timed_out {
            return Permissions::empty();
        }
        there.permissions & theirs(there.added_by) & GRANTABLE
    }

    /// Whether people can use `bot` in this channel.
    pub fn bot_is_in(&self, channel_id: Id, bot: Id) -> bool {
        (self.channels.get(&channel_id))
            .and_then(|c| c.channel.space_id)
            .is_some_and(|space| self.space_bots.contains_key(&(space, bot)))
    }

    /// The channels of a space without its threads, in no particular order.
    pub fn space_channels(&self, space_id: Id) -> impl Iterator<Item = &Channel> {
        self.in_space
            .of(space_id)
            .filter_map(|id| Some(&self.channels.get(&id)?.channel))
    }

    pub fn thread(&self, id: Id) -> Option<Thread> {
        let state = self.channels.get(&id)?;
        (state.channel.kind == ChannelKind::Thread).then(|| Thread {
            channel: state.channel.clone(),
            messages: state.messages,
        })
    }

    /// The threads in a channel, in no particular order.
    pub fn threads_of(&self, channel_id: Id) -> impl Iterator<Item = Thread> + '_ {
        self.threads_in
            .of(channel_id)
            .filter_map(|id| self.thread(id))
    }

    /// The channel whose permissions, slow mode and keys count for `id`: a thread's parent.
    pub fn ruling_channel(&self, id: Id) -> Option<&Channel> {
        let channel = &self.channels.get(&id)?.channel;
        if channel.kind != ChannelKind::Thread {
            return Some(channel);
        }
        Some(&self.channels.get(&channel.parent_id?)?.channel)
    }

    pub fn is_member(&self, space_id: Id, user_id: Id) -> bool {
        self.spaces
            .get(&space_id)
            .is_some_and(|s| s.members.contains_key(&user_id))
    }

    pub fn space_preview(&self, space_id: Id) -> Option<SpacePreview> {
        let state = self.spaces.get(&space_id)?;
        Some(SpacePreview {
            id: space_id,
            name: state.space.name.clone(),
            icon: state.space.icon.clone(),
            member_count: u32::try_from(state.members.len()).unwrap_or(u32::MAX),
        })
    }

    /// Everything `user_id` sees of a space, as in `ready` (PLAN.md section 11.3): channels they
    /// can view, sorted by position; at most [`SNAPSHOT_MEMBER_CAP`] members, oldest first.
    pub fn space_snapshot(&self, space_id: Id, user_id: Id) -> Option<SpaceSnapshot> {
        let state = self.spaces.get(&space_id)?;
        let mut channels: Vec<Channel> = self
            .space_channels(space_id)
            .filter(|c| {
                self.channel_permissions(c.id, user_id)
                    .contains(Permissions::VIEW_CHANNEL)
            })
            .cloned()
            .collect();
        channels.sort_by_key(|c| (c.position, c.id));
        let threads = self.recent_threads(&channels);
        let mut member_ids: Vec<(i64, Id)> = state
            .members
            .iter()
            .map(|(id, m)| (m.joined_at, *id))
            .collect();
        member_ids.sort();
        let members = member_ids
            .into_iter()
            .take(SNAPSHOT_MEMBER_CAP)
            .filter_map(|(_, id)| self.member(space_id, id))
            .collect();
        // Who sits in a channel they do not see is not for them.
        let visible: HashSet<Id> = channels.iter().map(|c| c.id).collect();
        let voice_states = self
            .voice_states
            .values()
            .filter(|v| visible.contains(&v.channel_id))
            .copied()
            .collect();
        Some(SpaceSnapshot {
            space: state.space.clone(),
            roles: state.roles.clone(),
            channels,
            members,
            voice_states,
            emojis: state.emojis.clone(),
            threads,
            open_reports: self.open_reports(space_id, user_id),
        })
    }

    /// How many reports of a server wait for `user_id`: 0 for those who don't moderate it.
    pub fn open_reports(&self, space_id: Id, user_id: Id) -> u32 {
        let may = Permissions::MANAGE_MESSAGES;
        let Some(space) = self.spaces.get(&space_id).filter(|s| !s.reports.is_empty()) else {
            return 0;
        };
        if !self.space_permissions(space_id, user_id).contains(may) {
            return 0;
        }
        let theirs = |channel: &&Id| self.report_is_for(**channel, user_id);
        space.reports.values().filter(theirs).count() as u32
    }

    /// A report quotes what was written, so it is for those who may read there. The channel may
    /// be gone by now: its reports are for every moderator, as nobody could deal with them
    /// otherwise.
    pub fn report_is_for(&self, channel: Id, moderator: Id) -> bool {
        !self.channels.contains_key(&channel)
            || self
                .channel_permissions(channel, moderator)
                .contains(Permissions::VIEW_CHANNEL)
    }

    /// The threads of these channels someone wrote in lately, the latest first.
    pub fn recent_threads(&self, channels: &[Channel]) -> Vec<Thread> {
        let since = u64::try_from(crate::time::now_ms() - RECENT_THREAD_MS).unwrap_or(0);
        let mut recent: Vec<&ChannelState> = channels
            .iter()
            .flat_map(|c| self.threads_in.of(c.id))
            .filter_map(|id| self.channels.get(&id))
            .filter(|c| {
                let last = c.channel.last_message_id;
                last.is_some_and(|last| last.timestamp_ms() >= since)
            })
            .collect();
        recent.sort_by_key(|c| std::cmp::Reverse(c.channel.last_message_id));
        recent
            .into_iter()
            .take(RECENT_THREADS)
            .filter_map(|c| self.thread(c.channel.id))
            .collect()
    }

    /// A server's own emoji and the server it is from.
    pub fn emoji(&self, id: Id) -> Option<(Id, &CustomEmoji)> {
        self.spaces.iter().find_map(|(space, state)| {
            let emoji = state.emojis.iter().find(|e| e.id == id)?;
            Some((*space, emoji))
        })
    }

    /// The wire `Member` of `user_id` in `space_id`, if they are a member.
    /// Whether `by` has blocked `who`.
    pub fn blocked(&self, by: Id, who: Id) -> bool {
        self.blocks.get(&by).is_some_and(|list| list.contains(&who))
    }

    pub fn is_instance_admin(&self, user_id: Id) -> bool {
        self.users
            .get(&user_id)
            .is_some_and(|u| u.instance_admin || u.instance_owner)
    }

    pub fn is_instance_owner(&self, user_id: Id) -> bool {
        self.users.get(&user_id).is_some_and(|u| u.instance_owner)
    }

    /// Whether `user_id` was deleted and waits out the grace period.
    pub fn pending_deletion(&self, user_id: Id) -> bool {
        self.users
            .get(&user_id)
            .is_some_and(|u| u.deletion_requested_at.is_some())
    }

    pub fn member(&self, space_id: Id, user_id: Id) -> Option<Member> {
        let member = self.spaces.get(&space_id)?.members.get(&user_id)?;
        Some(Member {
            space_id,
            user: self.users.get(&user_id)?.user.clone(),
            nickname: member.nickname.clone(),
            role_ids: member.role_ids.clone(),
            joined_at: member.joined_at,
            timeout_until: member.timeout_until,
        })
    }

    /// Users who get a channel's events: DM recipients (except those who ignored it as a
    /// message request), or space members with `VIEW_CHANNEL`.
    pub fn channel_viewers(&self, channel_id: Id) -> HashSet<Id> {
        self.channel_viewers_among(channel_id, |members| members.collect())
    }

    /// [`channel_viewers`](Self::channel_viewers), checking permissions only for the space
    /// members `narrow` keeps (for example those online).
    pub fn channel_viewers_among(
        &self,
        channel_id: Id,
        narrow: impl FnOnce(&mut dyn Iterator<Item = Id>) -> Vec<Id>,
    ) -> HashSet<Id> {
        let Some(state) = self.channels.get(&channel_id) else {
            return HashSet::new();
        };
        let Some(space_id) = state.channel.space_id else {
            let ignored = |id: &Id| {
                state.closed.binary_search(id).is_ok() && state.requests.binary_search(id).is_ok()
            };
            return state
                .recipient_ids
                .iter()
                .copied()
                .filter(|id| !ignored(id))
                .collect();
        };
        let Some(space) = self.spaces.get(&space_id) else {
            return HashSet::new();
        };
        narrow(&mut space.members.keys().copied())
            .into_iter()
            .filter(|&user_id| {
                self.channel_permissions(channel_id, user_id)
                    .contains(Permissions::VIEW_CHANNEL)
            })
            .collect()
    }

    /// The wire form of a DM or group DM, with `recipients` filled in (everyone, sorted by ID).
    pub fn dm_channel(&self, channel_id: Id) -> Option<Channel> {
        let state = self
            .channels
            .get(&channel_id)
            .filter(|c| c.channel.kind.is_private())?;
        let mut channel = state.channel.clone();
        channel.recipients = state
            .recipient_ids
            .iter()
            .filter_map(|id| self.users.get(id).map(|u| u.user.clone()))
            .collect();
        Some(channel)
    }

    /// [`Cache::dm_channel`] as `viewer` sees it: `request` is set when it is a message request
    /// for them.
    pub fn dm_for(&self, channel_id: Id, viewer: Id) -> Option<Channel> {
        let mut channel = self.dm_channel(channel_id)?;
        channel.request = self.channels[&channel_id]
            .requests
            .binary_search(&viewer)
            .is_ok();
        Some(channel)
    }

    /// The DMs and group DMs `user_id` is a recipient of, in no particular order.
    pub fn dm_ids(&self, user_id: Id) -> impl Iterator<Item = Id> + '_ {
        self.dms_with.of(user_id)
    }

    /// The DMs `user_id` lists: [`Cache::dm_ids`] without the ones they closed.
    pub fn open_dm_ids(&self, user_id: Id) -> impl Iterator<Item = Id> + '_ {
        self.dm_ids(user_id)
            .filter(move |id| self.channels[id].closed.binary_search(&user_id).is_err())
    }

    /// Whether two users are members of at least one common space.
    pub fn insert_relationship(&mut self, a: Id, b: Id, relationship: CachedRelationship) {
        self.relationships
            .entry(a)
            .or_default()
            .insert(b, relationship);
        self.relationships
            .entry(b)
            .or_default()
            .insert(a, relationship);
    }

    pub fn accept_relationship(&mut self, a: Id, b: Id, now: i64) {
        for (me, other) in [(a, b), (b, a)] {
            if let Some(r) = self
                .relationships
                .get_mut(&me)
                .and_then(|list| list.get_mut(&other))
            {
                r.accepted_at = Some(now);
            }
        }
    }

    pub fn remove_relationship(&mut self, a: Id, b: Id) {
        for (me, other) in [(a, b), (b, a)] {
            if let Some(list) = self.relationships.get_mut(&me) {
                list.remove(&other);
            }
        }
    }

    pub fn are_friends(&self, a: Id, b: Id) -> bool {
        self.relationships
            .get(&a)
            .and_then(|list| list.get(&b))
            .is_some_and(|r| r.accepted_at.is_some())
    }

    /// How `other` stands to `me`.
    pub fn relationship(&self, me: Id, other: Id) -> Option<Relationship> {
        let r = self.relationships.get(&me)?.get(&other)?;
        let user = self.users.get(&other)?.user.clone();
        let (kind, since) = match r.accepted_at {
            Some(at) => (RelationshipKind::Friend, at),
            None if r.requester == me => (RelationshipKind::Outgoing, r.created_at),
            None => (RelationshipKind::Incoming, r.created_at),
        };
        Some(Relationship { user, kind, since })
    }

    /// Everyone in `me`'s friend list and requests, by name.
    pub fn relationships_of(&self, me: Id) -> Vec<Relationship> {
        let mut all: Vec<Relationship> = self
            .relationships
            .get(&me)
            .into_iter()
            .flat_map(|list| list.keys())
            .filter_map(|other| self.relationship(me, *other))
            .collect();
        all.sort_by(|a, b| a.user.username.cmp(&b.user.username));
        all
    }

    /// Whether an account other than `except` has this name and tag.
    pub fn handle_taken(&self, name: &str, tag: Option<&str>, except: Id) -> bool {
        self.users.values().any(|u| {
            u.user.id != except && u.user.username == name && u.user.discriminator.as_deref() == tag
        })
    }

    /// A random tag nobody called `name` has; `None` when all 9999 are taken.
    pub fn free_tag(&self, name: &str) -> Option<String> {
        let used: HashSet<&str> = self
            .users
            .values()
            .filter(|u| u.user.username == name)
            .filter_map(|u| u.user.discriminator.as_deref())
            .collect();
        let start = rand::random_range(0..9999u16);
        (0..9999u16)
            .map(|i| format!("{:04}", (start + i) % 9999 + 1))
            .find(|tag| !used.contains(tag.as_str()))
    }

    /// Who hears about `user_id`'s profile changes: the presence audience and everyone in their
    /// friend requests.
    pub fn profile_audience(&self, user_id: Id) -> HashSet<Id> {
        let mut users = self.presence_audience(user_id);
        if let Some(list) = self.relationships.get(&user_id) {
            users.extend(list.keys().copied());
        }
        users
    }

    /// Whether `viewer` may see `target`'s profile: `profile_audience(viewer)` contains
    /// `target`, worked out without building that set.
    pub fn can_see_profile(&self, viewer: Id, target: Id) -> bool {
        viewer == target
            || self
                .relationships
                .get(&viewer)
                .is_some_and(|list| list.contains_key(&target))
            || self.shares_space(viewer, target)
            // A message request shares nothing until it is accepted, in either direction.
            || self.dm_ids(viewer).any(|dm| {
                let c = &self.channels[&dm];
                c.requests.binary_search(&viewer).is_err()
                    && c.requests.binary_search(&target).is_err()
                    && c.recipient_ids.contains(&target)
            })
    }

    pub fn shares_space(&self, a: Id, b: Id) -> bool {
        self.spaces
            .values()
            .any(|s| s.members.contains_key(&a) && s.members.contains_key(&b))
    }

    /// Users who see `user_id`'s presence: everyone sharing a space or a DM with them, their
    /// friends, and themselves.
    pub fn presence_audience(&self, user_id: Id) -> HashSet<Id> {
        let mut users = HashSet::from([user_id]);
        if let Some(list) = self.relationships.get(&user_id) {
            users.extend(
                list.iter()
                    .filter(|(_, r)| r.accepted_at.is_some())
                    .map(|(id, _)| *id),
            );
        }
        for space in self.spaces.values() {
            if space.members.contains_key(&user_id) {
                users.extend(space.members.keys().copied());
            }
        }
        // A message request shares no presence until it is accepted, in either direction.
        for dm in self.dm_ids(user_id) {
            let c = &self.channels[&dm];
            if c.requests.binary_search(&user_id).is_ok() {
                continue;
            }
            users.extend(
                c.recipient_ids
                    .iter()
                    .copied()
                    .filter(|id| c.requests.binary_search(id).is_err()),
            );
        }
        users
    }

    /// What other users see of `user_id`'s presence.
    pub fn presence(&self, user_id: Id) -> Presence {
        Presence {
            user_id,
            status: self
                .presences
                .get(&user_id)
                .map_or(Status::Offline, |p| p.visible_status()),
        }
    }

    /// A user's space-level permissions; empty if they are not a member.
    pub fn space_permissions(&self, space_id: Id, user_id: Id) -> Permissions {
        if self.bots.contains_key(&user_id) {
            return self.bot_space_rights(space_id, user_id);
        }
        let Some(space) = self.spaces.get(&space_id) else {
            return Permissions::empty();
        };
        let Some(member) = space.members.get(&user_id) else {
            return Permissions::empty();
        };
        permissions::compute_for(&space.space, &space.roles, user_id, &member.role_ids, None)
    }

    /// A user's permissions in a channel; empty if they cannot see it.
    pub fn channel_permissions(&self, channel_id: Id, user_id: Id) -> Permissions {
        let Some(state) = self.channels.get(&channel_id) else {
            return Permissions::empty();
        };
        let Some(channel) = self.ruling_channel(channel_id) else {
            return Permissions::empty();
        };
        let Some(space_id) = channel.space_id else {
            return if state.recipient_ids.binary_search(&user_id).is_ok() {
                Permissions::DM_RECIPIENT
            } else {
                Permissions::empty()
            };
        };
        // A bot reads no channel of a server unless somebody let it. Everything that hands out
        // messages, files, keys or events asks here; what a bot may do is `bot_rights`.
        if self.bots.contains_key(&user_id) {
            return if self.bot_may_read(channel.id, user_id) {
                Permissions::VIEW_CHANNEL
            } else {
                Permissions::empty()
            };
        }
        let Some(space) = self.spaces.get(&space_id) else {
            return Permissions::empty();
        };
        let Some(member) = space.members.get(&user_id) else {
            return Permissions::empty();
        };
        let perms = permissions::compute_for(
            &space.space,
            &space.roles,
            user_id,
            &member.role_ids,
            Some(channel),
        );
        // Owners and administrators cannot be silenced.
        if member
            .timeout_until
            .is_some_and(|until| until > crate::time::now_ms())
            && !perms.contains(Permissions::ADMINISTRATOR)
        {
            perms - TIMED_OUT_LOSES
        } else {
            perms
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::TempDir;

    const OWNER: Id = Id(1);
    const ALICE: Id = Id(2);
    const BOB: Id = Id(3);
    const SPACE: Id = Id(10);
    const MOD_ROLE: Id = Id(11);
    const GENERAL: Id = Id(20);
    const SECRET: Id = Id(21);
    const VOICE: Id = Id(22);
    const DM: Id = Id(30);

    async fn fixture(db: &Db) {
        let everyone = Permissions::DEFAULT_EVERYONE.bits() as i64;
        let manage = Permissions::MANAGE_MESSAGES.bits() as i64;
        let view = Permissions::VIEW_CHANNEL.bits() as i64;
        let statements = [
            "INSERT INTO users (id, username, password_hash, instance_admin, created_at)
             VALUES (1, 'owner', 'x', 1, 0)"
                .to_owned(),
            "INSERT INTO users (id, username, display_name, password_hash, created_at)
             VALUES (2, 'alice', 'Alice', 'x', 0)"
                .to_owned(),
            "INSERT INTO attachments (id, uploader_id, filename, content_type, size, sha256, created_at)
             VALUES (5, 2, 'cat.png', 'image/png', 3, x'00', 0)"
                .to_owned(),
            "UPDATE users SET avatar_id = 5 WHERE id = 2".to_owned(),
            "INSERT INTO users (id, username, password_hash, disabled, created_at)
             VALUES (3, 'bob', 'x', 1, 0)"
                .to_owned(),
            "INSERT INTO spaces (id, name, owner_id, created_at) VALUES (10, 'Senko', 1, 0)".to_owned(),
            format!(
                "INSERT INTO roles (id, space_id, name, position, permissions)
                 VALUES (10, 10, '@everyone', 0, {everyone})"
            ),
            format!(
                "INSERT INTO roles (id, space_id, name, color, hoist, position, permissions)
                 VALUES (11, 10, 'mod', 16711680, 1, 1, {manage})"
            ),
            "INSERT INTO space_members (space_id, user_id, joined_at) VALUES (10, 1, 100)".to_owned(),
            "INSERT INTO space_members (space_id, user_id, nickname, joined_at) VALUES (10, 2, 'ali', 200)"
                .to_owned(),
            "INSERT INTO member_roles (space_id, user_id, role_id) VALUES (10, 2, 11)".to_owned(),
            "INSERT INTO channels (id, space_id, kind, name, position, created_at)
             VALUES (20, 10, 'text', 'general', 0, 0)"
                .to_owned(),
            "INSERT INTO channels (id, space_id, kind, name, position, created_at)
             VALUES (21, 10, 'text', 'secret', 1, 0)"
                .to_owned(),
            "INSERT INTO channels (id, space_id, kind, name, bitrate, user_limit, created_at)
             VALUES (22, 10, 'voice', 'General', 64000, 0, 0)"
                .to_owned(),
            format!("INSERT INTO channel_overrides (channel_id, role_id, deny) VALUES (21, 10, {view})"),
            format!("INSERT INTO channel_overrides (channel_id, role_id, allow) VALUES (21, 11, {view})"),
            "INSERT INTO channels (id, kind, created_at) VALUES (30, 'dm', 0)".to_owned(),
            "INSERT INTO dm_recipients (channel_id, user_id) VALUES (30, 3)".to_owned(),
            "INSERT INTO dm_recipients (channel_id, user_id) VALUES (30, 2)".to_owned(),
        ];
        for sql in statements {
            // Test fixtures built from constants only.
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&db.write)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn empty_database_loads_empty_cache() {
        let dir = TempDir::new("cache-empty");
        let db = Db::open(dir.path()).await.unwrap();
        assert_eq!(load_from_db(&db).await.unwrap(), Cache::default());
        db.close().await;
    }

    #[tokio::test]
    async fn loads_every_table() {
        let dir = TempDir::new("cache-load");
        let db = Db::open(dir.path()).await.unwrap();
        fixture(&db).await;
        let cache = load_from_db(&db).await.unwrap();

        assert_eq!(cache.users.len(), 3);
        assert!(cache.users[&OWNER].instance_admin);
        assert!(cache.users[&BOB].disabled);
        let alice = &cache.users[&ALICE].user;
        assert_eq!(alice.name(), "Alice");
        assert_eq!(alice.avatar.as_ref().unwrap().filename, "cat.png");

        let space = &cache.spaces[&SPACE];
        assert_eq!(space.space.name, "Senko");
        assert_eq!(space.space.owner_id, OWNER);
        let role_ids: Vec<_> = space.roles.iter().map(|r| r.id).collect();
        assert_eq!(role_ids, [SPACE, MOD_ROLE]);
        assert!(space.roles[0].is_everyone());
        assert_eq!(space.roles[1].color, Some(0xFF0000));
        assert!(space.roles[1].hoist);
        assert_eq!(space.members.len(), 2);
        assert_eq!(space.members[&ALICE].role_ids, [MOD_ROLE]);
        assert_eq!(space.members[&ALICE].nickname.as_deref(), Some("ali"));

        let member = cache.member(SPACE, ALICE).unwrap();
        assert_eq!(member.user.username, "alice");
        assert_eq!(member.joined_at, 200);
        assert!(cache.member(SPACE, BOB).is_none());

        assert_eq!(cache.channels.len(), 4);
        assert_eq!(cache.channels[&SECRET].channel.overrides.len(), 2);
        let voice = &cache.channels[&VOICE].channel;
        assert_eq!(
            (voice.kind, voice.bitrate),
            (hermes_proto::models::ChannelKind::Voice, Some(64_000))
        );
        assert_eq!(cache.channels[&DM].recipient_ids, [ALICE, BOB]);
        assert!(cache.channels[&DM].channel.space_id.is_none());
        assert!(cache.presences.is_empty() && cache.voice_states.is_empty());
        db.close().await;
    }

    #[tokio::test]
    async fn permissions_come_from_the_cache() {
        let dir = TempDir::new("cache-perms");
        let db = Db::open(dir.path()).await.unwrap();
        fixture(&db).await;
        let cache = load_from_db(&db).await.unwrap();
        db.close().await;

        // Owner has everything, everywhere.
        assert_eq!(cache.space_permissions(SPACE, OWNER), Permissions::all());
        // Alice: @everyone + mod.
        let alice = cache.space_permissions(SPACE, ALICE);
        assert!(alice.contains(Permissions::DEFAULT_EVERYONE | Permissions::MANAGE_MESSAGES));
        assert!(!alice.contains(Permissions::ADMINISTRATOR));
        // The secret channel denies VIEW_CHANNEL to @everyone and allows it to mod.
        assert!(
            cache
                .channel_permissions(GENERAL, ALICE)
                .contains(Permissions::VIEW_CHANNEL)
        );
        assert!(
            cache
                .channel_permissions(SECRET, ALICE)
                .contains(Permissions::VIEW_CHANNEL)
        );
        // Matches compute() on the wire models.
        let space = &cache.spaces[&SPACE];
        let member = cache.member(SPACE, ALICE).unwrap();
        assert_eq!(
            cache.channel_permissions(SECRET, ALICE),
            permissions::compute(
                &space.space,
                &space.roles,
                &member,
                Some(&cache.channels[&SECRET].channel)
            )
        );
        // Non-members get nothing.
        assert!(cache.space_permissions(SPACE, BOB).is_empty());
        assert!(cache.channel_permissions(GENERAL, BOB).is_empty());
        // DMs: recipients only.
        assert_eq!(
            cache.channel_permissions(DM, BOB),
            Permissions::DM_RECIPIENT
        );
        assert!(cache.channel_permissions(DM, OWNER).is_empty());
        assert!(cache.channel_permissions(Id(999), ALICE).is_empty());
    }

    #[tokio::test]
    async fn permission_checks_match_compute_on_full_members() {
        let dir = TempDir::new("cache-perm-member");
        let db = Db::open(dir.path()).await.unwrap();
        fixture(&db).await;
        let cache = load_from_db(&db).await.unwrap();
        db.close().await;

        let space = &cache.spaces[&SPACE];
        for user_id in [OWNER, ALICE, BOB, Id(999)] {
            let full = cache.member(SPACE, user_id);
            let expected = |channel: Option<&Channel>| {
                full.as_ref().map_or(Permissions::empty(), |m| {
                    permissions::compute(&space.space, &space.roles, m, channel)
                })
            };
            assert_eq!(cache.space_permissions(SPACE, user_id), expected(None));
            for channel_id in [GENERAL, SECRET, VOICE] {
                let channel = &cache.channels[&channel_id].channel;
                assert_eq!(
                    cache.channel_permissions(channel_id, user_id),
                    expected(Some(channel)),
                    "user {user_id} in channel {channel_id}"
                );
            }
        }
    }

    #[tokio::test]
    async fn app_state_opens_data_dir() {
        let dir = TempDir::new("app-state");
        let mut config = Config::default();
        config.storage.data_dir = dir.path().join("data");
        let state = AppState::load(config).await.unwrap();
        assert!(dir.path().join("data").join(crate::db::DB_FILE).is_file());
        assert!(state.cache.read().unwrap().spaces.is_empty());
        assert!(state.ids.next() < state.ids.next());
        state.db.close().await;
    }
}
