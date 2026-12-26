//! Reporting a message to whoever moderates it. The server cannot read encrypted messages, so a
//! report holds what the reporter chose to show.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::api::ReportRequest;
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::Report;
use hermes_proto::permissions::Permissions;

use super::{ApiResult, Error, Json, Path, perms, validate};
use crate::auth::Auth;
use crate::db;
use crate::gateway::bus::Audience;
use crate::ratelimit::Action;
use crate::state::AppState;
use crate::time::now_ms;

const REPORTS_SHOWN: i64 = 200;

pub async fn create(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel_id, message_id)): Path<(Id, Id)>,
    Json(req): Json<ReportRequest>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::Report)?;
    let reason = validate::name(&req.reason, (1, ReportRequest::MAX_REASON_CHARS))
        .map_err(|problem| validate::field_error("reason", problem))?;
    if req.excerpt.chars().count() > ReportRequest::MAX_EXCERPT_CHARS {
        return Err(validate::field_error("excerpt", "is too long"));
    }
    let space = {
        let cache = state.cache();
        perms::channel(&cache, channel_id, auth.user_id)?
            .channel
            .space_id
    };
    let message = db::messages::get(&state.db.read, channel_id, message_id)
        .await?
        .ok_or_else(|| Error::not_found("message"))?;
    let report = db::moderation::NewReport {
        id: state.ids.next(),
        space_id: space,
        channel_id,
        message_id,
        reporter_id: auth.user_id,
        author_id: message.author_id,
        reason: &reason,
        excerpt: &req.excerpt,
        created_at: now_ms(),
    };
    db::moderation::insert_report(&state.db.write, &report).await?;
    if let Some(space_id) = space {
        if let Some(cached) = state.cache_mut().spaces.get_mut(&space_id) {
            cached.reports.insert(report.id, channel_id);
        }
        tell_moderators(&state, space_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `MANAGE_MESSAGES`. Newest first.
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(space_id): Path<Id>,
) -> ApiResult<Json<Vec<Report>>> {
    perms::require_space(
        &state.cache(),
        space_id,
        auth.user_id,
        Permissions::MANAGE_MESSAGES,
    )?;
    let mut reports =
        db::moderation::reports(&state.db.read, Some(space_id), REPORTS_SHOWN).await?;
    let cache = state.cache();
    reports.retain(|r| cache.report_is_for(r.channel_id, auth.user_id));
    Ok(Json(reports))
}

/// Tells a server's moderators who are here how many reports wait for them.
fn tell_moderators(state: &AppState, space_id: Id) {
    let audience = Audience::Space(space_id, Permissions::MANAGE_MESSAGES, None);
    let counts: Vec<(Id, u32)> = {
        let cache = state.cache();
        (audience.resolve(&cache, &state.gateway).into_iter())
            .map(|user| (user, cache.open_reports(space_id, user)))
            .collect()
    };
    for (user, open) in counts {
        state.publish(
            ServerEvent::ReportsOpen { space_id, open },
            Audience::User(user),
        );
    }
}

/// `MANAGE_MESSAGES`: dealt with.
pub async fn resolve(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((space_id, report)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    perms::require_space(
        &state.cache(),
        space_id,
        auth.user_id,
        Permissions::MANAGE_MESSAGES,
    )?;
    let about = db::moderation::report_channel(&state.db.read, space_id, report).await?;
    if !about.is_some_and(|channel| state.cache().report_is_for(channel, auth.user_id))
        || !db::moderation::delete_report(&state.db.write, Some(space_id), report).await?
    {
        return Err(Error::not_found("report"));
    }
    if let Some(cached) = state.cache_mut().spaces.get_mut(&space_id) {
        cached.reports.remove(&report);
    }
    tell_moderators(&state, space_id);
    Ok(StatusCode::NO_CONTENT)
}

/// Reports from DMs, which no server moderates: for instance admins.
pub(super) async fn list_unowned(state: &AppState) -> ApiResult<Vec<Report>> {
    Ok(db::moderation::reports(&state.db.read, None, REPORTS_SHOWN).await?)
}

/// Deletes a DM report.
pub(super) async fn resolve_unowned(state: &AppState, report: Id) -> ApiResult<()> {
    db::moderation::delete_report(&state.db.write, None, report).await?;
    Ok(())
}
