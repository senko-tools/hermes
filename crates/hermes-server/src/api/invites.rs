//! `/spaces/{id}/invites` and `/invites/{code}`.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::ErrorCode;
use hermes_proto::api::CreateInviteRequest;
use hermes_proto::bots::Happened;
use hermes_proto::gateway::{ServerEvent, SpaceSnapshot};
use hermes_proto::id::Id;
use hermes_proto::models::{AuditAction, Invite};
use hermes_proto::permissions::Permissions;

use super::validate::Fields;
use super::{ApiResult, Error, Json, Path, perms};
use crate::auth::Auth;
use crate::db;
use crate::db::invites::InviteRow;
use crate::gateway::bus::Audience;
use crate::gateway::presence;
use crate::invites;
use crate::ratelimit::Action;
use crate::state::{AppState, Cache};
use crate::time::{SECOND_MS, now_ms};

fn invite_invalid() -> Error {
    Error::new(
        ErrorCode::InviteInvalid,
        "This invite is invalid, expired or used up",
    )
}

fn to_wire(row: InviteRow, cache: &Cache) -> Invite {
    Invite {
        space: row.space_id.and_then(|id| cache.space_preview(id)),
        code: row.code,
        creator_id: row.creator_id,
        max_uses: row.max_uses,
        uses: row.uses,
        expires_at: row.expires_at,
    }
}

/// `user_id`'s permissions in a space; `NOT_FOUND` if the space does not exist or they are not
/// a member (non-members must not learn whether a space exists).
fn space_permissions(cache: &Cache, space_id: Id, user_id: Id) -> ApiResult<Permissions> {
    perms::space(cache, space_id, user_id).map(|access| access.perms)
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(space_id): Path<Id>,
    Json(req): Json<CreateInviteRequest>,
) -> ApiResult<Json<Invite>> {
    let perms = space_permissions(&state.cache(), space_id, auth.user_id)?;
    if !perms.contains(Permissions::CREATE_INVITES) {
        return Err(Error::missing_permission("CREATE_INVITES"));
    }
    state.throttle(auth.user_id, Action::Invite)?;
    let limits = state.config().instance_limits();
    let expires_in = req.expires_in_secs.unwrap_or(limits.invite_default_secs);
    let mut fields = Fields::new();
    if expires_in > limits.invite_max_secs {
        fields.add(
            "expires_in_secs",
            format!(
                "must be at most {} ({} days), or 0 for never",
                limits.invite_max_secs,
                state.config().limits.invite_max_days
            ),
        );
    }
    fields.finish()?;
    // A link that never runs out stays usable after whoever made it has left.
    if expires_in == 0 && !perms.contains(Permissions::MANAGE_INVITES) {
        return Err(Error::missing_permission("MANAGE_INVITES"));
    }

    let now = now_ms();
    // Bounded by limits.invite_max_days above (at most ten years), so this cannot overflow.
    let expires_at = (expires_in > 0).then(|| now + expires_in as i64 * SECOND_MS);
    let max_uses = req.max_uses.filter(|&n| n > 0);
    let row = invites::create(
        &state.db.write,
        Some(space_id),
        Some(auth.user_id),
        max_uses,
        expires_at,
        now,
    )
    .await?;
    let mut conn = state.db.write.acquire().await?;
    super::audit::record(
        &mut conn,
        &state,
        space_id,
        auth.user_id,
        AuditAction::InviteCreate,
        None,
        serde_json::json!({ "code": row.code, "expires_at": expires_at, "max_uses": max_uses }),
    )
    .await?;
    drop(conn);
    Ok(Json(to_wire(row, &state.cache())))
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(space_id): Path<Id>,
) -> ApiResult<Json<Vec<Invite>>> {
    let perms = space_permissions(&state.cache(), space_id, auth.user_id)?;
    if !perms.contains(Permissions::MANAGE_INVITES) {
        return Err(Error::missing_permission("MANAGE_INVITES"));
    }
    let rows = db::invites::list_for_space(&state.db.read, space_id).await?;
    let cache = state.cache();
    Ok(Json(rows.into_iter().map(|r| to_wire(r, &cache)).collect()))
}

/// Loads a usable invite; `INVITE_INVALID` otherwise.
async fn usable_invite(state: &AppState, code: &str) -> ApiResult<InviteRow> {
    if !invites::is_valid_code(code) {
        return Err(invite_invalid());
    }
    let invite = db::invites::get(&state.db.read, code)
        .await?
        .ok_or_else(invite_invalid)?;
    if invite.is_usable(now_ms()) {
        return Ok(invite);
    }
    let used_up = invite.max_uses.is_some_and(|max| invite.uses >= max);
    Err(Error::new(
        ErrorCode::InviteInvalid,
        if used_up {
            "This invite has been used up"
        } else {
            "This invite has expired"
        },
    ))
}

/// Public preview (no auth): the space's name, icon and member count.
pub async fn preview(
    State(state): State<Arc<AppState>>,
    Path(code): Path<String>,
) -> ApiResult<Json<Invite>> {
    Ok(Json(invite_preview(&state, &code).await?))
}

/// A usable invite as shown to anyone with the code; `INVITE_INVALID` otherwise (also when its
/// space is gone). Shared with the invite web page.
pub(super) async fn invite_preview(state: &AppState, code: &str) -> ApiResult<Invite> {
    let row = usable_invite(state, code).await?;
    let cache = state.cache();
    if row
        .space_id
        .is_some_and(|id| !cache.spaces.contains_key(&id))
    {
        return Err(invite_invalid());
    }
    // Anyone holding the link sees where it leads, not who made it or how much it was used.
    Ok(Invite {
        creator_id: None,
        max_uses: None,
        uses: 0,
        ..to_wire(row, &cache)
    })
}

/// Joins the invite's space and returns it as in `ready`. Already being a member is not an error
/// and does not use up the invite.
pub async fn join(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(code): Path<String>,
) -> ApiResult<Json<SpaceSnapshot>> {
    let row = usable_invite(&state, &code).await?;
    let space_id = row.space_id.ok_or_else(|| {
        Error::new(
            ErrorCode::InviteInvalid,
            "This invite is only for creating an account",
        )
    })?;
    // Like kicks and bans, which hold it too: otherwise a ban between the check below and the
    // insert would let the banned user in, and its cache update would hide the membership.
    let _writes = state.writes.lock().await;
    if let Some(snapshot) = existing_member_snapshot(&state, space_id, auth.user_id) {
        return Ok(Json(snapshot));
    }
    if db::spaces::is_banned(&state.db.read, space_id, auth.user_id).await? {
        return Err(Error::new(
            ErrorCode::Banned,
            "You are banned from this space",
        ));
    }

    let now = now_ms();
    let mut tx = state.db.write.begin().await?;
    if db::invites::take_use(&mut tx, &code, now).await?.is_none() {
        return Err(invite_invalid());
    }
    match db::spaces::insert_member(&mut tx, space_id, auth.user_id, now).await {
        // Already a member after all (the cache was behind); the use is not counted.
        Err(sqlx::Error::Database(err)) if err.is_unique_violation() => {
            drop(tx);
            return existing_member_snapshot(&state, space_id, auth.user_id)
                .map(Json)
                .ok_or_else(|| Error::internal("member missing from the cache after joining"));
        }
        result => result?,
    }
    tx.commit().await?;

    let (snapshot, member) = {
        let mut cache = state.cache_mut();
        cache.insert_member(space_id, auth.user_id, now);
        (
            cache.space_snapshot(space_id, auth.user_id),
            cache.member(space_id, auth.user_id),
        )
    };
    let snapshot = snapshot.ok_or_else(invite_invalid)?;
    state.publish(
        ServerEvent::SpaceCreate(Box::new(snapshot.clone())),
        Audience::User(auth.user_id),
    );
    if let Some(member) = member {
        state.publish_except(
            ServerEvent::MemberAdd(member),
            Audience::space(space_id),
            auth.user_id,
        );
        super::bots::happened(&state, space_id, auth.user_id, Happened::Joined);
    }
    presence::joined_space(&state, space_id, auth.user_id);
    Ok(Json(snapshot))
}

fn existing_member_snapshot(state: &AppState, space_id: Id, user_id: Id) -> Option<SpaceSnapshot> {
    let cache = state.cache();
    if cache.is_member(space_id, user_id) {
        cache.space_snapshot(space_id, user_id)
    } else {
        None
    }
}

/// The creator, members with `MANAGE_INVITES`, or (for instance-only invites) instance admins.
pub async fn delete(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(code): Path<String>,
) -> ApiResult<StatusCode> {
    let not_found = || Error::not_found("invite");
    if !invites::is_valid_code(&code) {
        return Err(not_found());
    }
    let row = db::invites::get(&state.db.read, &code)
        .await?
        .ok_or_else(not_found)?;
    {
        let cache = state.cache();
        let allowed = row.creator_id == Some(auth.user_id)
            || match row.space_id {
                Some(space_id) => {
                    let perms = space_permissions(&cache, space_id, auth.user_id)
                        .map_err(|_| not_found())?;
                    perms.contains(Permissions::MANAGE_INVITES)
                }
                None => cache.is_instance_admin(auth.user_id),
            };
        if !allowed {
            return Err(Error::missing_permission("MANAGE_INVITES"));
        }
    }
    if db::invites::delete(&state.db.write, &code).await? {
        if let Some(space_id) = row.space_id {
            let mut conn = state.db.write.acquire().await?;
            super::audit::record(
                &mut conn,
                &state,
                space_id,
                auth.user_id,
                AuditAction::InviteRevoke,
                None,
                serde_json::json!({ "code": code }),
            )
            .await?;
        }
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found())
    }
}
