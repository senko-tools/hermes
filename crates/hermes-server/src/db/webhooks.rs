//! Webhooks and which messages they posted.

use hermes_proto::id::Id;
use hermes_proto::models::Webhook;
use sqlx::{SqliteExecutor, SqlitePool};

use super::id_list;

pub async fn insert(
    e: impl SqliteExecutor<'_>,
    webhook: &Webhook,
    token_hash: &[u8],
) -> Result<(), sqlx::Error> {
    let (id, channel_id) = (webhook.id.to_i64(), webhook.channel_id.to_i64());
    let created_by = webhook.created_by.to_i64();
    sqlx::query!(
        "INSERT INTO webhooks (id, channel_id, name, token_hash, created_by, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
        id,
        channel_id,
        webhook.name,
        token_hash,
        created_by,
        webhook.created_at
    )
    .execute(e)
    .await?;
    Ok(())
}

pub async fn of_channel(
    e: impl SqliteExecutor<'_>,
    channel_id: Id,
) -> Result<Vec<Webhook>, sqlx::Error> {
    let channel = channel_id.to_i64();
    let rows = sqlx::query!(
        "SELECT id, name, created_by, created_at, last_used_at FROM webhooks
         WHERE channel_id = ? ORDER BY id",
        channel
    )
    .fetch_all(e)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Webhook {
            id: Id::from_i64(r.id),
            channel_id,
            name: r.name,
            created_by: Id::from_i64(r.created_by),
            created_at: r.created_at,
            last_used_at: r.last_used_at,
        })
        .collect())
}

/// A webhook and the hash of its token.
pub async fn get(
    e: impl SqliteExecutor<'_>,
    id: Id,
) -> Result<Option<(Webhook, Vec<u8>)>, sqlx::Error> {
    let raw = id.to_i64();
    let row = sqlx::query!(
        "SELECT channel_id, name, token_hash, created_by, created_at, last_used_at
         FROM webhooks WHERE id = ?",
        raw
    )
    .fetch_optional(e)
    .await?;
    Ok(row.map(|r| {
        let webhook = Webhook {
            id,
            channel_id: Id::from_i64(r.channel_id),
            name: r.name,
            created_by: Id::from_i64(r.created_by),
            created_at: r.created_at,
            last_used_at: r.last_used_at,
        };
        (webhook, r.token_hash)
    }))
}

pub async fn delete(e: impl SqliteExecutor<'_>, id: Id) -> Result<(), sqlx::Error> {
    let id = id.to_i64();
    sqlx::query!("DELETE FROM webhooks WHERE id = ?", id)
        .execute(e)
        .await?;
    Ok(())
}

/// Notes a use. `false` if the webhook was deleted meanwhile.
pub async fn used(e: impl SqliteExecutor<'_>, id: Id, now: i64) -> Result<bool, sqlx::Error> {
    let id = id.to_i64();
    let done = sqlx::query!("UPDATE webhooks SET last_used_at = ? WHERE id = ?", now, id)
        .execute(e)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn insert_post(
    e: impl SqliteExecutor<'_>,
    message_id: Id,
    webhook_id: Id,
    name: &str,
) -> Result<(), sqlx::Error> {
    let (message_id, webhook_id) = (message_id.to_i64(), webhook_id.to_i64());
    sqlx::query!(
        "INSERT INTO webhook_posts (message_id, webhook_id, name) VALUES (?, ?, ?)",
        message_id,
        webhook_id,
        name
    )
    .execute(e)
    .await?;
    Ok(())
}

/// `(message, webhook, name)` of those of these messages that webhooks posted.
pub async fn posters(
    pool: &SqlitePool,
    messages: &[Id],
) -> Result<Vec<(Id, Id, String)>, sqlx::Error> {
    let list = id_list(messages);
    let rows = sqlx::query!(
        "SELECT message_id, webhook_id, name FROM webhook_posts
         WHERE message_id IN (SELECT value FROM json_each(?))",
        list
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let (message, webhook) = (Id::from_i64(r.message_id), Id::from_i64(r.webhook_id));
            (message, webhook, r.name)
        })
        .collect())
}
