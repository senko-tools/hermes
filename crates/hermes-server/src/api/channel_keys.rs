//! The keys of encrypted channels (docs/e2ee.md). Everything here is sealed for specific devices,
//! so the server only checks who may hand what to whom. Clients keep the real protection: an
//! automatic handover trusts this server's word on who is a member, an approved one does not.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use hermes_proto::ErrorCode;
use hermes_proto::e2ee::{
    ChannelKeysQuery, ChannelKeysResponse, DeclineKeyRequest, DeliverKeysRequest, KeyHandover,
    KeyMembers, KeyPolicy, KeyPolicyOverride, KeyRequest, MAX_CHANNEL_KEYS, RequestAllKeysRequest,
    RequestKeysRequest, SealedChannelKey, SignedLetterbox, StartEpochRequest,
};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::{AuditAction, ChannelKind};
use hermes_proto::permissions::Permissions;

use super::{ApiResult, Error, Json, Path, perms, validate};
use crate::auth::Auth;
use crate::db;
use crate::db::bots::BotReadsRow;
use crate::gateway::bus::Audience;
use crate::ratelimit::Action;
use crate::state::{AppState, Cache};
use crate::time::now_ms;

/// Longest base64 or ID value in a sealed key.
const MAX_FIELD_CHARS: usize = 256;
/// Most epochs one request can name: far more than a channel gets in years.
const MAX_EPOCHS: usize = 4096;

/// The server of a channel `user` can read. Anything else has no keys.
pub(super) fn space_of(cache: &Cache, channel: Id, user: Id) -> ApiResult<Id> {
    let access = perms::channel(cache, channel, user)?;
    access.require(Permissions::VIEW_CHANNEL)?;
    match access.channel.space_id {
        Some(_) if access.channel.kind == ChannelKind::Thread => Err(Error::bad_request(
            "A thread uses the keys of the channel it is in",
        )),
        // A feed is never encrypted.
        Some(space)
            if access.channel.kind.has_messages() && access.channel.kind != ChannelKind::Feed =>
        {
            Ok(space)
        }
        _ => Err(Error::bad_request("This channel does not use channel keys")),
    }
}

pub(super) fn check_letterbox(signed: &SignedLetterbox, by: Id) -> ApiResult<()> {
    let fields = [&signed.letterbox.key, &signed.device, &signed.sig];
    if signed.user_id != by || (fields.iter()).any(|f| f.is_empty() || f.len() > MAX_FIELD_CHARS) {
        return Err(validate::field_error("letterbox", "is malformed"));
    }
    Ok(())
}

/// `reader`: a bot that is let in along with them.
fn check_keys(
    cache: &Cache,
    channel: Id,
    sender: Id,
    keys: &[SealedChannelKey],
    reader: Option<Id>,
) -> ApiResult<()> {
    if keys.len() > MAX_CHANNEL_KEYS {
        return Err(validate::field_error("keys", "are too many"));
    }
    for key in keys {
        let fields = [
            &key.device,
            &key.sender_device,
            &key.eph,
            &key.key,
            &key.sig,
        ];
        if key.sender_id != sender
            || fields
                .iter()
                .any(|f| f.is_empty() || f.len() > MAX_FIELD_CHARS)
            || key
                .proof
                .as_ref()
                .is_some_and(|p| p.is_empty() || p.len() > MAX_FIELD_CHARS)
        {
            return Err(validate::field_error("keys", "contains a malformed key"));
        }
        let can_read = reader == Some(key.user_id)
            || cache
                .channel_permissions(channel, key.user_id)
                .contains(Permissions::VIEW_CHANNEL);
        if !can_read {
            return Err(validate::field_error(
                "keys",
                format!("{} cannot read this channel", key.user_id),
            ));
        }
    }
    Ok(())
}

/// Tells each person who got a key.
fn publish_delivered(state: &AppState, channel: Id, keys: &[SealedChannelKey]) {
    let users: HashSet<Id> = keys.iter().map(|k| k.user_id).collect();
    for user_id in users {
        state.publish(
            ServerEvent::ChannelKeysDelivered {
                channel_id: channel,
            },
            Audience::User(user_id),
        );
    }
}

/// Whether someone who holds a key can no longer read the channel, by its [`holders`].
///
/// [`holders`]: db::channel_keys::holders
fn outdated(state: &AppState, channel: Id, holders: &[(Id, bool)]) -> bool {
    let cache = state.cache();
    holders.iter().any(|(user, live)| {
        !live
            || !cache
                .channel_permissions(channel, *user)
                .contains(Permissions::VIEW_CHANNEL)
    })
}

/// Whether the channel's current key has to be replaced before anything is written with it.
pub(super) async fn must_rotate(state: &AppState, channel: Id, epoch: u32) -> ApiResult<bool> {
    let holders = db::channel_keys::holders(&state.db.read, channel, epoch).await?;
    Ok(outdated(state, channel, &holders))
}

/// Leaves out the keys for devices that are not there (any more): nothing could open them, and
/// one kept for a removed device would call for the next key at once.
async fn for_live_devices(state: &AppState, keys: &mut Vec<SealedChannelKey>) -> ApiResult<()> {
    let users: HashSet<Id> = keys.iter().map(|k| k.user_id).collect();
    let users: Vec<Id> = users.into_iter().collect();
    let devices = db::devices::of_users(&state.db.read, &users).await?;
    keys.retain(|k| {
        (devices.get(&k.user_id))
            .is_some_and(|all| all.iter().any(|d| d.device_id == k.device && !d.revoked))
    });
    Ok(())
}

/// The current epoch, this device's keys, the rules, and whether the key has to be replaced.
pub async fn get(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
    Query(query): Query<ChannelKeysQuery>,
) -> ApiResult<Json<ChannelKeysResponse>> {
    let space = space_of(&state.cache(), channel, auth.user_id)?;
    let current_epoch = db::channel_keys::current_epoch(&state.db.read, channel).await?;
    let keys =
        db::channel_keys::keys_for_device(&state.db.read, channel, auth.user_id, &query.device)
            .await?;
    let policy = db::channel_keys::policy(&state.db.read, channel, space).await?;
    let holders = db::channel_keys::holders(&state.db.read, channel, current_epoch).await?;
    let rotate_needed = outdated(&state, channel, &holders);
    let checks = db::channel_keys::checks(&state.db.read, channel).await?;
    let (me, device) = (auth.user_id, query.device.as_str());
    let declined = db::channel_keys::is_declined(&state.db.read, channel, me, device).await?;
    let wants_letterbox = current_epoch > 0
        && !state.cache().bots_of(space).is_empty()
        && db::bots::letterboxes(&state.db.read, &[channel])
            .await?
            .is_empty();
    Ok(Json(ChannelKeysResponse {
        current_epoch,
        rotate_needed,
        policy,
        keys,
        checks,
        declined,
        wants_letterbox,
    }))
}

/// Who can read the channel, and who of them holds its current key.
pub async fn members(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
) -> ApiResult<Json<KeyMembers>> {
    let users: Vec<Id> = {
        let cache = state.cache();
        space_of(&cache, channel, auth.user_id)?;
        let mut users: Vec<Id> = cache.channel_viewers(channel).into_iter().collect();
        users.sort();
        users
    };
    let current = db::channel_keys::current_epoch(&state.db.read, channel).await?;
    let holders = db::channel_keys::holders(&state.db.read, channel, current)
        .await?
        .into_iter()
        .map(|(user, _)| user)
        .collect();
    let handovers = db::channel_keys::handovers(&state.db.read, channel, current).await?;
    Ok(Json(KeyMembers {
        users,
        holders,
        handovers,
    }))
}

/// Starts the next epoch with its key for everyone it is meant for.
pub async fn start_epoch(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
    Json(req): Json<StartEpochRequest>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::ChannelKey)?;
    begin(&state, auth.user_id, channel, req, None).await
}

/// [`start_epoch`], which also lets the bot `reader` read the channel from this key on.
pub(super) async fn begin(
    state: &AppState,
    user: Id,
    channel: Id,
    mut req: StartEpochRequest,
    reader: Option<Id>,
) -> ApiResult<StatusCode> {
    let (space, manages) = {
        let cache = state.cache();
        let space = space_of(&cache, channel, user)?;
        // Replacing the key stops everyone's sends for a moment, so reading is not enough.
        let perms = cache.channel_permissions(channel, user);
        if !perms.intersects(Permissions::SEND_MESSAGES | Permissions::MANAGE_SPACE) {
            return Err(Error::forbidden("You cannot replace this channel's key"));
        }
        check_keys(&cache, channel, user, &req.keys, reader)?;
        (space, perms.contains(Permissions::MANAGE_SPACE))
    };
    if let Some(check) = &req.check
        && (check.user_id != user
            || check.epoch != req.epoch
            || [&check.device, &check.hash, &check.sig]
                .iter()
                .any(|f| f.is_empty() || f.len() > MAX_FIELD_CHARS))
    {
        return Err(validate::field_error("check", "is malformed"));
    }
    if let Some(signed) = &req.letterbox {
        check_letterbox(signed, user)?;
        if signed.letterbox.epoch != req.epoch {
            return Err(validate::field_error("letterbox", "must be of this epoch"));
        }
    }
    let policy = db::channel_keys::policy(&state.db.read, channel, space).await?;
    if req.keys.iter().any(|k| k.epoch != req.epoch) {
        return Err(validate::field_error("keys", "must all be of this epoch"));
    }
    for_live_devices(state, &mut req.keys).await?;
    // Where people are let in by hand, nobody may let themselves in with a key of their own.
    let current = req.epoch.saturating_sub(1);
    let holders = db::channel_keys::holders(&state.db.read, channel, current).await?;
    if policy.handover == KeyHandover::Approved
        && current > 0
        && !manages
        && !holders.iter().any(|(holder, _)| *holder == user)
    {
        return Err(Error::forbidden(
            "Someone has to give you this channel's key first",
        ));
    }
    let mut tx = state.db.write.begin().await?;
    let check = req.check.as_ref();
    let (by, now) = (user, now_ms());
    if !db::channel_keys::start_epoch(&mut tx, channel, req.epoch, by, check, now).await? {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Someone else replaced this channel's key first",
        ));
    }
    db::channel_keys::store_keys(&mut tx, channel, &req.keys, policy.new_members_read_history)
        .await?;
    if let Some(signed) = &req.letterbox {
        db::bots::put_letterbox(&mut tx, channel, signed, true).await?;
    }
    let row = reader.map(|bot_id| BotReadsRow {
        channel_id: channel,
        space_id: space,
        bot_id,
        allowed_by: user,
        from_epoch: req.epoch,
    });
    if let Some(row) = &row {
        db::bots::let_read(&mut tx, row, now).await?;
        let bot = Some(row.bot_id);
        let said = serde_json::json!({ "channel_id": channel, "reads": true });
        super::audit::record(
            &mut tx,
            state,
            space,
            user,
            AuditAction::BotUpdate,
            bot,
            said,
        )
        .await?;
    }
    tx.commit().await?;
    if let Some(row) = row {
        (state.cache_mut().bot_reads).insert((channel, row.bot_id), row);
        super::bots::bots_changed(state, space, Some(row.bot_id));
    }
    publish_delivered(state, channel, &req.keys);
    // A bot that read along and has no key now: its page says so.
    let left_out = {
        let cache = state.cache();
        (holders.iter()).any(|(user, _)| {
            cache.bot_reads.contains_key(&(channel, *user))
                && !req.keys.iter().any(|k| k.user_id == *user)
        })
    };
    if left_out {
        super::bots::bots_changed(state, space, None);
    }
    let bots = state.cache().bots_of(space);
    state.publish(ServerEvent::BotUpdate {}, Audience::Users(bots));
    state.publish(
        ServerEvent::ChannelKeyEpoch {
            channel_id: channel,
            epoch: req.epoch,
        },
        Audience::Channel(channel),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Hands keys of existing epochs to devices. In an approved channel, only for those who may
/// approve.
pub async fn deliver(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
    Json(mut req): Json<DeliverKeysRequest>,
) -> ApiResult<StatusCode> {
    let space = {
        let cache = state.cache();
        let space = space_of(&cache, channel, auth.user_id)?;
        check_keys(&cache, channel, auth.user_id, &req.keys, None)?;
        // A bot gets nothing from before it was let in, whatever an app that does not know bots
        // would hand it.
        req.keys.retain(|k| {
            let from = cache.bot_reads.get(&(channel, k.user_id));
            from.is_none_or(|r| k.epoch >= r.from_epoch)
        });
        space
    };
    for_live_devices(&state, &mut req.keys).await?;
    let policy = db::channel_keys::policy(&state.db.read, channel, space).await?;
    if policy.handover == KeyHandover::Approved
        && !for_own_account(&state, auth.user_id, &req.keys).await?
    {
        let cache = state.cache();
        perms::require_space(&cache, space, auth.user_id, Permissions::MANAGE_SPACE)?;
    }
    for epoch in req.keys.iter().map(|k| k.epoch).collect::<HashSet<_>>() {
        if !db::channel_keys::has_epoch(&state.db.read, channel, epoch).await? {
            return Err(validate::field_error("keys", "name an unknown epoch"));
        }
    }
    let mut tx = state.db.write.begin().await?;
    db::channel_keys::store_keys(&mut tx, channel, &req.keys, policy.new_members_read_history)
        .await?;
    tx.commit().await?;
    publish_delivered(&state, channel, &req.keys);
    Ok(StatusCode::NO_CONTENT)
}

/// Whether these keys only go to the caller's own account key pair: approving someone's device
/// lets that in too, and a device without the key has nothing to hand over anyway.
async fn for_own_account(
    state: &AppState,
    user: Id,
    keys: &[SealedChannelKey],
) -> Result<bool, sqlx::Error> {
    let Some(first) = keys.first() else {
        return Ok(false);
    };
    if keys
        .iter()
        .any(|k| k.user_id != user || k.device != first.device)
    {
        return Ok(false);
    }
    db::devices::is_account_device(&state.db.read, user, &first.device).await
}

/// That `device` is one of the caller's, and in use.
async fn own_device(state: &AppState, user: Id, device: &str) -> ApiResult<()> {
    let mine = db::devices::of_user(&state.db.read, user).await?;
    if mine.iter().any(|d| d.device_id == device && !d.revoked) {
        Ok(())
    } else {
        Err(validate::field_error("device", "is not a device of yours"))
    }
}

/// This device lacks keys of the channel: asks whoever can hand them over. Asking again says
/// what it has by now, and which keys it was handed are wrong.
pub async fn request(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
    Json(req): Json<RequestKeysRequest>,
) -> ApiResult<StatusCode> {
    space_of(&state.cache(), channel, auth.user_id)?;
    if req.held.len() > MAX_EPOCHS || req.rejected.len() > MAX_EPOCHS {
        return Err(validate::field_error("held", "is too long"));
    }
    own_device(&state, auth.user_id, &req.device).await?;
    let mut tx = state.db.write.begin().await?;
    let (user, device) = (auth.user_id, req.device.as_str());
    if !req.rejected.is_empty() {
        db::channel_keys::reject(&mut tx, channel, user, device, &req.rejected).await?;
    }
    let now = now_ms();
    let mut new =
        db::channel_keys::add_request(&mut tx, channel, user, device, &req.held, now).await?;
    if req.again {
        new |= db::channel_keys::set_declined(&mut tx, channel, user, device, false).await?;
    }
    tx.commit().await?;
    if new || !req.rejected.is_empty() {
        publish_request(
            &state,
            KeyRequest {
                channel_id: channel,
                user_id: auth.user_id,
                device: req.device,
                held: req.held,
                asked_at: now,
            },
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Turns a device's request down: it is told, and stops waiting in front of the others who may
/// approve. Only its own next "ask again" brings it back.
pub async fn decline(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
    Json(req): Json<DeclineKeyRequest>,
) -> ApiResult<StatusCode> {
    {
        let cache = state.cache();
        let space = space_of(&cache, channel, auth.user_id)?;
        perms::require_space(&cache, space, auth.user_id, Permissions::MANAGE_SPACE)?;
    }
    let mut tx = state.db.write.begin().await?;
    let changed =
        db::channel_keys::set_declined(&mut tx, channel, req.user_id, &req.device, true).await?;
    tx.commit().await?;
    if changed {
        state.publish(
            ServerEvent::ChannelKeyDeclined {
                channel_id: channel,
                device: req.device,
            },
            Audience::User(req.user_id),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

fn publish_request(state: &AppState, request: KeyRequest) {
    let channel = request.channel_id;
    state.publish(
        ServerEvent::ChannelKeyRequest(request),
        Audience::Channel(channel),
    );
}

/// The message channels of servers I can read.
fn readable_channels(cache: &Cache, user: Id) -> Vec<(Id, Id)> {
    cache
        .channels
        .iter()
        .filter(|(_, c)| {
            let kind = c.channel.kind;
            kind.has_messages() && !matches!(kind, ChannelKind::Thread | ChannelKind::Feed)
        })
        .filter_map(|(id, c)| Some((*id, c.channel.space_id?)))
        .filter(|(_, space)| {
            cache
                .spaces
                .get(space)
                .is_some_and(|space| space.members.contains_key(&user))
        })
        .filter(|(id, _)| {
            cache
                .channel_permissions(*id, user)
                .contains(Permissions::VIEW_CHANNEL)
        })
        .collect()
}

/// A device that just signed in asks for every key it lacks at once, so its channels are ready
/// before they are opened. Channels that hide their past are left out: each request there makes
/// a new key, which is only worth it for a channel someone opens.
pub async fn request_all(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<RequestAllKeysRequest>,
) -> ApiResult<StatusCode> {
    if req.held.iter().map(|h| h.epochs.len() + 1).sum::<usize>() > 4 * MAX_EPOCHS {
        return Err(validate::field_error("held", "is too long"));
    }
    own_device(&state, auth.user_id, &req.device).await?;
    let channels = readable_channels(&state.cache(), auth.user_id);
    let ids: Vec<Id> = channels.iter().map(|(id, _)| *id).collect();
    let epochs =
        db::channel_keys::epochs_for_device(&state.db.read, &ids, auth.user_id, &req.device)
            .await?;
    let mut asking = Vec::new();
    for (channel, space) in channels {
        let Some(epochs) = epochs.get(&channel) else {
            continue;
        };
        let held = req
            .held
            .iter()
            .find(|h| h.channel_id == channel)
            .map(|h| h.epochs.clone())
            .unwrap_or_default();
        if epochs.iter().all(|(e, handed)| *handed || held.contains(e)) {
            continue;
        }
        let policy = db::channel_keys::policy(&state.db.read, channel, space).await?;
        if policy.new_members_read_history {
            asking.push(KeyRequest {
                channel_id: channel,
                user_id: auth.user_id,
                device: req.device.clone(),
                held,
                asked_at: now_ms(),
            });
        }
    }
    let mut tx = state.db.write.begin().await?;
    let mut new = Vec::new();
    for request in asking {
        let (user, device) = (request.user_id, request.device.as_str());
        let channel = request.channel_id;
        if db::channel_keys::add_request(&mut tx, channel, user, device, &request.held, now_ms())
            .await?
        {
            new.push(request);
        }
    }
    tx.commit().await?;
    for request in new {
        publish_request(&state, request);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The devices waiting for keys of channels I can read, so they are served when I come online.
pub async fn requests(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<Vec<KeyRequest>>> {
    let mine: Vec<Id> = readable_channels(&state.cache(), auth.user_id)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let waiting = db::channel_keys::requests_in(&state.db.read, &mine).await?;
    let cache = state.cache();
    Ok(Json(
        waiting
            .into_iter()
            .filter(|r| {
                cache
                    .channel_permissions(r.channel_id, r.user_id)
                    .contains(Permissions::VIEW_CHANNEL)
            })
            .collect(),
    ))
}

/// A server's rules for its channels.
pub async fn space_policy(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(space): Path<Id>,
) -> ApiResult<Json<KeyPolicy>> {
    perms::space(&state.cache(), space, auth.user_id)?;
    Ok(Json(
        db::channel_keys::space_policy(&state.db.read, space).await?,
    ))
}

/// Only the owner changes what a whole server does.
pub async fn set_space_policy(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(space): Path<Id>,
    Json(policy): Json<KeyPolicy>,
) -> ApiResult<StatusCode> {
    {
        let cache = state.cache();
        if !perms::space(&cache, space, auth.user_id)?.is_owner() {
            return Err(Error::forbidden("Only the owner can change this"));
        }
    }
    let mut tx = state.db.write.begin().await?;
    db::channel_keys::set_space_policy(&mut *tx, space, policy).await?;
    record_policy(&mut tx, &state, space, auth.user_id, None).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The audit entry of a policy change, in the change's own transaction.
async fn record_policy(
    conn: &mut sqlx::SqliteConnection,
    state: &AppState,
    space: Id,
    actor: Id,
    channel: Option<Id>,
) -> ApiResult<()> {
    super::audit::record(
        conn,
        state,
        space,
        actor,
        AuditAction::KeyPolicyUpdate,
        channel,
        serde_json::json!({}),
    )
    .await?;
    Ok(())
}

/// What a channel changes about its server's rules.
pub async fn channel_policy(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
) -> ApiResult<Json<KeyPolicyOverride>> {
    space_of(&state.cache(), channel, auth.user_id)?;
    Ok(Json(
        db::channel_keys::channel_policy(&state.db.read, channel).await?,
    ))
}

/// The owner or an administrator decides for one channel.
pub async fn set_channel_policy(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel): Path<Id>,
    Json(policy): Json<KeyPolicyOverride>,
) -> ApiResult<StatusCode> {
    let space = {
        let cache = state.cache();
        let space = space_of(&cache, channel, auth.user_id)?;
        let access = perms::space(&cache, space, auth.user_id)?;
        if !access.is_owner() {
            access.require(Permissions::ADMINISTRATOR)?;
        }
        space
    };
    let mut tx = state.db.write.begin().await?;
    db::channel_keys::set_channel_policy(&mut *tx, channel, policy).await?;
    record_policy(&mut tx, &state, space, auth.user_id, Some(channel)).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
