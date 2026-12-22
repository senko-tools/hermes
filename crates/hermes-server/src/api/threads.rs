//! Threads: replies to one message, beside its channel. A thread is a channel with the ID of that
//! message; sending, history, read marks and the rest work as in any channel.

use std::sync::Arc;

use axum::extract::State;
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::{Channel, ChannelKind, ReadState, Thread, ThreadListing};
use hermes_proto::permissions::Permissions;

use super::messages::{live_message, target};
use super::{ApiResult, Error, Json, Path};
use crate::auth::Auth;
use crate::db;
use crate::gateway::bus::Audience;
use crate::messages;
use crate::ratelimit::Action;
use crate::state::AppState;
use crate::time::now_ms;

/// How many a channel's list shows, those written in last first.
const LISTED: usize = 100;

/// The thread of a message, started now if there is none yet.
pub async fn open(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((channel_id, message_id)): Path<(Id, Id)>,
) -> ApiResult<Json<Thread>> {
    let read = Permissions::VIEW_CHANNEL | Permissions::READ_HISTORY;
    let space_id = {
        let cache = state.cache();
        let t = target(&cache, channel_id, auth.user_id, read)?;
        if let Some(thread) = cache.thread(message_id)
            && thread.channel.parent_id == Some(channel_id)
        {
            return Ok(Json(thread));
        }
        match t.space_id {
            Some(space) if t.kind == ChannelKind::Text => space,
            _ => {
                return Err(Error::bad_request(
                    "Only a server's text channels have threads",
                ));
            }
        }
    };
    state.throttle(auth.user_id, Action::Edit)?;
    let _writes = state.writes.lock().await;
    let channel = {
        let cache = state.cache();
        // Someone else was first.
        if let Some(thread) = cache.thread(message_id)
            && thread.channel.parent_id == Some(channel_id)
        {
            return Ok(Json(thread));
        }
        target(
            &cache,
            channel_id,
            auth.user_id,
            read | Permissions::SEND_MESSAGES,
        )?;
        Channel {
            id: message_id,
            space_id: Some(space_id),
            kind: ChannelKind::Thread,
            parent_id: Some(channel_id),
            name: None,
            topic: None,
            position: 0,
            bitrate: None,
            user_limit: None,
            slowmode_secs: 0,
            overrides: Vec::new(),
            recipients: Vec::new(),
            owner_id: None,
            last_message_id: None,
            request: false,
        }
    };
    let mut tx = state.db.write.begin_with("BEGIN IMMEDIATE").await?;
    let root = live_message(&mut *tx, channel_id, message_id).await?;
    db::spaces::insert_channel(&mut tx, &channel, now_ms()).await?;
    // Whoever has a read mark follows the thread: the message's author and whoever started it.
    let mut followers = vec![root.author_id, auth.user_id];
    followers.dedup();
    for &user in &followers {
        db::messages::set_read(&mut *tx, user, message_id, message_id).await?;
    }
    tx.commit().await?;
    state
        .cache_mut()
        .insert_channel(channel.clone(), Vec::new());
    let thread = Thread {
        channel,
        messages: 0,
    };
    state.publish(
        ServerEvent::ThreadUpdate(thread.clone()),
        Audience::Channel(channel_id),
    );
    for user in followers {
        let mark = ReadState {
            channel_id: message_id,
            last_read_id: message_id,
            mention_count: 0,
        };
        state.publish(ServerEvent::ReadStateUpdate(mark), Audience::User(user));
    }
    Ok(Json(thread))
}

/// A thread by its own ID, for a client that was not told of an old one.
pub async fn get(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(thread_id): Path<Id>,
) -> ApiResult<Json<Thread>> {
    let cache = state.cache();
    target(&cache, thread_id, auth.user_id, Permissions::VIEW_CHANNEL)?;
    let thread = cache
        .thread(thread_id)
        .ok_or_else(|| Error::not_found("thread"))?;
    Ok(Json(thread))
}

/// The threads of a channel with the message each starts from.
pub async fn list(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(channel_id): Path<Id>,
) -> ApiResult<Json<Vec<ThreadListing>>> {
    let threads = {
        let cache = state.cache();
        let read = Permissions::VIEW_CHANNEL | Permissions::READ_HISTORY;
        target(&cache, channel_id, auth.user_id, read)?;
        let mut threads: Vec<Thread> = cache
            .threads_of(channel_id)
            .filter(|t| t.messages > 0)
            .collect();
        threads.sort_by_key(|t| std::cmp::Reverse(t.channel.last_message_id));
        threads.truncate(LISTED);
        threads
    };
    let ids: Vec<Id> = threads.iter().map(|t| t.channel.id).collect();
    let rows = db::messages::by_ids(&state.db.read, channel_id, &ids).await?;
    let mut roots = messages::to_wire(&state, rows, auth.user_id).await?;
    let listed = threads
        .into_iter()
        .filter_map(|thread| {
            let at = roots.iter().position(|m| m.id == thread.channel.id)?;
            let root = roots.swap_remove(at);
            Some(ThreadListing { thread, root })
        })
        .collect();
    Ok(Json(listed))
}
