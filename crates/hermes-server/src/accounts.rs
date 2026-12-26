//! Deleting accounts (#87, #89): an account is first *deactivated* for
//! `accounts.deletion_grace_days`, during which signing in can restore it, and then *purged*.
//!
//! A deactivated account keeps every row (memberships, roles, friends, blocks, device keys and its
//! name), but the cache leaves it out of spaces, friend lists and blocks and shows it to others as
//! "Deactivated account" ([`crate::state::deactivated`]).
//!
//! Every function here but [`purge_due`] expects the caller to hold [`AppState::writes`].

use std::collections::HashMap;

use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::ChannelKind;
use sqlx::Row as _;

use crate::db;
use crate::gateway::bus::Audience;
use crate::state::{AppState, deactivated, load_from_db};
use crate::time::now_ms;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// When an account deleted at `requested_at` goes for good.
pub fn deletes_at(requested_at: i64, grace_days: u32) -> i64 {
    requested_at.saturating_add(i64::from(grace_days).saturating_mul(DAY_MS))
}

/// The spaces `user_id` is a member of, as the cache has them.
fn member_spaces(state: &AppState, user_id: Id) -> Vec<Id> {
    state
        .cache()
        .spaces
        .values()
        .filter(|s| s.members.contains_key(&user_id))
        .map(|s| s.space.id)
        .collect()
}

/// Signs out every session of `user_id`; returns their IDs.
async fn sign_out_everywhere(state: &AppState, user_id: Id) -> Result<Vec<Id>, sqlx::Error> {
    let sessions: Vec<Id> = db::auth::list_sessions(&state.db.read, user_id)
        .await?
        .iter()
        .map(|s| s.id)
        .collect();
    crate::api::devices::revoke_sessions(state, &sessions).await?;
    Ok(sessions)
}

/// The bots of `owner`.
fn bots_of(state: &AppState, owner: Id) -> Vec<Id> {
    (state.cache().bots.iter())
        .filter(|(_, b)| b.owner == owner)
        .map(|(id, _)| *id)
        .collect()
}

/// Disconnects the bots of someone whose account is no longer in use. Their tokens stay, but
/// do nothing until the account is back ([`crate::state::Cache::bot_active`]).
pub async fn stop_bots(state: &AppState, owner: Id) -> Result<(), sqlx::Error> {
    for bot in bots_of(state, owner) {
        let sessions = db::auth::list_sessions(&state.db.read, bot).await?;
        let sessions: Vec<Id> = sessions.iter().map(|s| s.id).collect();
        state.revoke_sessions(&sessions);
    }
    Ok(())
}

/// Starts the grace period: signs the account out everywhere and hides it, keeping its rows.
pub async fn deactivate(
    state: &AppState,
    user_id: Id,
    delete_messages: bool,
    now: i64,
) -> Result<(), sqlx::Error> {
    let spaces = member_spaces(state, user_id);
    let sessions = sign_out_everywhere(state, user_id).await?;
    let id = user_id.to_i64();
    let mut tx = state.db.write.begin().await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE users SET deletion_requested_at = ?, delete_messages_on_purge = ? WHERE id = ?",
    )
    .bind(now)
    .bind(delete_messages)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let (user, audience, others) = {
        let mut cache = state.cache_mut();
        // Who knew the profile, before it leaves their spaces and friend lists.
        let audience = cache.profile_audience(user_id);
        for space in &spaces {
            cache.remove_member(*space, user_id);
        }
        let others: Vec<Id> = cache
            .relationships
            .remove(&user_id)
            .map(|list| list.into_keys().collect())
            .unwrap_or_default();
        for other in &others {
            if let Some(list) = cache.relationships.get_mut(other) {
                list.remove(&user_id);
            }
        }
        cache.blocks.remove(&user_id);
        for list in cache.blocks.values_mut() {
            list.remove(&user_id);
        }
        let user = cache.users.get_mut(&user_id).map(|cached| {
            cached.deletion_requested_at = Some(now);
            deactivated(&mut cached.user);
            cached.user.clone()
        });
        (user, audience, others)
    };
    state.revoke_sessions(&sessions);
    stop_bots(state, user_id).await?;
    for space in spaces {
        crate::api::members::publish_removal(state, space, user_id);
    }
    for other in others {
        state.publish(
            ServerEvent::RelationshipRemove { user_id },
            Audience::User(other),
        );
    }
    if let Some(user) = user {
        state.publish(
            ServerEvent::UserUpdate(user),
            Audience::Users(audience.into_iter().filter(|&u| u != user_id).collect()),
        );
    }
    Ok(())
}

/// Ends the grace period early: everything is as before the deletion.
pub async fn restore(state: &AppState, user_id: Id) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE users SET deletion_requested_at = NULL, delete_messages_on_purge = 0 WHERE id = ?",
    )
    .bind(user_id.to_i64())
    .execute(&state.db.write)
    .await?;
    // Rare enough to reload everything and take this account's part, instead of a query per
    // table that would have to match the startup load.
    let fresh = load_from_db(&state.db).await?;
    let (spaces, others) = {
        let mut cache = state.cache_mut();
        if let Some(user) = fresh.users.get(&user_id) {
            cache.users.insert(user_id, user.clone());
        }
        let mut spaces = Vec::new();
        for (space_id, space) in &fresh.spaces {
            if let (Some(member), Some(live)) =
                (space.members.get(&user_id), cache.spaces.get_mut(space_id))
            {
                live.members.insert(user_id, member.clone());
                spaces.push(*space_id);
            }
        }
        let mut others = Vec::new();
        if let Some(list) = fresh.relationships.get(&user_id) {
            for (&other, &relationship) in list {
                if !cache.users.contains_key(&other) {
                    continue;
                }
                cache
                    .relationships
                    .entry(user_id)
                    .or_default()
                    .insert(other, relationship);
                cache
                    .relationships
                    .entry(other)
                    .or_default()
                    .insert(user_id, relationship);
                others.push(other);
            }
        }
        for (&by, list) in &fresh.blocks {
            if by == user_id {
                cache.blocks.insert(user_id, list.clone());
            } else if list.contains(&user_id) {
                cache.blocks.entry(by).or_default().insert(user_id);
            }
        }
        (spaces, others)
    };
    for space_id in spaces {
        let member = state.cache().member(space_id, user_id);
        if let Some(member) = member {
            state.publish_except(
                ServerEvent::MemberAdd(member),
                Audience::space(space_id),
                user_id,
            );
        }
    }
    for other in others {
        let relationship = state.cache().relationship(other, user_id);
        if let Some(relationship) = relationship {
            state.publish(
                ServerEvent::RelationshipUpdate(relationship),
                Audience::User(other),
            );
        }
    }
    let (user, audience) = {
        let cache = state.cache();
        (
            cache.users.get(&user_id).map(|u| u.user.clone()),
            cache.profile_audience(user_id),
        )
    };
    if let Some(user) = user {
        state.publish(
            ServerEvent::UserUpdate(user),
            Audience::Users(audience.into_iter().filter(|&u| u != user_id).collect()),
        );
    }
    Ok(())
}

/// Removes what identifies the person, for good. Messages stay under a nameless account unless
/// asked to go too, as other people's conversations would otherwise lose their sense.
pub async fn purge(
    state: &AppState,
    user_id: Id,
    delete_messages: bool,
) -> Result<(), sqlx::Error> {
    for bot in bots_of(state, user_id) {
        Box::pin(purge(state, bot, delete_messages)).await?;
    }
    let spaces = member_spaces(state, user_id);
    {
        let mut conn = state.db.write.acquire().await?;
        db::devices::revoke_account_device(&mut conn, user_id, "", now_ms()).await?;
    }
    crate::api::devices::devices_changed(state, user_id).await?;
    let sessions = sign_out_everywhere(state, user_id).await?;
    let groups: Vec<Id> = {
        let cache = state.cache();
        let group = |id: &Id| cache.channels[id].channel.kind == ChannelKind::GroupDm;
        cache.dm_ids(user_id).filter(group).collect()
    };
    for group in groups {
        crate::api::dms::take_out(state, group, user_id).await?;
    }

    let id = user_id.to_i64();
    let name = format!("deleted-{user_id}");
    let mut tx = state.db.write.begin().await?;
    for sql in [
        "DELETE FROM space_members WHERE user_id = ?",
        "DELETE FROM sessions WHERE user_id = ?",
        "DELETE FROM relationships WHERE user_low = ?1 OR user_high = ?1",
        "DELETE FROM user_blocks WHERE user_id = ?1 OR blocked_id = ?1",
        "DELETE FROM notification_settings WHERE user_id = ?",
        "DELETE FROM key_backups WHERE user_id = ?",
        "DELETE FROM email_codes WHERE user_id = ?",
        // The row stays, so its messages still say that a bot wrote them.
        "UPDATE bots SET public = 0, commands = '[]' WHERE user_id = ?",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
    }
    sqlx::query(
        "UPDATE users SET username = ?, display_name = NULL, status_text = NULL, bio = '', avatar_id = NULL,
           banner_id = NULL, email = NULL, password_hash = '!', password_kdf = NULL, disabled = 1, totp_secret = NULL,
           totp_pending = NULL, last_online_at = NULL, deletion_requested_at = NULL,
           delete_messages_on_purge = 0
         WHERE id = ?",
    )
    .bind(&name)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let mut by_channel: HashMap<Id, Vec<Id>> = HashMap::new();
    if delete_messages {
        let rows = sqlx::query(
            "UPDATE messages SET content = '', e2ee = NULL, deleted = 1, pinned = 0
             WHERE author_id = ? AND deleted = 0
               AND channel_id NOT IN (SELECT id FROM channels WHERE feed = 1)
             RETURNING id, channel_id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let mut all = Vec::with_capacity(rows.len());
        for row in rows {
            let message = Id::from_i64(row.try_get("id")?);
            all.push(message);
            by_channel
                .entry(Id::from_i64(row.try_get("channel_id")?))
                .or_default()
                .push(message);
        }
        db::messages::clear_deleted_extras_of(&mut tx, &all).await?;
    }
    let touched: Vec<Id> = by_channel.keys().copied().collect();
    let last = db::messages::refresh_last_message_ids(&mut tx, &touched).await?;
    tx.commit().await?;

    let user = {
        let mut cache = state.cache_mut();
        for space in &spaces {
            cache.remove_member(*space, user_id);
        }
        if let Some(others) = cache.relationships.remove(&user_id) {
            for other in others.keys() {
                if let Some(list) = cache.relationships.get_mut(other) {
                    list.remove(&user_id);
                }
            }
        }
        cache.blocks.remove(&user_id);
        for list in cache.blocks.values_mut() {
            list.remove(&user_id);
        }
        if let Some(bot) = cache.bots.get_mut(&user_id) {
            bot.public = false;
            bot.commands.clear();
        }
        cache.users.get_mut(&user_id).map(|cached| {
            cached.disabled = true;
            cached.deletion_requested_at = None;
            cached.user.username = name;
            cached.user.discriminator = None;
            cached.user.display_name = None;
            cached.user.avatar = None;
            cached.user.banner = None;
            cached.user.status_text = None;
            cached.user.clone()
        })
    };
    state.revoke_sessions(&sessions);
    for space in spaces {
        crate::api::members::publish_removal(state, space, user_id);
    }
    for (channel_id, mut ids) in by_channel {
        ids.sort();
        state.publish(
            ServerEvent::MessageDeleteBulk { ids, channel_id },
            Audience::Channel(channel_id),
        );
    }
    crate::messages::publish_last_messages(state, &last).await;
    if let Some(user) = user {
        let audience = state.cache().profile_audience(user_id);
        state.publish(
            ServerEvent::UserUpdate(user),
            Audience::Users(audience.into_iter().collect()),
        );
    }
    Ok(())
}

/// Purges every account whose grace period has passed by `now`; returns how many.
pub async fn purge_due(state: &AppState, now: i64) -> Result<usize, sqlx::Error> {
    let cutoff =
        now.saturating_sub(i64::from(state.config().accounts.deletion_grace_days) * DAY_MS);
    let due: Vec<(i64, bool)> = sqlx::query_as(
        "SELECT id, delete_messages_on_purge FROM users
         WHERE deletion_requested_at IS NOT NULL AND deletion_requested_at <= ?",
    )
    .bind(cutoff)
    .fetch_all(&state.db.read)
    .await?;
    let count = due.len();
    for (id, delete_messages) in due {
        let _writes = state.writes.lock().await;
        purge(state, Id::from_i64(id), delete_messages).await?;
        tracing::info!(user = %Id::from_i64(id), "purged a deleted account after its grace period");
    }
    Ok(count)
}
