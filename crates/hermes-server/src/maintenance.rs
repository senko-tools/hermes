//! What the server tidies up by itself, once an hour.

use std::sync::Arc;
use std::time::Duration;

use hermes_proto::id::Id;

use crate::state::AppState;
use crate::time::now_ms;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const RETENTION_BATCH: i64 = 2000;
/// A nonce only has to outlive a client's retries.
const NONCE_KEEP_MS: i64 = DAY_MS;
/// The database from before an upgrade: as long as the nightly backups.
const UPGRADE_COPY_KEEP: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// An invite that has run out is kept this long, so its link can still say so.
const DEAD_INVITE_KEEP_MS: i64 = 7 * DAY_MS;

/// Sessions to end: unused for `limits.session_idle_days`, or beyond a person's
/// `limits.max_sessions_per_user`, least recently used first.
async fn expired_sessions(state: &AppState, now: i64) -> Result<Vec<Id>, sqlx::Error> {
    let config = state.config();
    let limits = &config.limits;
    let idle_days = i64::from(limits.session_idle_days);
    let cutoff = if idle_days == 0 {
        i64::MIN
    } else {
        now - idle_days * DAY_MS
    };
    let max = if limits.max_sessions_per_user == 0 {
        i64::MAX
    } else {
        i64::from(limits.max_sessions_per_user)
    };
    let rows = sqlx::query!(
        r#"SELECT id AS "id!" FROM (
             SELECT id, last_seen_at,
                    ROW_NUMBER() OVER (PARTITION BY user_id ORDER BY last_seen_at DESC) AS place
             FROM sessions WHERE user_id NOT IN (SELECT user_id FROM bots)
           ) WHERE last_seen_at < ? OR place > ?"#,
        cutoff,
        max
    )
    .fetch_all(&state.db.read)
    .await?;
    Ok(rows.into_iter().map(|r| Id::from_i64(r.id)).collect())
}

/// Deletes what `[privacy]` says is not to be kept, a batch at a time so that writers go on.
async fn retention(state: &AppState, now: i64) -> Result<(), sqlx::Error> {
    let config = state.config();
    let privacy = &config.privacy;
    let id_at = |days: u32| {
        hermes_proto::id::Id::min_at_unix_ms(
            u64::try_from(now - i64::from(days) * DAY_MS).unwrap_or(0),
        )
        .to_i64()
    };
    let batched = async |sql: &'static str, cutoff: i64| -> Result<u64, sqlx::Error> {
        let mut all = 0;
        loop {
            let done = sqlx::query(sql)
                .bind(cutoff)
                .bind(RETENTION_BATCH)
                .execute(&state.db.write)
                .await?;
            all += done.rows_affected();
            if done.rows_affected() < RETENTION_BATCH as u64 {
                return Ok(all);
            }
        }
    };
    let mut gone = 0;
    if privacy.message_retention_days > 0 {
        gone = batched(
            "DELETE FROM messages WHERE id IN (SELECT id FROM messages WHERE id < ? LIMIT ?)",
            id_at(privacy.message_retention_days),
        )
        .await?;
    }
    if privacy.deleted_message_retention_days > 0 {
        batched(
            "DELETE FROM messages WHERE id IN
               (SELECT id FROM messages WHERE deleted = 1 AND id < ? LIMIT ?)",
            id_at(privacy.deleted_message_retention_days),
        )
        .await?;
    }
    if privacy.message_retention_days > 0 || privacy.deleted_message_retention_days > 0 {
        let changed = crate::db::messages::refresh_stale_last_message_ids(&state.db.write).await?;
        crate::messages::publish_last_messages(state, &changed).await;
        if gone > 0 {
            crate::messages::recount_threads(state).await;
        }
    }
    if privacy.audit_retention_days > 0 {
        batched(
            "DELETE FROM audit_log WHERE id IN (SELECT id FROM audit_log WHERE id < ? LIMIT ?)",
            id_at(privacy.audit_retention_days),
        )
        .await?;
    }
    Ok(())
}

/// What is left of a person in a server they are no longer in. Found without holding up anyone who
/// writes, and gone a batch at a time.
async fn forget_read_states(state: &AppState) -> Result<(), sqlx::Error> {
    let left: Vec<i64> = sqlx::query_scalar(
        "SELECT r.rowid FROM read_states r CROSS JOIN channels c ON c.id = r.channel_id
         WHERE c.space_id IS NOT NULL AND NOT EXISTS (
           SELECT 1 FROM space_members m WHERE m.space_id = c.space_id AND m.user_id = r.user_id
         )",
    )
    .fetch_all(&state.db.read)
    .await?;
    for some in left.chunks(RETENTION_BATCH as usize) {
        let ids = serde_json::to_string(some).unwrap_or_default();
        // Looked at again: they may have come back meanwhile.
        sqlx::query(
            "DELETE FROM read_states WHERE rowid IN (SELECT value FROM json_each(?))
               AND NOT EXISTS (
                 SELECT 1 FROM channels c JOIN space_members m ON m.space_id = c.space_id
                 WHERE c.id = read_states.channel_id AND m.user_id = read_states.user_id
               )",
        )
        .bind(ids)
        .execute(&state.db.write)
        .await?;
    }
    Ok(())
}

/// One round of tidying.
pub async fn run(state: &AppState, now: i64) -> Result<(), sqlx::Error> {
    let nonces = now - NONCE_KEEP_MS;
    sqlx::query!("DELETE FROM message_nonces WHERE created_at < ?", nonces)
        .execute(&state.db.write)
        .await?;
    let invites = now - DEAD_INVITE_KEEP_MS;
    sqlx::query!(
        "DELETE FROM invites WHERE expires_at IS NOT NULL AND expires_at < ?",
        invites
    )
    .execute(&state.db.write)
    .await?;
    forget_read_states(state).await?;
    sqlx::query!(
        "DELETE FROM notification_settings WHERE
           target_id NOT IN (SELECT id FROM channels)
           AND target_id NOT IN (SELECT id FROM spaces)"
    )
    .execute(&state.db.write)
    .await?;

    sqlx::query!(
        "DELETE FROM bans WHERE expires_at IS NOT NULL AND expires_at < ?",
        now
    )
    .execute(&state.db.write)
    .await?;
    retention(state, now).await?;
    crate::db::drop_old_copies(&state.config().storage.data_dir, UPGRADE_COPY_KEEP);
    crate::accounts::purge_due(state, now).await?;
    let sessions = expired_sessions(state, now).await?;
    if !sessions.is_empty() {
        tracing::info!("ending {} unused sessions", sessions.len());
        crate::api::devices::revoke_sessions(state, &sessions).await?;
        crate::db::auth::delete_sessions(&state.db.write, &sessions).await?;
        state.revoke_sessions(&sessions);
    }
    sqlx::query("PRAGMA optimize")
        .execute(&state.db.write)
        .await?;
    Ok(())
}

pub async fn task(state: Arc<AppState>) {
    let mut interval = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        interval.tick().await;
        if let Err(err) = run(&state, now_ms()).await {
            tracing::error!("maintenance failed: {err}");
        }
    }
}
