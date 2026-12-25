//! Webhooks: addresses other programs post to. Their messages arrive in clear, so they only go
//! into feed channels, where nobody else writes and nothing claims to be encrypted.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::api::{CreateWebhookRequest, CreatedWebhook, PostWebhookRequest};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::{AuditAction, ChannelKind, MessageKind, Webhook};
use hermes_proto::permissions::Permissions;
use hermes_proto::{ApiError, ErrorCode};
use serde_json::json;

use super::{ApiResult, Error, Json, Path, audit, perms, validate};
use crate::auth::{Auth, new_token, token_hash};
use crate::db;
use crate::db::messages::MessageRow;
use crate::gateway::bus::Audience;
use crate::messages::{self, broadcast_copy};
use crate::ratelimit;
use crate::state::AppState;
use crate::time::now_ms;

const MAX_WEBHOOKS: usize = 20;
/// Posts per minute and webhook.
const POSTS_PER_MINUTE: u32 = 30;
const POSTS_PERIOD: std::time::Duration = std::time::Duration::from_secs(60);

/// The server of a feed channel whose webhooks `user` may manage.
fn manageable(state: &AppState, channel: Id, user: Id) -> ApiResult<Id> {
    let cache = state.cache();
    let access = perms::require_channel(&cache, channel, user, Permissions::MANAGE_CHANNELS)?;
    match (access.channel.space_id, access.channel.kind) {
        (Some(space), ChannelKind::Feed) => Ok(space),
        _ => Err(Error::bad_request("Webhooks only post in feed channels")),
    }
}

fn check_name(field: &str, name: &str) -> ApiResult<String> {
    validate::name(name, validate::CHANNEL_NAME_CHARS)
        .map_err(|problem| validate::field_error(field, problem))
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel_id): Path<Id>,
) -> ApiResult<Json<Vec<Webhook>>> {
    manageable(&state, channel_id, auth.user_id)?;
    Ok(Json(
        db::webhooks::of_channel(&state.db.read, channel_id).await?,
    ))
}

/// The answer is the only place its token ever shows.
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel_id): Path<Id>,
    Json(req): Json<CreateWebhookRequest>,
) -> ApiResult<Json<CreatedWebhook>> {
    let _writes = state.writes.lock().await;
    let space_id = manageable(&state, channel_id, auth.user_id)?;
    let name = check_name("name", &req.name)?;
    let there = db::webhooks::of_channel(&state.db.read, channel_id).await?;
    if there.len() >= MAX_WEBHOOKS {
        return Err(Error::bad_request(format!(
            "A channel can have at most {MAX_WEBHOOKS} webhooks"
        )));
    }
    let token = new_token();
    let webhook = Webhook {
        id: state.ids.next(),
        channel_id,
        name,
        created_by: auth.user_id,
        created_at: now_ms(),
        last_used_at: None,
    };
    let mut tx = state.db.write.begin().await?;
    db::webhooks::insert(&mut *tx, &webhook, &token_hash(&token)).await?;
    audit::record(
        &mut tx,
        &state,
        space_id,
        auth.user_id,
        AuditAction::WebhookCreate,
        Some(channel_id),
        json!({ "name": webhook.name }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(CreatedWebhook { webhook, token }))
}

/// Its messages stay.
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel_id, id)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    let _writes = state.writes.lock().await;
    let space_id = manageable(&state, channel_id, auth.user_id)?;
    let (webhook, _) = db::webhooks::get(&state.db.read, id)
        .await?
        .filter(|(w, _)| w.channel_id == channel_id)
        .ok_or_else(|| Error::not_found("webhook"))?;
    let mut tx = state.db.write.begin().await?;
    db::webhooks::delete(&mut *tx, id).await?;
    audit::record(
        &mut tx,
        &state,
        space_id,
        auth.user_id,
        AuditAction::WebhookDelete,
        Some(channel_id),
        json!({ "name": webhook.name }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A post from outside: no account, only the webhook's token. It never mentions anyone.
pub async fn post(
    State(state): State<Arc<AppState>>,
    Path((id, token)): Path<(Id, String)>,
    Json(req): Json<PostWebhookRequest>,
) -> ApiResult<StatusCode> {
    // A wrong token looks like no webhook.
    let (webhook, _) = db::webhooks::get(&state.db.read, id)
        .await?
        .filter(|(_, hash)| *hash == token_hash(&token))
        .ok_or_else(|| Error::not_found("webhook"))?;
    // It speaks with the rights of who made it, so it stops with them.
    let maker = webhook.created_by;
    let active = (state.cache().users.get(&maker)).is_some_and(|u| !u.disabled);
    if !active || manageable(&state, webhook.channel_id, maker).is_err() {
        return Err(Error(ApiError::new(
            ErrorCode::MissingPermission,
            "Whoever made this webhook may not manage webhooks here any more. Make a new one.",
        )));
    }
    let max = state.config().limits.max_message_length as usize;
    validate::message_content(&req.content, max)
        .map_err(|problem| validate::field_error("content", problem))?;
    if req.content.trim().is_empty() {
        return Err(validate::field_error("content", "must not be empty"));
    }
    let name = match &req.username {
        Some(name) => check_name("username", name)?,
        None => webhook.name,
    };
    state
        .webhook_limiter
        .check(&id, POSTS_PER_MINUTE, POSTS_PERIOD)
        .map_err(|wait| Error(ApiError::rate_limited(ratelimit::retry_ms(wait))))?;
    let channel_id = webhook.channel_id;
    let row = MessageRow {
        id: state.ids.next(),
        channel_id,
        author_id: webhook.created_by,
        content: req.content,
        reply_to_id: None,
        edited_at: None,
        deleted: false,
        pinned: false,
        kind: MessageKind::Default,
        e2ee: None,
    };
    let mut tx = state.db.write.begin_with("BEGIN IMMEDIATE").await?;
    if !db::webhooks::used(&mut *tx, id, now_ms()).await? {
        return Err(Error::not_found("webhook"));
    }
    db::messages::insert(&mut tx, &row).await?;
    db::webhooks::insert_post(&mut *tx, row.id, id, &name).await?;
    db::messages::set_last_message_id(&mut tx, channel_id, row.id).await?;
    tx.commit().await?;
    if let Some(cached) = state.cache_mut().channels.get_mut(&channel_id) {
        let last = &mut cached.channel.last_message_id;
        *last = (*last).max(Some(row.id));
    }
    let author = row.author_id;
    if let Some(message) = messages::to_wire(&state, vec![row], author).await?.pop() {
        state.publish(
            ServerEvent::MessageCreate(broadcast_copy(&message)),
            Audience::Channel(channel_id),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}
