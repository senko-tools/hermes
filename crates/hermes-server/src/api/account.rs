//! What someone does with their own account: two-factor login, blocking, export and deletion.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::ErrorCode;
use hermes_proto::api::{
    DeleteAccountRequest, TwoFactorCode, TwoFactorDisable, TwoFactorPassword, TwoFactorSecret,
    TwoFactorStatus,
};
use hermes_proto::id::Id;
use serde_json::{Value, json};
use sqlx::Row as _;

use super::{ApiResult, Error, Json, Path};
use crate::accounts;
use crate::auth::{self, Auth, totp};
use crate::db;
use crate::ratelimit::Action;
use crate::state::AppState;
use crate::time::now_ms;

/// Messages an export holds at most.
const EXPORT_MESSAGES: i64 = 100_000;

async fn confirm_password(state: &AppState, user: Id, password: String) -> ApiResult<()> {
    let hash = db::auth::password_hash(&state.db.read, user).await?;
    if auth::verify_password(password, hash).await? {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::InvalidCredentials, "Wrong password"))
    }
}

/// The secret in use, or the one waiting to be confirmed.
async fn totp_column(state: &AppState, user: Id, pending: bool) -> ApiResult<Option<String>> {
    Ok(db::auth::totp_secret(&state.db.read, user, pending).await?)
}

fn now_secs() -> u64 {
    u64::try_from(now_ms() / 1000).unwrap_or(0)
}

fn wrong_code() -> Error {
    Error::new(ErrorCode::InvalidCredentials, "That code is not right")
}

pub async fn two_factor(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<TwoFactorStatus>> {
    let enabled = totp_column(&state, auth.user_id, false).await?.is_some();
    Ok(Json(TwoFactorStatus { enabled }))
}

/// Makes a secret to put in an authenticator; nothing changes until a code from it is confirmed.
pub async fn two_factor_begin(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<TwoFactorPassword>,
) -> ApiResult<Json<TwoFactorSecret>> {
    state.throttle(auth.user_id, Action::Password)?;
    confirm_password(&state, auth.user_id, req.password).await?;
    let secret = totp::new_secret();
    db::auth::set_totp_pending(&state.db.write, auth.user_id, &secret).await?;
    Ok(Json(TwoFactorSecret { secret }))
}

pub async fn two_factor_confirm(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<TwoFactorCode>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::Password)?;
    let pending = totp_column(&state, auth.user_id, true).await?;
    let secret =
        pending.ok_or_else(|| Error::bad_request("Start setting up two-factor login first"))?;
    let step = totp::matching_step(&secret, &req.code, now_secs()).ok_or_else(wrong_code)?;
    if !db::auth::confirm_totp(&state.db.write, auth.user_id, &secret, step).await? {
        return Err(Error::bad_request(
            "Two-factor setup was started again elsewhere: use the newest code",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn two_factor_disable(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<TwoFactorDisable>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::Password)?;
    confirm_password(&state, auth.user_id, req.password).await?;
    let secret = totp_column(&state, auth.user_id, false).await?;
    if secret.is_some_and(|secret| !totp::check(&secret, &req.code, now_secs())) {
        return Err(wrong_code());
    }
    db::auth::clear_totp(&state.db.write, auth.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn blocks(State(state): State<Arc<AppState>>, auth: Auth) -> ApiResult<Json<Vec<Id>>> {
    let cache = state.cache();
    let mut list: Vec<Id> = cache
        .blocks
        .get(&auth.user_id)
        .into_iter()
        .flatten()
        .copied()
        .collect();
    list.sort();
    Ok(Json(list))
}

pub async fn block(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(user): Path<Id>,
) -> ApiResult<StatusCode> {
    if user == auth.user_id {
        return Err(Error::bad_request("You cannot block yourself"));
    }
    if !state.cache().users.contains_key(&user) {
        return Err(Error::not_found("user"));
    }
    sqlx::query(
        "INSERT INTO user_blocks (user_id, blocked_id, created_at) VALUES (?, ?, ?)
         ON CONFLICT DO NOTHING",
    )
    .bind(auth.user_id.to_i64())
    .bind(user.to_i64())
    .bind(now_ms())
    .execute(&state.db.write)
    .await?;
    state
        .cache_mut()
        .blocks
        .entry(auth.user_id)
        .or_default()
        .insert(user);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn unblock(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(user): Path<Id>,
) -> ApiResult<StatusCode> {
    sqlx::query("DELETE FROM user_blocks WHERE user_id = ? AND blocked_id = ?")
        .bind(auth.user_id.to_i64())
        .bind(user.to_i64())
        .execute(&state.db.write)
        .await?;
    if let Some(list) = state.cache_mut().blocks.get_mut(&auth.user_id) {
        list.remove(&user);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Everything the server holds about me, as JSON. Encrypted messages stay as they are stored.
pub async fn export(State(state): State<Arc<AppState>>, auth: Auth) -> ApiResult<Json<Value>> {
    state.throttle(auth.user_id, Action::Export)?;
    let id = auth.user_id.to_i64();
    let db = &state.db.read;
    let messages = sqlx::query(
        "SELECT id, channel_id, content, e2ee, edited_at, deleted FROM messages
         WHERE author_id = ? AND channel_id NOT IN (SELECT id FROM channels WHERE feed = 1)
         ORDER BY id DESC LIMIT ?",
    )
    .bind(id)
    .bind(EXPORT_MESSAGES)
    .fetch_all(db)
    .await?;
    let messages: Vec<Value> = messages
        .iter()
        .map(|m| {
            let e2ee: Option<String> = m.try_get("e2ee").unwrap_or_default();
            json!({
                "id": m.try_get::<i64, _>("id").unwrap_or_default().to_string(),
                "channel_id": m.try_get::<i64, _>("channel_id").unwrap_or_default().to_string(),
                "content": m.try_get::<String, _>("content").unwrap_or_default(),
                "sealed": e2ee.is_some(),
                "edited_at": m.try_get::<Option<i64>, _>("edited_at").unwrap_or_default(),
                "deleted": m.try_get::<bool, _>("deleted").unwrap_or_default(),
            })
        })
        .collect();
    let files = sqlx::query(
        "SELECT id, filename, content_type, size, created_at FROM attachments WHERE uploader_id = ?",
    )
    .bind(id)
    .fetch_all(db)
    .await?;
    let files: Vec<Value> = files
        .iter()
        .map(|f| {
            json!({
                "id": f.try_get::<i64, _>("id").unwrap_or_default().to_string(),
                "filename": f.try_get::<String, _>("filename").unwrap_or_default(),
                "content_type": f.try_get::<String, _>("content_type").unwrap_or_default(),
                "size": f.try_get::<i64, _>("size").unwrap_or_default(),
                "created_at": f.try_get::<i64, _>("created_at").unwrap_or_default(),
            })
        })
        .collect();
    let email = db::email::address(db, auth.user_id).await?;
    let sessions = db::auth::list_sessions(db, auth.user_id).await?;
    let sessions: Vec<Value> = sessions
        .iter()
        .map(|s| {
            json!({
                "device_name": s.device_name,
                "created_at": s.created_at,
                "last_seen_at": s.last_seen_at,
            })
        })
        .collect();
    let cache = state.cache();
    let me = cache
        .users
        .get(&auth.user_id)
        .ok_or_else(|| Error::internal("authenticated user missing from the cache"))?;
    let spaces: Vec<Value> = cache
        .spaces
        .values()
        .filter(|s| s.members.contains_key(&auth.user_id))
        .map(|s| json!({ "id": s.space.id, "name": s.space.name }))
        .collect();
    Ok(Json(json!({
        "exported_at": now_ms(),
        "user": me.user,
        "privacy": me.privacy,
        "email": email,
        "instance_admin": me.instance_admin,
        "spaces": spaces,
        "friends": cache.relationships_of(auth.user_id),
        "blocked": cache.blocks.get(&auth.user_id),
        "sessions": sessions,
        "messages": messages,
        "files": files,
    })))
}

/// Deletes my account: at once, or after `accounts.deletion_grace_days` during which signing in
/// can restore it ([`crate::accounts`]).
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<DeleteAccountRequest>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::Password)?;
    confirm_password(&state, auth.user_id, req.password).await?;
    let _writes = state.writes.lock().await;
    refuse_space_owner(
        &state,
        auth.user_id,
        "Give away or delete the servers you own first",
    )?;
    if state.config().accounts.deletion_grace_days == 0 {
        accounts::purge(&state, auth.user_id, req.delete_messages).await?;
    } else {
        accounts::deactivate(&state, auth.user_id, req.delete_messages, now_ms()).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// An account that owns servers cannot be deleted: they would be left without an owner.
pub(super) fn refuse_space_owner(state: &AppState, user_id: Id, message: &str) -> ApiResult<()> {
    if state
        .cache()
        .spaces
        .values()
        .any(|s| s.space.owner_id == user_id)
    {
        return Err(Error::bad_request(message));
    }
    Ok(())
}
