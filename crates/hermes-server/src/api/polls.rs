//! Voting in polls and ending them. A poll is sent as part of its message.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::api::{NewPoll, VoteRequest};
use hermes_proto::gateway::{PollUpdate, ServerEvent};
use hermes_proto::id::Id;
use hermes_proto::models::Poll;
use hermes_proto::permissions::Permissions;

use super::messages::{checking_tx, live_message, target};
use super::validate::{self, Fields};
use super::{ApiResult, Error, Json, Path};
use crate::auth::Auth;
use crate::db;
use crate::gateway::bus::Audience;
use crate::ratelimit::Action;
use crate::state::AppState;
use crate::time::{SECOND_MS, now_ms};

/// The poll a message is sent with. The options of an encrypted one are inside its envelope.
pub fn new_poll(req: &NewPoll, sealed: bool) -> ApiResult<Poll> {
    let mut fields = Fields::new();
    let count = usize::from(req.count);
    if !(NewPoll::MIN_OPTIONS..=NewPoll::MAX_OPTIONS).contains(&count) {
        fields.add(
            "poll",
            format!(
                "must have {} to {} options",
                NewPoll::MIN_OPTIONS,
                NewPoll::MAX_OPTIONS
            ),
        );
    } else if sealed && !req.options.is_empty() {
        fields.add("poll", "options belong inside the encrypted message");
    } else if !sealed {
        let bad = |o: &String| {
            o.trim().is_empty()
                || o.chars().count() > NewPoll::MAX_OPTION_CHARS
                || o.chars().any(char::is_control)
        };
        if req.options.len() != count || req.options.iter().any(bad) {
            fields.add(
                "poll",
                format!(
                    "each option must be 1 to {} characters",
                    NewPoll::MAX_OPTION_CHARS
                ),
            );
        }
    }
    if req
        .duration_secs
        .is_some_and(|s| !(1..=NewPoll::MAX_DURATION_SECS).contains(&s))
    {
        fields.add("poll", "can last a year at most");
    }
    fields.finish()?;
    Ok(Poll {
        options: req.options.clone(),
        multiple: req.multiple,
        closes_at: req
            .duration_secs
            .map(|s| now_ms() + i64::from(s) * SECOND_MS),
        votes: vec![0; count],
        voters: 0,
        mine: Vec::new(),
    })
}

/// Anyone who can read the poll. The choices replace those made before; none takes them back.
pub async fn vote(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel_id, message_id)): Path<(Id, Id)>,
    Json(req): Json<VoteRequest>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::React)?;
    target(
        &state.cache(),
        channel_id,
        auth.user_id,
        Permissions::VIEW_CHANNEL,
    )?;
    let mut choices = req.choices;
    choices.sort_unstable();
    choices.dedup();
    let mut tx = checking_tx(&state).await?;
    live_message(&mut *tx, channel_id, message_id).await?;
    let poll = poll_of(&mut tx, message_id, auth.user_id).await?;
    if poll.closed(now_ms()) {
        return Err(Error::bad_request("This poll has ended"));
    }
    if choices.iter().any(|&c| usize::from(c) >= poll.votes.len()) {
        return Err(validate::field_error("choices", "are not in this poll"));
    }
    if choices.len() > 1 && !poll.multiple {
        return Err(validate::field_error("choices", "only one is allowed"));
    }
    if choices != poll.mine {
        db::polls::set_votes(&mut tx, message_id, auth.user_id, &choices).await?;
        let poll = poll_of(&mut tx, message_id, auth.user_id).await?;
        tx.commit().await?;
        publish(&state, channel_id, message_id, poll, auth.user_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The author, or `MANAGE_MESSAGES`.
pub async fn close(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel_id, message_id)): Path<(Id, Id)>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, Action::Edit)?;
    let t = target(
        &state.cache(),
        channel_id,
        auth.user_id,
        Permissions::VIEW_CHANNEL,
    )?;
    let mut tx = checking_tx(&state).await?;
    let row = live_message(&mut *tx, channel_id, message_id).await?;
    if row.author_id != auth.user_id {
        t.require(Permissions::MANAGE_MESSAGES)?;
    }
    let mut poll = poll_of(&mut tx, message_id, auth.user_id).await?;
    let now = now_ms();
    if !poll.closed(now) {
        db::polls::close(&mut *tx, message_id, now).await?;
        tx.commit().await?;
        poll.closes_at = Some(now);
        publish(&state, channel_id, message_id, poll, auth.user_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn poll_of(conn: &mut sqlx::SqliteConnection, message: Id, viewer: Id) -> ApiResult<Poll> {
    let mut found = db::polls::of_messages(conn, &[message], viewer).await?;
    let (_, poll) = found.pop().ok_or_else(|| Error::not_found("poll"))?;
    Ok(poll)
}

/// Everyone gets the numbers; what I chose goes only to my own sessions.
fn publish(state: &AppState, channel_id: Id, message_id: Id, poll: Poll, voter: Id) {
    let mut update = PollUpdate {
        message_id,
        channel_id,
        votes: poll.votes,
        voters: poll.voters,
        closes_at: poll.closes_at,
        mine: None,
    };
    state.publish_except(
        ServerEvent::PollUpdate(update.clone()),
        Audience::Channel(channel_id),
        voter,
    );
    update.mine = Some(poll.mine);
    state.publish(ServerEvent::PollUpdate(update), Audience::User(voter));
}
