//! `/admin/users` (PLAN.md section 10): instance admins list users, disable them and give or
//! take admin rights; instance owners also delete accounts (#89). Owners are made only with the
//! server's command line, and nobody can disable, demote or delete one through the API.
//! `/admin/health` reports numbers about the running server (#103).

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::ErrorCode;
use hermes_proto::api::{
    AdminDeleteUserRequest, AdminLogEntry, AdminSettings, AdminUser, AdminUserDetail,
    AdminUserPatch, EmailMode, Pagination, ServerHealth, UpdateAdminSettings,
};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;

use super::validate::Fields;
use super::{ApiResult, Error, Json, Path, Query};
use crate::auth::Auth;
use crate::db;
use crate::gateway::bus::Audience;
use crate::live_config;
use crate::state::AppState;
use crate::time::now_ms;

pub(super) fn require_admin(state: &AppState, user_id: Id) -> ApiResult<()> {
    if state.cache().is_instance_admin(user_id) {
        Ok(())
    } else {
        Err(Error::forbidden("Only instance admins can do this"))
    }
}

/// The admin log entry of a change, written in the same transaction as the change itself.
fn log_entry<'a>(
    state: &AppState,
    actor: Id,
    target: Option<Id>,
    action: &'a str,
    details: &'a str,
) -> db::moderation::NewLogEntry<'a> {
    db::moderation::NewLogEntry {
        id: state.ids.next(),
        actor_id: actor,
        target_id: target,
        action,
        details,
        created_at: now_ms(),
    }
}

/// Entries the admin log shows at most.
const LOG_SHOWN: i64 = 200;

pub async fn log(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<Vec<AdminLogEntry>>> {
    require_admin(&state, auth.user_id)?;
    Ok(Json(db::moderation::log(&state.db.read, LOG_SHOWN).await?))
}

pub async fn user_detail(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(user): Path<Id>,
) -> ApiResult<Json<AdminUserDetail>> {
    require_admin(&state, auth.user_id)?;
    let spaces = {
        let cache = state.cache();
        if !cache.users.contains_key(&user) {
            return Err(Error::not_found("user"));
        }
        cache
            .spaces
            .values()
            .filter(|s| s.members.contains_key(&user))
            .count() as u32
    };
    let db = &state.db.read;
    let created_at: i64 = sqlx::query_scalar("SELECT created_at FROM users WHERE id = ?")
        .bind(user.to_i64())
        .fetch_one(db)
        .await?;
    Ok(Json(AdminUserDetail {
        created_at,
        last_online_at: db::users::last_online(db, user).await?,
        sessions: db::auth::list_sessions(db, user).await?.len() as u32,
        storage_bytes: db::attachments::total_size_of(db, user).await?,
        spaces,
        email: db::email::address(db, user).await?,
    }))
}

/// `GET /admin/health` (#103).
pub async fn health(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<ServerHealth>> {
    require_admin(&state, auth.user_id)?;
    Ok(Json(crate::health::report(&state)))
}

/// `GET /admin/checks`.
pub async fn checks(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<Vec<hermes_proto::api::HealthCheck>>> {
    require_admin(&state, auth.user_id)?;
    let mut config = (*state.config()).clone();
    config.registration.mode = state.registration_mode();
    Ok(Json(
        crate::checks::run(&config, Some(&state.db.read), true).await,
    ))
}

pub async fn settings(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<AdminSettings>> {
    require_admin(&state, auth.user_id)?;
    Ok(Json(settings_now(&state)))
}

fn settings_now(state: &AppState) -> AdminSettings {
    let config = state.config();
    let values = live_config::values(&config);
    let mut file_values = live_config::values(state.file_config());
    file_values.retain(|key, value| values.get(key) != Some(value));
    AdminSettings {
        registration_mode: state.registration_mode(),
        delete_messages_on_removal: config.accounts.delete_messages_on_removal,
        values,
        file_values,
        owner_only: live_config::owner_only().map(str::to_owned).collect(),
    }
}

pub async fn update_settings(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<UpdateAdminSettings>,
) -> ApiResult<Json<AdminSettings>> {
    require_admin(&state, auth.user_id)?;
    let owner = state.cache().is_instance_owner(auth.user_id);
    if !owner && live_config::owner_only().any(|key| req.values.contains_key(key)) {
        return Err(Error::forbidden(
            "Only an owner of this server can change what gets deleted",
        ));
    }
    let _writes = state.writes.lock().await;
    let before = state.config();
    let mut fields = Fields::new();
    let changed =
        live_config::change(&before, state.file_config(), &req.values).unwrap_or_else(|problems| {
            for (key, problem) in problems {
                fields.add(&key, problem);
            }
            before.as_ref().clone()
        });
    if changed.email.mode == EmailMode::Required && !crate::email::is_tested(&state, &changed) {
        fields.add("email.mode", "needs a test mail first: send one below");
    }
    fields.finish()?;
    let old = live_config::values(&before);
    let new = live_config::values(&changed);
    let file = live_config::values(state.file_config());

    let mut tx = state.db.write.begin().await?;
    if let Some(mode) = req.registration_mode {
        let value = json(&mode)?;
        db::moderation::set_instance_setting(&mut *tx, "registration_mode", &value).await?;
        let entry = log_entry(&state, auth.user_id, None, "registration_mode", &value);
        db::moderation::write_log(&mut *tx, &entry).await?;
    }
    for key in req.values.keys() {
        let stored = format!("{}{key}", live_config::PREFIX);
        let value = json(&new[key])?;
        if new[key] == file[key] {
            db::moderation::clear_instance_setting(&mut *tx, &stored).await?;
        } else {
            db::moderation::set_instance_setting(&mut *tx, &stored, &value).await?;
        }
        if new[key] != old[key] {
            let details = format!("{key}: {} -> {value}", json(&old[key])?);
            let entry = log_entry(&state, auth.user_id, None, "setting", &details);
            db::moderation::write_log(&mut *tx, &entry).await?;
        }
    }
    tx.commit().await?;
    if let Some(mode) = req.registration_mode {
        state.set_registration_mode(mode);
    }
    if changed != *before {
        state.set_config(changed);
        let everyone = state.cache().users.keys().copied().collect();
        state.publish(
            ServerEvent::InstanceUpdate(super::instance::info(&state)),
            Audience::Users(everyone),
        );
    }
    Ok(Json(settings_now(&state)))
}

fn json(value: &impl serde::Serialize) -> ApiResult<String> {
    serde_json::to_string(value).map_err(|err| Error::internal(format!("setting: {err}")))
}

pub async fn reports(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<Vec<hermes_proto::models::Report>>> {
    require_admin(&state, auth.user_id)?;
    Ok(Json(super::reports::list_unowned(&state).await?))
}

pub async fn resolve_report(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(report): Path<Id>,
) -> ApiResult<StatusCode> {
    require_admin(&state, auth.user_id)?;
    super::reports::resolve_unowned(&state, report).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_users(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Query(q): Query<Pagination>,
) -> ApiResult<Json<Vec<AdminUser>>> {
    require_admin(&state, auth.user_id)?;
    let cache = state.cache();
    // Sort and cut the IDs first, so only one page of users is cloned.
    let mut ids: Vec<Id> = cache
        .users
        .keys()
        .copied()
        .filter(|&id| q.after.is_none_or(|after| id > after))
        .collect();
    ids.sort_unstable();
    ids.truncate(q.limit() as usize);
    Ok(Json(
        ids.iter()
            .filter_map(|id| cache.users.get(id))
            .map(|u| AdminUser {
                user: u.user.clone(),
                disabled: u.disabled,
                instance_admin: u.instance_admin || u.instance_owner,
                instance_owner: u.instance_owner,
                deletes_at: u.deletion_requested_at.map(|at| {
                    crate::accounts::deletes_at(at, state.config().accounts.deletion_grace_days)
                }),
            })
            .collect(),
    ))
}

fn owner_protected() -> Error {
    Error::forbidden(
        "Instance owners cannot be disabled, demoted or deleted here; only the server's operator can change an owner",
    )
}

/// Deletes an account (instance owners only): after the grace period, or with `now` at once.
/// Its messages go too when `accounts.delete_messages_on_removal` is set.
pub async fn delete_user(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(user_id): Path<Id>,
    Query(req): Query<AdminDeleteUserRequest>,
) -> ApiResult<StatusCode> {
    if !state.cache().is_instance_owner(auth.user_id) {
        return Err(Error::forbidden("Only instance owners can delete accounts"));
    }
    if user_id == auth.user_id {
        return Err(Error::bad_request(
            "Delete your own account from your account settings",
        ));
    }
    let _writes = state.writes.lock().await;
    let (owner, pending, purged) = {
        let cache = state.cache();
        let user = cache
            .users
            .get(&user_id)
            .ok_or_else(|| Error::not_found("user"))?;
        (
            user.instance_owner,
            user.deletion_requested_at.is_some(),
            user.user.username.starts_with("deleted-") && user.disabled,
        )
    };
    if owner {
        return Err(owner_protected());
    }
    if purged {
        return Err(Error::bad_request("This account is already deleted"));
    }
    super::account::refuse_space_owner(
        &state,
        user_id,
        "This account owns servers; they must be given away or deleted first",
    )?;
    let delete_messages = state.config().accounts.delete_messages_on_removal;
    let now = req.now || state.config().accounts.deletion_grace_days == 0;
    if now {
        crate::accounts::purge(&state, user_id, delete_messages).await?;
    } else if !pending {
        crate::accounts::deactivate(&state, user_id, delete_messages, now_ms()).await?;
    }
    let details = format!("now: {now}, messages: {delete_messages}");
    let entry = log_entry(&state, auth.user_id, Some(user_id), "user_delete", &details);
    db::moderation::write_log(&state.db.write, &entry).await?;
    tracing::info!(%user_id, now, delete_messages, by = %auth.user_id, "owner deleted an account");
    Ok(StatusCode::NO_CONTENT)
}

/// Disabling signs the user out everywhere. Admins cannot disable or demote themselves, so an
/// instance always keeps the admin who made the change.
pub async fn update_user(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(user_id): Path<Id>,
    Json(req): Json<AdminUserPatch>,
) -> ApiResult<StatusCode> {
    require_admin(&state, auth.user_id)?;
    let _writes = state.writes.lock().await;
    let current = state
        .cache()
        .users
        .get(&user_id)
        .cloned()
        .ok_or_else(|| Error::not_found("user"))?;
    if user_id == auth.user_id && (req.disabled == Some(true) || req.instance_admin == Some(false))
    {
        return Err(Error::bad_request(
            "You cannot disable yourself or remove your own admin rights",
        ));
    }
    if (req.disabled == Some(true) || req.instance_admin == Some(false)) && current.instance_owner {
        return Err(owner_protected());
    }
    if req.instance_admin == Some(true) && current.user.bot.is_some() {
        return Err(Error::bad_request("A bot can't be an admin"));
    }
    let disabled = req.disabled.unwrap_or(current.disabled);
    let instance_admin = req.instance_admin.unwrap_or(current.instance_admin);
    let mut tx = state.db.write.begin().await?;
    db::users::set_flags(&mut tx, user_id, disabled, instance_admin).await?;
    let revoked = if disabled && !current.disabled {
        db::auth::delete_other_sessions(&mut tx, user_id, Id(0)).await?
    } else {
        Vec::new()
    };
    let renamed = match req.tagless {
        Some(tagless) if tagless == current.user.discriminator.is_none() => None,
        Some(tagless) => {
            let mut user = current.user.clone();
            let cache_answer = {
                let cache = state.cache();
                if tagless {
                    (!cache.handle_taken(&user.username, None, user_id)).then_some(None)
                } else {
                    cache.free_tag(&user.username).map(Some)
                }
            };
            let Some(tag) = cache_answer else {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Another account already uses this name without a tag",
                ));
            };
            user.discriminator = tag;
            super::users::set_handle(&mut tx, user_id, &user.handle()).await?;
            Some(user)
        }
        None => None,
    };
    let details = format!("disabled: {disabled}, admin: {instance_admin}");
    let entry = log_entry(&state, auth.user_id, Some(user_id), "user_update", &details);
    db::moderation::write_log(&mut *tx, &entry).await?;
    tx.commit().await?;
    if let Some(user) = state.cache_mut().users.get_mut(&user_id) {
        user.disabled = disabled;
        user.instance_admin = instance_admin;
    }
    if let Some(user) = renamed {
        let audience = {
            let mut cache = state.cache_mut();
            if let Some(cached) = cache.users.get_mut(&user_id) {
                cached.user = user.clone();
            }
            cache.profile_audience(user_id)
        };
        state.publish(
            ServerEvent::UserUpdate(user),
            Audience::Users(audience.into_iter().collect()),
        );
    }
    state.revoke_sessions(&revoked);
    super::devices::revoke_sessions(&state, &revoked).await?;
    if disabled {
        crate::accounts::stop_bots(&state, user_id).await?;
    }
    tracing::info!(%user_id, disabled, instance_admin, by = %auth.user_id, "admin changed a user");
    Ok(StatusCode::NO_CONTENT)
}
