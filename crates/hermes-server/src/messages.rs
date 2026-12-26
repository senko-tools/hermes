//! Messages beyond plain SQL: building wire [`Message`]s, deciding which mentions count and who
//! they notify, and slowmode (PLAN.md sections 7.4, 8 and 10).

use std::collections::HashMap;
use std::sync::Mutex;

use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::{
    Attachment, ChannelKind, Mentions, Message, MessageRef, Poll, ReactionSummary, Status,
    ThreadSummary, User,
};
use hermes_proto::permissions::Permissions;

use crate::db;
use crate::db::messages::MessageRow;
use crate::gateway::bus::Audience;
use crate::state::{AppState, Cache, ChannelState};
use crate::time::SECOND_MS;
use hermes_proto::e2ee::{Envelope, MessageLock};

/// After deletions (see [`db::messages::refresh_last_message_ids`]): the cache takes the new
/// `last_message_id`s, and the channels whose value changed go out as `ChannelUpdate`, so clients
/// drop an unread mark left by a deleted message. A DM goes to each recipient who has it open,
/// as they see it.
pub async fn publish_last_messages(state: &AppState, changes: &[(Id, Option<Id>)]) {
    // Somebody may write while this runs, and nothing but the cache would know that their message
    // is the last: what changed there since it was looked at is looked at again.
    let mut left: Vec<Id> = changes.iter().map(|c| c.0).collect();
    for _ in 0..5 {
        if left.is_empty() {
            return;
        }
        let before = noted(&state.cache(), &left);
        let now = db::messages::last_message_ids(&state.db.read, &left).await;
        let now = match now {
            Ok(now) => now,
            Err(err) => {
                tracing::warn!("could not look up the last messages: {err}");
                return;
            }
        };
        left = take_last_messages(state, &now, &before).await;
    }
}

type Noted = HashMap<Id, (Option<Id>, u32)>;

fn noted(cache: &Cache, channels: &[Id]) -> Noted {
    let of = |id: &Id| Some((*id, cache.channels.get(id)?));
    let all = channels.iter().filter_map(of);
    all.map(|(id, c)| (id, (c.channel.last_message_id, c.messages)))
        .collect()
}

/// After old messages went: every thread's count as it is now.
pub async fn recount_threads(state: &AppState) {
    let threads: Vec<(Id, Option<Id>)> = {
        let cache = state.cache();
        let all = cache.channels.values().map(|c| &c.channel);
        all.filter(|c| c.kind == ChannelKind::Thread)
            .map(|c| (c.id, c.last_message_id))
            .collect()
    };
    publish_last_messages(state, &threads).await;
}

/// Returns the channels that changed meanwhile, for which nothing was done.
async fn take_last_messages(
    state: &AppState,
    changes: &[(Id, Option<Id>)],
    before: &Noted,
) -> Vec<Id> {
    let mut again = Vec::new();
    let same = |id: Id, c: &ChannelState| {
        before.get(&id) == Some(&(c.channel.last_message_id, c.messages))
    };
    let threads: Vec<Id> = {
        let cache = state.cache();
        let is_thread = |id: &Id| cache.thread(*id).is_some();
        changes.iter().map(|c| c.0).filter(is_thread).collect()
    };
    if !threads.is_empty() {
        let mut changed = Vec::new();
        match db::messages::counts(&state.db.read, &threads).await {
            Ok(counts) => {
                let mut cache = state.cache_mut();
                for id in &threads {
                    let count = counts.iter().find(|(c, _)| c == id).map_or(0, |c| c.1);
                    let last = changes.iter().find(|(c, _)| c == id).and_then(|c| c.1);
                    let Some(thread) = cache.channels.get_mut(id) else {
                        continue;
                    };
                    if !same(*id, thread) {
                        again.push(*id);
                    } else if (thread.channel.last_message_id, thread.messages) != (last, count) {
                        thread.messages = count;
                        thread.channel.last_message_id = last;
                        changed.push(*id);
                    }
                }
            }
            Err(err) => tracing::warn!("could not count the messages of threads: {err}"),
        }
        for id in changed {
            publish_thread(state, id);
        }
    }

    let mut events = Vec::new();
    {
        let mut cache = state.cache_mut();
        for &(channel_id, last) in changes {
            let Some(cached) = cache.channels.get_mut(&channel_id) else {
                continue;
            };
            if cached.channel.last_message_id == last || threads.contains(&channel_id) {
                continue;
            }
            if !same(channel_id, cached) {
                again.push(channel_id);
                continue;
            }
            cached.channel.last_message_id = last;
            if !cached.channel.kind.is_private() {
                events.push((
                    ServerEvent::ChannelUpdate(cached.channel.clone()),
                    Audience::Channel(channel_id),
                ));
                continue;
            }
            let open: Vec<Id> = cached
                .recipient_ids
                .iter()
                .copied()
                .filter(|u| cached.closed.binary_search(u).is_err())
                .collect();
            for user in open {
                if let Some(dm) = cache.dm_for(channel_id, user) {
                    events.push((ServerEvent::ChannelUpdate(dm), Audience::User(user)));
                }
            }
        }
    }
    for (event, audience) in events {
        state.publish(event, audience);
    }
    again
}

/// Tells those who see it how many messages a thread has now. Nothing for other channels.
pub fn publish_thread(state: &AppState, id: Id) {
    let thread = state.cache().thread(id);
    if let Some(thread) = thread {
        state.publish(ServerEvent::ThreadUpdate(thread), Audience::Channel(id));
    }
}

/// Length of [`MessageRef::excerpt`].
pub const EXCERPT_CHARS: usize = 100;

/// Builds wire messages as `viewer` sees them (`ReactionSummary::me`). `nonce` is left empty.
pub async fn to_wire(
    state: &AppState,
    rows: Vec<MessageRow>,
    viewer: Id,
) -> Result<Vec<Message>, sqlx::Error> {
    let all = Parts {
        files: true,
        reactions: true,
        mentions: true,
        poll: true,
    };
    parts_to_wire(state, rows, viewer, all).await
}

/// What messages can have besides their row. A message made just now is known not to have most
/// of them, so they are not looked up.
#[derive(Debug, Clone, Copy)]
pub struct Parts {
    pub files: bool,
    pub reactions: bool,
    pub mentions: bool,
    pub poll: bool,
}

/// [`to_wire`], looking up only `parts`.
pub async fn parts_to_wire(
    state: &AppState,
    rows: Vec<MessageRow>,
    viewer: Id,
    parts: Parts,
) -> Result<Vec<Message>, sqlx::Error> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let db = &state.db.read;
    let ids: Vec<Id> = rows.iter().map(|r| r.id).collect();
    let reply_ids: Vec<Id> = rows.iter().filter_map(|r| r.reply_to_id).collect();
    let replies = if reply_ids.is_empty() {
        Vec::new()
    } else {
        db::messages::reply_refs(db, &reply_ids).await?
    };
    // Grouped by message ID, so each row takes its own parts without scanning or cloning.
    let replies: HashMap<Id, (Id, String, bool)> = replies
        .into_iter()
        .map(|(id, author_id, content, deleted)| (id, (author_id, content, deleted)))
        .collect();
    let mut attachments: HashMap<Id, Vec<Attachment>> = HashMap::new();
    if parts.files {
        for (message_id, attachment) in db::messages::attachments(db, &ids).await? {
            attachments.entry(message_id).or_default().push(attachment);
        }
    }
    let mut reactions: HashMap<Id, Vec<ReactionSummary>> = HashMap::new();
    let counts = if parts.reactions {
        db::messages::reaction_counts(db, &ids, viewer).await?
    } else {
        Vec::new()
    };
    for c in counts {
        reactions
            .entry(c.message_id)
            .or_default()
            .push(ReactionSummary {
                emoji: c.emoji,
                count: c.count,
                me: c.me,
            });
    }
    let mut mentions: HashMap<Id, Mentions> = if parts.mentions {
        let found = db::messages::mentions(db, &ids).await?;
        found.into_iter().collect()
    } else {
        HashMap::new()
    };

    let mut polls: HashMap<Id, Poll> = if !parts.poll {
        HashMap::new()
    } else {
        let mut conn = db.acquire().await?;
        let found = db::polls::of_messages(&mut conn, &ids, viewer).await?;
        found.into_iter().collect()
    };

    let feed = {
        let cache = state.cache();
        rows.iter().any(|r| {
            let channel = cache.channels.get(&r.channel_id);
            channel.is_some_and(|c| c.channel.kind == ChannelKind::Feed)
        })
    };
    let mut posters: HashMap<Id, (Id, String)> = if feed {
        let found = db::webhooks::posters(db, &ids).await?;
        found
            .into_iter()
            .map(|(m, w, name)| (m, (w, name)))
            .collect()
    } else {
        HashMap::new()
    };

    let cache = state.cache();
    Ok(rows
        .into_iter()
        .map(|r| Message {
            id: r.id,
            channel_id: r.channel_id,
            webhook: posters.contains_key(&r.id),
            author: match posters.remove(&r.id) {
                Some((id, name)) => stand_in(id, name),
                None => author(&cache, r.author_id),
            },
            content: r.content,
            reply_to: r.reply_to_id.and_then(|reply_id| {
                let (author_id, content, deleted) = replies.get(&reply_id)?;
                Some(MessageRef {
                    id: reply_id,
                    author_id: *author_id,
                    excerpt: if *deleted {
                        String::new()
                    } else {
                        content.chars().take(EXCERPT_CHARS).collect()
                    },
                })
            }),
            edited_at: r.edited_at,
            deleted: r.deleted,
            pinned: r.pinned,
            kind: r.kind,
            attachments: attachments.remove(&r.id).unwrap_or_default(),
            reactions: reactions.remove(&r.id).unwrap_or_default(),
            mentions: mentions.remove(&r.id).unwrap_or_default(),
            poll: polls.remove(&r.id),
            thread: cache
                .thread(r.id)
                .filter(|t| t.messages > 0)
                .map(|t| ThreadSummary {
                    messages: t.messages,
                    last_message_id: t.channel.last_message_id,
                }),
            nonce: None,
            e2ee: e2ee_of(r.e2ee.as_deref()),
            lock: MessageLock::Plain,
            message_key: None,
            controls: Vec::new(),
        })
        .collect())
}

/// What is stored in `messages.e2ee`. It was checked when it was stored.
fn e2ee_of(stored: Option<&str>) -> Option<Envelope> {
    serde_json::from_str(stored?).ok()
}

/// The form of a message broadcast to everyone who can see it: without the nonce, and with
/// `ReactionSummary::me` false, because one payload is shared by all viewers (clients keep their
/// own `me` from `reaction_add` / `reaction_remove`).
pub fn broadcast_copy(message: &Message) -> Message {
    let mut message = message.clone();
    message.nonce = None;
    for reaction in &mut message.reactions {
        reaction.me = false;
    }
    if let Some(poll) = &mut message.poll {
        poll.mine.clear();
    }
    message
}

/// The cached user, or a placeholder (users are never deleted in v1, so this should not happen).
fn author(cache: &Cache, user_id: Id) -> User {
    let user = cache.users.get(&user_id);
    user.map_or_else(|| stand_in(user_id, "unknown".into()), |u| u.user.clone())
}

/// An author who is no account.
fn stand_in(id: Id, name: String) -> User {
    User {
        id,
        username: name,
        discriminator: None,
        display_name: None,
        avatar: None,
        status_text: None,
        banner: None,
        bot: None,
    }
}

/// The mentions of a message that count, and the users whose mention count goes up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedMentions {
    pub mentions: Mentions,
    /// Sorted; never the author; only users who can see the channel.
    pub notify: Vec<Id>,
}

/// Which mentions in `content` count when written by `author_id` with `perms` in the channel:
/// `@everyone`/`@here` need `MENTION_EVERYONE`; roles must be mentionable unless the author has
/// `MENTION_EVERYONE`; user mentions must name existing users. `@here` notifies only users who
/// are online (not invisible).
pub fn resolve_mentions(
    cache: &Cache,
    channel_id: Id,
    author_id: Id,
    perms: Permissions,
    raw: Mentions,
) -> ResolvedMentions {
    let Some(channel) = cache.channels.get(&channel_id) else {
        return ResolvedMentions::default();
    };
    let can_everyone = perms.contains(Permissions::MENTION_EVERYONE);
    let space = channel
        .channel
        .space_id
        .and_then(|id| cache.spaces.get(&id));
    let mentions = Mentions {
        users: raw
            .users
            .into_iter()
            .filter(|id| cache.users.contains_key(id))
            .collect(),
        roles: raw
            .roles
            .into_iter()
            .filter(|&id| {
                space
                    .and_then(|s| s.role(id))
                    .is_some_and(|r| !r.is_everyone() && (r.mentionable || can_everyone))
            })
            .collect(),
        everyone: raw.everyone && can_everyone,
        here: raw.here && can_everyone,
    };
    if mentions.is_empty() {
        return ResolvedMentions::default();
    }

    let viewers: Vec<Id> = match space {
        Some(space) => space
            .members
            .keys()
            .copied()
            .filter(|&user_id| {
                cache
                    .channel_permissions(channel_id, user_id)
                    .contains(Permissions::VIEW_CHANNEL)
            })
            .collect(),
        None => channel.recipient_ids.clone(),
    };
    let online = |user_id: &Id| {
        cache
            .presences
            .get(user_id)
            .is_some_and(|p| p.visible_status() != Status::Offline)
    };
    let has_mentioned_role = |user_id: &Id| {
        space
            .and_then(|s| s.members.get(user_id))
            .is_some_and(|m| m.role_ids.iter().any(|r| mentions.roles.contains(r)))
    };
    let mut notify: Vec<Id> = viewers
        .into_iter()
        .filter(|&user_id| user_id != author_id)
        .filter(|user_id| {
            mentions.everyone
                || (mentions.here && online(user_id))
                || mentions.users.contains(user_id)
                || has_mentioned_role(user_id)
        })
        .collect();
    notify.sort();
    ResolvedMentions { mentions, notify }
}

/// Last send time per `(channel, user)` for slowmode. Runtime only.
#[derive(Debug, Default)]
pub struct Slowmode(Mutex<HashMap<(Id, Id), i64>>);

/// Entries older than the longest slowmode are dropped once the map grows this large.
const SLOWMODE_PRUNE_AT: usize = 10_000;
/// The longest slow mode any config allows, so no entry still in use is dropped.
const MAX_SLOWMODE_MS: i64 = crate::config::MAX_SLOWMODE_MINUTES_CEILING as i64 * 60 * SECOND_MS;

impl Slowmode {
    /// Records a send at `now` if the user may send in the channel; otherwise returns how many
    /// milliseconds they still have to wait.
    pub fn try_send(&self, channel_id: Id, user_id: Id, secs: u32, now: i64) -> Result<(), u64> {
        let mut last_sent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let wait = i64::from(secs) * SECOND_MS;
        if let Some(&last) = last_sent.get(&(channel_id, user_id)) {
            let elapsed = now - last;
            if elapsed < wait {
                return Err((wait - elapsed) as u64);
            }
        }
        if last_sent.len() >= SLOWMODE_PRUNE_AT {
            last_sent.retain(|_, &mut last| now - last < MAX_SLOWMODE_MS);
        }
        last_sent.insert((channel_id, user_id), now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slowmode_waits_per_channel_and_user() {
        let s = Slowmode::default();
        let (c1, c2, u1, u2) = (Id(1), Id(2), Id(10), Id(11));
        assert_eq!(s.try_send(c1, u1, 10, 1_000), Ok(()));
        assert_eq!(s.try_send(c1, u1, 10, 4_000), Err(7_000));
        assert_eq!(s.try_send(c2, u1, 10, 4_000), Ok(()));
        assert_eq!(s.try_send(c1, u2, 10, 4_000), Ok(()));
        assert_eq!(s.try_send(c1, u1, 10, 11_000), Ok(()));
    }
}
