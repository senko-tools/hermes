//! Bots (docs/bots.md): accounts that programs run. A bot sees only what is sent to it. The
//! server passes calls and private answers on, sealed, and never keeps them.
//!
//! Every other handler takes [`Auth`], which turns bots away; the ones a bot may use take
//! [`BotAuth`] and are all in here. What a bot may do in a channel is [`Cache::bot_rights`],
//! never `channel_permissions`, which says whether somebody let it read one.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use hermes_proto::api::{BanRequest, EditMessageRequest, SendMessageRequest, TimeoutRequest};
use hermes_proto::bots::{
    BotCallEvent, BotCallRequest, BotChannel, BotChannelKeys, BotEditRequest, BotEvent, BotProfile,
    BotReplyEvent, BotReplyRequest, BotSelf, BotSendRequest, BotSpace, BotToken, CALL_TTL_MS,
    CreateBotRequest, GRANTABLE, Happened, MAX_MAIL_BYTES, OwnBot, PutSpaceBotRequest,
    REPLIES_PER_CALL, SetBotKeyRequest, SetCommandsRequest, SpaceBot, UpdateBotRequest,
    check_commands,
};
use hermes_proto::e2ee::{
    ChannelKeysQuery, DeviceQuery, Envelope, SignedLetterbox, StartEpochRequest, UserDevices,
};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::{AuditAction, ChannelKind, Message, PrivacySettings, Status, User};
use hermes_proto::permissions::Permissions;
use hermes_proto::{ApiError, ErrorCode};
use serde_json::json;

use super::perms::Actor;
use super::{
    ApiResult, Error, Json, Path, audit, channel_keys, devices, members, messages, perms, validate,
};
use crate::auth::{Auth, BotAuth, new_token, token_hash};
use crate::config::WhoMakesBots;
use crate::db;
use crate::db::bots::SpaceBotRow;
use crate::gateway::{bus::Audience, presence};
use crate::ratelimit::Action;
use crate::state::{AppState, BotState, Cache, CachedUser, for_a_bot};
use crate::time::now_ms;

const NONCE_CHARS: usize = 64;
/// Calls waiting for an answer, in all. Past it the oldest go.
const MAX_OPEN_CALLS: usize = 20_000;

/// Who called which bot lately, so a bot can only answer people who asked it something.
#[derive(Debug, Default)]
pub struct OpenCalls(Mutex<HashMap<(Id, String), OpenCall>>);

#[derive(Debug, Clone, Copy)]
struct OpenCall {
    user: Id,
    channel: Id,
    at: i64,
    replies: u32,
}

impl OpenCalls {
    /// `false`: the bot has a call by that name already.
    fn open(&self, bot: Id, call: &str, user: Id, channel: Id, now: i64) -> bool {
        let mut calls = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if calls.len() >= MAX_OPEN_CALLS {
            calls.retain(|_, c| now - c.at < CALL_TTL_MS);
        }
        if calls.len() >= MAX_OPEN_CALLS
            && let Some(oldest) = calls
                .iter()
                .min_by_key(|(_, c)| c.at)
                .map(|(k, _)| k.clone())
        {
            calls.remove(&oldest);
        }
        let key = (bot, call.to_owned());
        if calls.get(&key).is_some_and(|c| now - c.at < CALL_TTL_MS) {
            return false;
        }
        let open = OpenCall {
            user,
            channel,
            at: now,
            replies: 0,
        };
        calls.insert(key, open);
        true
    }

    /// The channel `user` called from, if the bot may still answer. Counts the answer.
    fn answer(&self, bot: Id, call: &str, user: Id, now: i64) -> Option<Id> {
        let mut calls = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let open = calls.get_mut(&(bot, call.to_owned()))?;
        let may =
            open.user == user && now - open.at < CALL_TTL_MS && open.replies < REPLIES_PER_CALL;
        may.then(|| {
            open.replies += 1;
            open.channel
        })
    }
}

fn unknown_bot() -> Error {
    Error::not_found("bot")
}

/// One of the caller's own bots.
fn own_bot(cache: &Cache, bot: Id, owner: Id) -> ApiResult<&BotState> {
    cache
        .bots
        .get(&bot)
        .filter(|b| b.owner == owner)
        .ok_or_else(unknown_bot)
}

fn check_mail(sealed: &Envelope) -> ApiResult<()> {
    let size = serde_json::to_string(sealed).map_or(usize::MAX, |json| json.len());
    if size > MAX_MAIL_BYTES || sealed.epoch.is_some() {
        return Err(validate::field_error("sealed", "is too large"));
    }
    Ok(())
}

fn check_call(call: &str) -> ApiResult<()> {
    let fits = (8..=NONCE_CHARS).contains(&call.len())
        && call.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    fits.then_some(())
        .ok_or_else(|| validate::field_error("call", "is malformed"))
}

// ---- their owners ----------------------------------------------------------------------------

async fn own_bots(state: &AppState, owner: Id) -> ApiResult<Vec<OwnBot>> {
    let mut list: Vec<OwnBot> = {
        let cache = state.cache();
        cache
            .bots
            .iter()
            .filter(|(_, b)| b.owner == owner)
            .filter_map(|(&id, bot)| {
                Some(OwnBot {
                    user: cache.users.get(&id).filter(|u| !u.disabled)?.user.clone(),
                    public: bot.public,
                    about: None,
                    created_at: bot.created_at,
                    has_key: false,
                    online: cache.presence(id).status != Status::Offline,
                    spaces: cache.space_bots.keys().filter(|(_, b)| *b == id).count() as u32,
                })
            })
            .collect()
    };
    list.sort_by_key(|b| b.user.id);
    let ids: Vec<Id> = list.iter().map(|b| b.user.id).collect();
    let keyed = db::bots::with_keys(&state.db.read, &ids).await?;
    for bot in &mut list {
        bot.has_key = keyed.contains(&bot.user.id);
        bot.about = db::users::bio_and_last_online(&state.db.read, bot.user.id)
            .await?
            .0;
    }
    Ok(list)
}

pub async fn list_own(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<Vec<OwnBot>>> {
    Ok(Json(own_bots(&state, auth.user_id).await?))
}

async fn own_one(state: &AppState, owner: Id, bot: Id) -> ApiResult<Json<OwnBot>> {
    own_bots(state, owner)
        .await?
        .into_iter()
        .find(|b| b.user.id == bot)
        .map(Json)
        .ok_or_else(unknown_bot)
}

/// Makes a bot. It can do nothing until its owner's app has given it a key.
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<CreateBotRequest>,
) -> ApiResult<Json<OwnBot>> {
    let name = validate::username(&req.name).map_err(|p| validate::field_error("name", p))?;
    if name.contains("hermes") {
        return Err(validate::field_error(
            "name",
            "must not look like it is part of Hermes",
        ));
    }
    let _writes = state.writes.lock().await;
    let config = state.config();
    let tag = {
        let cache = state.cache();
        let allowed = config.bots.enabled
            && (config.bots.who_can_create == WhoMakesBots::Everyone
                || cache.is_instance_admin(auth.user_id));
        if !allowed {
            return Err(Error::forbidden(
                "This server does not let you make bots. Ask whoever runs it.",
            ));
        }
        let mine = (cache.bots.iter())
            .filter(|(id, b)| {
                b.owner == auth.user_id && cache.users.get(id).is_some_and(|u| !u.disabled)
            })
            .count();
        if mine >= config.bots.max_per_user as usize {
            return Err(Error::bad_request(format!(
                "You can have at most {} bots here",
                config.bots.max_per_user
            )));
        }
        cache
            .free_tag(&name)
            .ok_or_else(|| validate::field_error("name", "is taken"))?
    };
    let (id, now) = (state.ids.next(), now_ms());
    let mut tx = state.db.write.begin().await?;
    let row = db::auth::NewUser {
        id,
        username: &format!("{name}#{tag}"),
        // No password fits this; signing in as a bot is refused before that anyway.
        password_hash: "!",
        instance_admin: false,
        created_at: now,
    };
    db::auth::insert_user(&mut tx, &row).await?;
    db::bots::insert(&mut tx, id, auth.user_id, now).await?;
    tx.commit().await?;
    {
        let mut cache = state.cache_mut();
        cache.insert_user(CachedUser {
            user: User {
                id,
                username: name,
                discriminator: Some(tag),
                display_name: None,
                avatar: None,
                status_text: None,
                banner: None,
                bot: Some(auth.user_id),
            },
            instance_admin: false,
            instance_owner: false,
            disabled: false,
            deletion_requested_at: None,
            privacy: PrivacySettings::default(),
        });
        cache.bots.insert(
            id,
            BotState {
                owner: auth.user_id,
                public: false,
                commands: Vec::new(),
                created_at: now,
            },
        );
    }
    own_one(&state, auth.user_id, id).await
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(bot): Path<Id>,
    Json(req): Json<UpdateBotRequest>,
) -> ApiResult<Json<OwnBot>> {
    own_bot(&state.cache(), bot, auth.user_id)?;
    super::users::update_profile(&state, bot, auth.user_id, req.profile).await?;
    if let Some(public) = req.public {
        let _writes = state.writes.lock().await;
        db::bots::set_public(&state.db.write, bot, public).await?;
        if let Some(cached) = state.cache_mut().bots.get_mut(&bot) {
            cached.public = public;
        }
    }
    own_one(&state, auth.user_id, bot).await
}

/// Gives a bot the keys its owner's app made, and a new token. Whoever has the old ones is out.
pub async fn set_key(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(bot): Path<Id>,
    Json(req): Json<SetBotKeyRequest>,
) -> ApiResult<Json<BotToken>> {
    state.throttle(auth.user_id, Action::Password)?;
    if req.device.account || req.device.vouch.is_none() {
        return Err(Error::bad_request("Malformed device keys"));
    }
    devices::check_keys(&req.device)?;
    let _writes = state.writes.lock().await;
    own_bot(&state.cache(), bot, auth.user_id)?;
    let old: Vec<Id> = db::auth::list_sessions(&state.db.read, bot)
        .await?
        .iter()
        .map(|s| s.id)
        .collect();
    let (token, session, now) = (new_token(), state.ids.next(), now_ms());
    let mut tx = state.db.write.begin().await?;
    db::devices::revoke_sessions(&mut tx, &old, now).await?;
    db::auth::delete_sessions(&mut *tx, &old).await?;
    let row = db::auth::NewSession {
        id: session,
        user_id: bot,
        token_hash: &token_hash(&token),
        device_name: "bot",
        device: &Default::default(),
        created_at: now,
        ip: None,
    };
    db::auth::insert_session(&mut tx, &row).await?;
    if !db::devices::register(&mut tx, bot, session, &req.device, now).await? {
        return Err(Error::bad_request("Malformed device keys"));
    }
    // Whoever let it read a channel handed that to the keys it had.
    db::bots::stop_reading(&mut tx, bot, None).await?;
    tx.commit().await?;
    let read: Vec<Id> = {
        let mut cache = state.cache_mut();
        let read = cache.bot_reads.extract_if(|(_, b), _| *b == bot);
        read.map(|(_, r)| r.space_id).collect()
    };
    for space in read.into_iter().collect::<HashSet<_>>() {
        bots_changed(&state, space, None);
    }
    state.revoke_sessions(&old);
    devices::devices_changed(&state, bot).await?;
    Ok(Json(BotToken { token }))
}

/// Its messages stay, under a nameless account.
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(bot): Path<Id>,
) -> ApiResult<StatusCode> {
    let _writes = state.writes.lock().await;
    own_bot(&state.cache(), bot, auth.user_id)?;
    crate::accounts::purge(&state, bot, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- servers ---------------------------------------------------------------------------------

fn profile(cache: &Cache, bot: Id, about: Option<String>) -> Option<BotProfile> {
    let kept = cache.bots.get(&bot)?;
    Some(BotProfile {
        user: cache.users.get(&bot)?.user.clone(),
        owner: cache.users.get(&kept.owner)?.user.clone(),
        about,
        commands: kept.commands.clone(),
        addable: false,
    })
}

/// A bot by its ID or its name, for someone who may add it.
pub async fn get(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(name): Path<String>,
) -> ApiResult<Json<BotProfile>> {
    state.throttle(auth.user_id, Action::Profile)?;
    let bot = {
        let cache = state.cache();
        name.parse::<Id>()
            .ok()
            .or_else(|| super::friends::find_by_handle(&cache, &name))
            .filter(|bot| cache.bots.contains_key(bot))
            .filter(|&bot| {
                // One I can write with, too: that is where its commands are from then.
                cache.may_add_bot(bot, auth.user_id) || cache.can_see_profile(auth.user_id, bot)
            })
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::NotFound,
                    "There is no such bot, or its owner has not let others add it",
                )
            })?
    };
    let (about, _) = db::users::bio_and_last_online(&state.db.read, bot).await?;
    let cache = state.cache();
    let mut found = profile(&cache, bot, about).ok_or_else(unknown_bot)?;
    found.addable = cache.may_add_bot(bot, auth.user_id);
    Ok(Json(found))
}

/// As `viewer` sees it: not that it reads a channel they do not know of.
fn space_bot(
    cache: &Cache,
    space: Id,
    bot: Id,
    about: Option<String>,
    viewer: Id,
) -> Option<SpaceBot> {
    let there = cache.space_bots.get(&(space, bot))?;
    let mut reads = cache.read_by(space, bot);
    reads.retain(|channel| {
        (cache.channel_permissions(*channel, viewer)).contains(Permissions::VIEW_CHANNEL)
    });
    Some(SpaceBot {
        bot: profile(cache, bot, about)?,
        added_by: there.added_by,
        permissions: there.permissions,
        effective: cache.bot_space_rights(space, bot),
        hears: there.hears,
        reads,
        lacks_key: Vec::new(),
    })
}

/// Every member may see which bots are there and what they can do.
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(space): Path<Id>,
) -> ApiResult<Json<Vec<SpaceBot>>> {
    let mut ids: Vec<Id> = {
        let cache = state.cache();
        perms::space(&cache, space, auth.user_id)?;
        (cache.space_bots.keys())
            .filter(|(s, _)| *s == space)
            .map(|(_, bot)| *bot)
            .collect()
    };
    ids.sort();
    let mut out = Vec::with_capacity(ids.len());
    for bot in ids {
        let (about, _) = db::users::bio_and_last_online(&state.db.read, bot).await?;
        let found = space_bot(&state.cache(), space, bot, about, auth.user_id);
        let Some(mut found) = found else { continue };
        for channel in &found.reads {
            let pool = &state.db.read;
            let current = db::channel_keys::current_epoch(pool, *channel).await?;
            let holders = db::channel_keys::holders(pool, *channel, current).await?;
            if !holders.iter().any(|(user, live)| *user == bot && *live) {
                found.lacks_key.push(*channel);
            }
        }
        out.push(found);
    }
    Ok(Json(out))
}

/// Adds a bot, or changes what it may do; the caller then stands for it.
pub async fn put(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((space, bot)): Path<(Id, Id)>,
    Json(req): Json<PutSpaceBotRequest>,
) -> ApiResult<Json<SpaceBot>> {
    let _writes = state.writes.lock().await;
    let there = {
        let cache = state.cache();
        let access = perms::require_space(&cache, space, auth.user_id, Permissions::MANAGE_SPACE)?;
        if !GRANTABLE.contains(req.permissions) {
            return Err(validate::field_error(
                "permissions",
                "has something no bot can be allowed",
            ));
        }
        if !access.may_grant(req.permissions) {
            return Err(Error::forbidden(
                "You can't allow a bot what you may not do yourself",
            ));
        }
        if req.hears.moderation && !access.may_grant(Permissions::VIEW_AUDIT_LOG) {
            return Err(Error::forbidden(
                "A bot can only hear of moderation if you can see the audit log",
            ));
        }
        let there = cache.space_bots.contains_key(&(space, bot));
        if !there && (!state.config().bots.enabled || !cache.may_add_bot(bot, auth.user_id)) {
            return Err(unknown_bot());
        }
        there
    };
    if !there && db::spaces::is_banned(&state.db.read, space, bot).await? {
        return Err(Error::new(ErrorCode::Banned, "This bot is banned here"));
    }
    let (row, now) = (
        SpaceBotRow {
            space_id: space,
            bot_id: bot,
            added_by: auth.user_id,
            permissions: req.permissions,
            hears: req.hears,
        },
        now_ms(),
    );
    let mut tx = state.db.write.begin().await?;
    if !there {
        db::spaces::insert_member(&mut tx, space, bot, now).await?;
    }
    db::bots::put_in_space(&mut tx, &row, now).await?;
    audit::record(
        &mut tx,
        &state,
        space,
        auth.user_id,
        if there {
            AuditAction::BotUpdate
        } else {
            AuditAction::BotAdd
        },
        Some(bot),
        json!({ "permissions": req.permissions, "hears": req.hears }),
    )
    .await?;
    tx.commit().await?;
    let member = {
        let mut cache = state.cache_mut();
        if !there {
            cache.insert_member(space, bot, now);
        }
        cache.insert_space_bot(&row);
        cache.member(space, bot)
    };
    if let Some(member) = member.filter(|_| !there) {
        state.publish(ServerEvent::MemberAdd(member), Audience::space(space));
        presence::joined_space(&state, space, bot);
    }
    bots_changed(&state, space, Some(bot));
    let (about, _) = db::users::bio_and_last_online(&state.db.read, bot).await?;
    let made = space_bot(&state.cache(), space, bot, about, auth.user_id);
    made.map(Json).ok_or_else(unknown_bot)
}

pub async fn remove(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((space, bot)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    let _writes = state.writes.lock().await;
    {
        let cache = state.cache();
        perms::require_space(&cache, space, auth.user_id, Permissions::MANAGE_SPACE)?;
        if !cache.space_bots.contains_key(&(space, bot)) {
            return Err(unknown_bot());
        }
    }
    let mut tx = state.db.write.begin().await?;
    db::members::delete_member(&mut tx, space, bot).await?;
    let (me, action) = (auth.user_id, AuditAction::BotRemove);
    audit::record(&mut tx, &state, space, me, action, Some(bot), json!({})).await?;
    tx.commit().await?;
    state.cache_mut().remove_member(space, bot);
    super::members::publish_removal(&state, space, bot);
    Ok(StatusCode::NO_CONTENT)
}

/// Lets a bot read a channel from now on: from the new key this starts, which it is handed and
/// everyone else too. Never by itself, and only by someone who manages the server.
pub async fn let_read(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel, bot)): Path<(Id, Id)>,
    Json(req): Json<StartEpochRequest>,
) -> ApiResult<StatusCode> {
    let _writes = state.writes.lock().await;
    {
        let cache = state.cache();
        let space = channel_keys::space_of(&cache, channel, auth.user_id)?;
        perms::require_space(&cache, space, auth.user_id, Permissions::MANAGE_SPACE)?;
        let text =
            (cache.channels.get(&channel)).is_some_and(|c| c.channel.kind == ChannelKind::Text);
        if !text {
            return Err(Error::bad_request("Bots only read text channels"));
        }
        if !cache.space_bots.contains_key(&(space, bot)) || !cache.bot_active(bot) {
            return Err(unknown_bot());
        }
    }
    if !req.keys.iter().any(|k| k.user_id == bot) {
        return Err(validate::field_error("keys", "must have one for the bot"));
    }
    channel_keys::begin(&state, auth.user_id, channel, req, Some(bot)).await
}

/// Takes that back. The bot gets nothing more at once; whoever writes next, or the app that asked,
/// starts a key without it.
pub async fn stop_reading(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel, bot)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    let _writes = state.writes.lock().await;
    let space = {
        let cache = state.cache();
        let there = (cache.bot_reads.get(&(channel, bot))).ok_or_else(unknown_bot)?;
        let space = there.space_id;
        perms::require_space(&cache, space, auth.user_id, Permissions::MANAGE_SPACE)?;
        space
    };
    let mut tx = state.db.write.begin().await?;
    db::bots::stop_reading(&mut tx, bot, Some(channel)).await?;
    let (me, action) = (auth.user_id, AuditAction::BotUpdate);
    let said = json!({ "channel_id": channel, "reads": false });
    audit::record(&mut tx, &state, space, me, action, Some(bot), said).await?;
    tx.commit().await?;
    state.cache_mut().bot_reads.remove(&(channel, bot));
    bots_changed(&state, space, Some(bot));
    // The key is the same still; apps ask anew whether it has to be replaced.
    let epoch = db::channel_keys::current_epoch(&state.db.read, channel).await?;
    state.publish(
        ServerEvent::ChannelKeyEpoch {
            channel_id: channel,
            epoch,
        },
        Audience::Channel(channel),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Tells the bots that hear of it that someone came or went.
pub fn happened(state: &AppState, space: Id, user: Id, what: Happened) {
    tell(state, space, user, false, |_| Some(what));
}

/// Tells the bots that hear of it what was done to someone.
pub fn moderated(
    state: &AppState,
    space: Id,
    user: Id,
    by: Id,
    what: impl FnOnce(User) -> Happened,
) {
    tell(state, space, user, true, |cache| {
        Some(what(cache.users.get(&by)?.user.clone()))
    });
}

fn tell(
    state: &AppState,
    space_id: Id,
    user: Id,
    moderation: bool,
    what: impl FnOnce(&Cache) -> Option<Happened>,
) {
    let (event, bots) = {
        let cache = state.cache();
        let bots = cache.bots_hearing(space_id, moderation);
        // Bots do not hear of each other.
        let Some(user) = (cache.users.get(&user))
            .map(|u| u.user.clone())
            .filter(|u| u.bot.is_none() && !bots.is_empty())
        else {
            return;
        };
        let Some(what) = what(&cache) else { return };
        let event = BotEvent {
            space_id,
            user,
            what,
        };
        (event, bots)
    };
    state.publish(
        ServerEvent::BotEvent(Box::new(event)),
        Audience::Users(bots),
    );
}

/// Tells the bots of a space that its channels, or what they may do there, may have changed.
pub fn look_again(state: &AppState, space: Id) {
    let bots = state.cache().bots_of(space);
    if !bots.is_empty() {
        state.publish(ServerEvent::BotUpdate {}, Audience::Users(bots));
    }
}

/// Tells the members, and `bot` or every bot there, to look again.
pub fn bots_changed(state: &AppState, space: Id, bot: Option<Id>) {
    state.publish(
        ServerEvent::SpaceBotsUpdate { space_id: space },
        Audience::space(space),
    );
    let bots: Vec<Id> = match bot {
        Some(bot) => vec![bot],
        None => state.cache().bots_of(space),
    };
    state.publish(ServerEvent::BotUpdate {}, Audience::Users(bots));
}

/// A member's app says what the channel's letterbox is. The first counts; someone who manages
/// the server can correct it.
pub async fn put_letterbox(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
    Json(signed): Json<SignedLetterbox>,
) -> ApiResult<StatusCode> {
    let (space, manages) = {
        let cache = state.cache();
        let space = channel_keys::space_of(&cache, channel, auth.user_id)?;
        let rights = cache.channel_permissions(channel, auth.user_id);
        if !rights.contains(Permissions::SEND_MESSAGES) {
            return Err(Error::missing_permission("SEND_MESSAGES"));
        }
        (space, rights.contains(Permissions::MANAGE_SPACE))
    };
    channel_keys::check_letterbox(&signed, auth.user_id)?;
    let mut tx = state.db.write.begin().await?;
    if db::channel_keys::current_epoch(&state.db.read, channel).await? != signed.letterbox.epoch {
        return Err(Error::new(
            ErrorCode::Conflict,
            "This channel has a newer key",
        ));
    }
    let kept = db::bots::put_letterbox(&mut tx, channel, &signed, manages).await?;
    tx.commit().await?;
    if kept {
        let bots = state.cache().bots_of(space);
        state.publish(ServerEvent::BotUpdate {}, Audience::Users(bots));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Passes a call on to a bot, if it is running: nothing waits for one that is not.
pub async fn call(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel, bot)): Path<(Id, Id)>,
    Json(req): Json<BotCallRequest>,
) -> ApiResult<StatusCode> {
    check_call(&req.call)?;
    check_mail(&req.sealed)?;
    state.throttle(auth.user_id, Action::BotCall)?;
    let (user, permissions, space_id) = {
        let cache = state.cache();
        let access = perms::require_channel(
            &cache,
            channel,
            auth.user_id,
            Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
        )?;
        let there = match access.channel.kind {
            ChannelKind::Dm => {
                cache.bots.contains_key(&bot)
                    && (cache.channels.get(&channel))
                        .is_some_and(|c| c.recipient_ids.contains(&bot))
            }
            ChannelKind::Text | ChannelKind::Thread => cache.bot_is_in(channel, bot),
            _ => false,
        };
        if !there || !cache.bot_active(bot) || cache.blocked(bot, auth.user_id) {
            return Err(unknown_bot());
        }
        if !state.gateway.is_connected(bot) {
            return Err(Error::bad_request("This bot is not running at the moment"));
        }
        let user = (cache.users.get(&auth.user_id))
            .map(|u| u.user.clone())
            .ok_or_else(|| Error::not_found("user"))?;
        (user, access.perms, access.channel.space_id)
    };
    if !(state.bot_calls).open(bot, &req.call, auth.user_id, channel, now_ms()) {
        return Err(Error::new(ErrorCode::Conflict, "This was sent already"));
    }
    let event = BotCallEvent {
        call: req.call,
        channel_id: channel,
        space_id,
        user,
        permissions,
        sealed: req.sealed,
    };
    state.publish(ServerEvent::BotCall(Box::new(event)), Audience::User(bot));
    Ok(StatusCode::NO_CONTENT)
}

// ---- the bot itself --------------------------------------------------------------------------

/// Where it is, and the letterboxes of its channels.
pub async fn me(State(state): State<Arc<AppState>>, auth: BotAuth) -> ApiResult<Json<BotSelf>> {
    let mut found = {
        let cache = state.cache();
        let bot = cache.bots.get(&auth.user_id).ok_or_else(unknown_bot)?;
        let user = cache.users.get(&auth.user_id).ok_or_else(unknown_bot)?;
        let mut spaces: Vec<BotSpace> = (cache.space_bots.keys())
            .filter(|(_, b)| *b == auth.user_id)
            .filter_map(|(space, _)| {
                let mut channels: Vec<_> = cache
                    .space_channels(*space)
                    .filter(|c| c.kind == ChannelKind::Text)
                    .filter(|c| {
                        cache
                            .bot_rights(c.id, auth.user_id)
                            .contains(Permissions::SEND_MESSAGES)
                            || cache.bot_may_read(c.id, auth.user_id)
                    })
                    .collect();
                channels.sort_by_key(|c| (c.position, c.id));
                Some(BotSpace {
                    id: *space,
                    name: cache.spaces.get(space)?.space.name.clone(),
                    permissions: cache.bot_space_rights(*space, auth.user_id),
                    channels: channels
                        .into_iter()
                        .map(|c| BotChannel {
                            id: c.id,
                            name: c.name.clone().unwrap_or_default(),
                            kind: c.kind,
                            letterbox: None,
                            reads: cache.bot_may_read(c.id, auth.user_id),
                        })
                        .collect(),
                })
            })
            .collect();
        spaces.sort_by_key(|s| s.id);
        BotSelf {
            user: user.user.clone(),
            owner: bot.owner,
            spaces,
        }
    };
    let ids: Vec<Id> = (found.spaces.iter())
        .flat_map(|s| s.channels.iter().map(|c| c.id))
        .collect();
    let mut letterboxes = db::bots::letterboxes(&state.db.read, &ids).await?;
    for channel in found.spaces.iter_mut().flat_map(|s| &mut s.channels) {
        channel.letterbox = letterboxes.remove(&channel.id);
    }
    Ok(Json(found))
}

pub async fn set_commands(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Json(req): Json<SetCommandsRequest>,
) -> ApiResult<StatusCode> {
    check_commands(&req.commands).map_err(|problem| validate::field_error("commands", problem))?;
    let _writes = state.writes.lock().await;
    let same = (state.cache().bots.get(&auth.user_id)).is_some_and(|b| b.commands == req.commands);
    if same {
        return Ok(StatusCode::NO_CONTENT);
    }
    state.throttle(auth.user_id, Action::BotCommands)?;
    db::bots::set_commands(&state.db.write, auth.user_id, &req.commands).await?;
    let spaces: Vec<Id> = {
        let mut cache = state.cache_mut();
        if let Some(bot) = cache.bots.get_mut(&auth.user_id) {
            bot.commands = req.commands;
        }
        (cache.space_bots.keys())
            .filter(|(_, b)| *b == auth.user_id)
            .map(|(space, _)| *space)
            .collect()
    };
    for space_id in spaces {
        state.publish(
            ServerEvent::SpaceBotsUpdate { space_id },
            Audience::space(space_id),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The devices of people, to check who sealed something and to seal answers to them.
pub async fn devices_of(
    state: State<Arc<AppState>>,
    _auth: BotAuth,
    query: Json<DeviceQuery>,
) -> ApiResult<Json<Vec<UserDevices>>> {
    devices::answer_query(state, query).await
}

pub async fn send(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path(channel): Path<Id>,
    Json(req): Json<BotSendRequest>,
) -> ApiResult<Json<Message>> {
    let req = SendMessageRequest {
        content: String::new(),
        nonce: req.nonce,
        reply_to_id: req.reply_to_id,
        attachment_ids: Vec::new(),
        e2ee: Some(req.e2ee),
        mentions: req.mentions,
        poll: None,
    };
    let sent = messages::send_as(&state, auth.user_id, channel, req).await?;
    Ok(for_the_bot(&state, sent))
}

/// The keys of a channel it reads, from the one on that it was let in with.
pub async fn keys_of(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path(channel): Path<Id>,
    Query(query): Query<ChannelKeysQuery>,
) -> ApiResult<Json<BotChannelKeys>> {
    let from = {
        let cache = state.cache();
        (cache.bot_reads.get(&(channel, auth.user_id)))
            .filter(|_| cache.bot_may_read(channel, auth.user_id))
            .ok_or_else(|| Error::not_found("channel"))?
            .from_epoch
    };
    let (pool, me) = (&state.db.read, auth.user_id);
    let mut keys = db::channel_keys::keys_for_device(pool, channel, me, &query.device).await?;
    let mut checks = db::channel_keys::checks(pool, channel).await?;
    keys.retain(|k| k.epoch >= from);
    checks.retain(|c| c.epoch >= from);
    Ok(Json(BotChannelKeys { keys, checks }))
}

/// Without the message it answers: in a server's channel a bot may not read that one.
fn for_the_bot(state: &AppState, Json(message): Json<Message>) -> Json<Message> {
    let private = (state.cache().channels.get(&message.channel_id))
        .is_some_and(|c| c.channel.kind.is_private());
    if private {
        return Json(message);
    }
    let nonce = message.nonce.clone();
    Json(Message {
        nonce,
        ..for_a_bot(&message)
    })
}

pub async fn edit(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path((channel, message)): Path<(Id, Id)>,
    Json(req): Json<BotEditRequest>,
) -> ApiResult<Json<Message>> {
    let req = EditMessageRequest {
        content: String::new(),
        e2ee: Some(req.e2ee),
        mentions: None,
    };
    let edited = messages::edit_as(&state, auth.user_id, channel, message, req).await?;
    Ok(for_the_bot(&state, edited))
}

/// Its own messages, or anyone's in a channel it reads if it was allowed that.
pub async fn delete_message(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path((channel, message)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    messages::delete_as(&state, auth.user_id, channel, message).await
}

/// Its rights are those left of whoever added it, and it reaches only whom they could.
pub async fn kick(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path((space, user)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::BotModerates)?;
    if user == auth.user_id {
        return Err(Error::bad_request("A bot cannot remove itself"));
    }
    members::remove_as(&state, Actor::Bot(auth.user_id), space, user).await
}

pub async fn timeout(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path((space, user)): Path<(Id, Id)>,
    Json(req): Json<TimeoutRequest>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::BotModerates)?;
    members::timeout_as(&state, Actor::Bot(auth.user_id), space, user, req).await
}

pub async fn ban(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path((space, user)): Path<(Id, Id)>,
    Json(req): Json<BanRequest>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::BotModerates)?;
    members::ban_as(&state, Actor::Bot(auth.user_id), space, user, req).await
}

pub async fn unban(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path((space, user)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::BotModerates)?;
    members::unban_as(&state, Actor::Bot(auth.user_id), space, user).await
}

/// An answer only whoever called gets.
pub async fn reply(
    State(state): State<Arc<AppState>>,
    auth: BotAuth,
    Path(call): Path<String>,
    Json(req): Json<BotReplyRequest>,
) -> ApiResult<StatusCode> {
    check_mail(&req.sealed)?;
    let channel_id = (state.bot_calls)
        .answer(auth.user_id, &call, req.user_id, now_ms())
        .ok_or_else(|| {
            Error(ApiError::new(
                ErrorCode::NotFound,
                "Nobody waits for an answer to this any more",
            ))
        })?;
    let event = BotReplyEvent {
        call,
        channel_id,
        bot_id: auth.user_id,
        sealed: req.sealed,
    };
    state.publish(
        ServerEvent::BotReply(Box::new(event)),
        Audience::User(req.user_id),
    );
    Ok(StatusCode::NO_CONTENT)
}
