//! `/spaces/{id}/emojis`: a server's own emoji (`MANAGE_SPACE`). Every change sends the whole list.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::api::{CreateEmojiRequest, EMOJI_MAX_BYTES, UpdateEmojiRequest};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::markup;
use hermes_proto::models::{AuditAction, CustomEmoji};
use hermes_proto::permissions::Permissions;
use serde_json::json;

use super::{ApiResult, Error, Json, Path, audit, perms, validate};
use crate::auth::Auth;
use crate::db;
use crate::gateway::bus::Audience;
use crate::state::AppState;

/// They come with every `ready`, and every client draws them.
const MAX_EMOJIS: usize = 200;

/// The server's emoji, once `user` may change them.
fn emojis(state: &AppState, space: Id, user: Id) -> ApiResult<Vec<CustomEmoji>> {
    let cache = state.cache();
    let access = perms::require_space(&cache, space, user, Permissions::MANAGE_SPACE)?;
    Ok(access.space.emojis.clone())
}

fn check_name(emojis: &[CustomEmoji], name: &str, except: Option<Id>) -> ApiResult<()> {
    if !markup::is_emoji_name(name) {
        return Err(validate::field_error(
            "name",
            "must be 2 to 24 of a-z, 0-9 and _",
        ));
    }
    if emojis
        .iter()
        .any(|e| e.name == name && Some(e.id) != except)
    {
        return Err(validate::field_error("name", "is already taken"));
    }
    Ok(())
}

/// Keeps the new list and tells everyone in the server.
fn store(state: &AppState, space_id: Id, mut emojis: Vec<CustomEmoji>) {
    emojis.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(space) = state.cache_mut().spaces.get_mut(&space_id) {
        space.emojis = emojis.clone();
    }
    state.publish(
        ServerEvent::SpaceEmojisUpdate { space_id, emojis },
        Audience::space(space_id),
    );
}

/// `picture_id` must be an image the caller uploaded.
pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(space_id): Path<Id>,
    Json(req): Json<CreateEmojiRequest>,
) -> ApiResult<Json<CustomEmoji>> {
    let _writes = state.writes.lock().await;
    let mut emojis = emojis(&state, space_id, auth.user_id)?;
    check_name(&emojis, &req.name, None)?;
    if emojis.len() >= MAX_EMOJIS {
        return Err(Error::bad_request(format!(
            "A server can have at most {MAX_EMOJIS} emoji of its own"
        )));
    }
    super::attachments::own_picture(&state, req.picture_id, auth.user_id, "picture_id").await?;
    let row = db::attachments::get(&state.db.read, req.picture_id).await?;
    let used = state.cache().emoji(req.picture_id).is_some();
    if used || row.as_ref().is_none_or(|r| r.message_id.is_some()) {
        return Err(validate::field_error("picture_id", "is already in use"));
    }
    if row.is_some_and(|r| r.size > EMOJI_MAX_BYTES) {
        return Err(validate::field_error(
            "picture_id",
            format!("must be at most {} kB", EMOJI_MAX_BYTES / 1024),
        ));
    }
    let emoji = CustomEmoji {
        id: req.picture_id,
        name: req.name,
    };
    let mut tx = state.db.write.begin().await?;
    db::emojis::insert(&mut *tx, space_id, &emoji, auth.user_id).await?;
    audit::record(
        &mut tx,
        &state,
        space_id,
        auth.user_id,
        AuditAction::EmojiCreate,
        Some(emoji.id),
        json!({ "name": emoji.name }),
    )
    .await?;
    tx.commit().await?;
    emojis.push(emoji.clone());
    store(&state, space_id, emojis);
    Ok(Json(emoji))
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((space_id, id)): Path<(Id, Id)>,
    Json(req): Json<UpdateEmojiRequest>,
) -> ApiResult<Json<CustomEmoji>> {
    let _writes = state.writes.lock().await;
    let mut emojis = emojis(&state, space_id, auth.user_id)?;
    check_name(&emojis, &req.name, Some(id))?;
    let Some(emoji) = emojis.iter_mut().find(|e| e.id == id) else {
        return Err(Error::not_found("Emoji not found"));
    };
    let old = std::mem::replace(&mut emoji.name, req.name);
    let emoji = emoji.clone();
    if old == emoji.name {
        return Ok(Json(emoji));
    }
    let mut tx = state.db.write.begin().await?;
    db::emojis::rename(&mut *tx, id, &emoji.name).await?;
    audit::record(
        &mut tx,
        &state,
        space_id,
        auth.user_id,
        AuditAction::EmojiUpdate,
        Some(id),
        json!({ "name": emoji.name, "old_name": old }),
    )
    .await?;
    tx.commit().await?;
    store(&state, space_id, emojis);
    Ok(Json(emoji))
}

/// Its picture is cleaned up later, like any upload nothing uses.
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((space_id, id)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    let _writes = state.writes.lock().await;
    let mut emojis = emojis(&state, space_id, auth.user_id)?;
    let Some(at) = emojis.iter().position(|e| e.id == id) else {
        return Err(Error::not_found("Emoji not found"));
    };
    let gone = emojis.remove(at);
    let mut tx = state.db.write.begin().await?;
    db::emojis::delete(&mut *tx, id).await?;
    audit::record(
        &mut tx,
        &state,
        space_id,
        auth.user_id,
        AuditAction::EmojiDelete,
        Some(id),
        json!({ "name": gone.name }),
    )
    .await?;
    tx.commit().await?;
    store(&state, space_id, emojis);
    Ok(StatusCode::NO_CONTENT)
}
