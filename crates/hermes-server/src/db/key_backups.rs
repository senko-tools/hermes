//! The `key_backups` table: each account's keys, sealed with a recovery key only its devices know.

use hermes_proto::e2ee::KeyBackup;
use hermes_proto::id::Id;
use sqlx::{SqliteConnection, SqlitePool};

pub async fn get(pool: &SqlitePool, user_id: Id) -> Result<Option<KeyBackup>, sqlx::Error> {
    let id = user_id.to_i64();
    let row = sqlx::query!(
        "SELECT version, data, updated_at FROM key_backups WHERE user_id = ?",
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| KeyBackup {
        version: u32::try_from(r.version).unwrap_or(0),
        data: r.data,
        updated_at: r.updated_at,
    }))
}

/// Stores `data` as the next version; returns it.
pub async fn put(
    conn: &mut SqliteConnection,
    user_id: Id,
    data: &str,
    now: i64,
) -> Result<u32, sqlx::Error> {
    let id = user_id.to_i64();
    let version = sqlx::query_scalar!(
        "INSERT INTO key_backups (user_id, version, data, updated_at) VALUES (?, 1, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET version = version + 1, data = excluded.data,
             updated_at = excluded.updated_at
         RETURNING version",
        id,
        data,
        now
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(u32::try_from(version).unwrap_or(0))
}

/// Whether there was one to delete.
pub async fn delete(conn: &mut SqliteConnection, user_id: Id) -> Result<bool, sqlx::Error> {
    let id = user_id.to_i64();
    let done = sqlx::query!("DELETE FROM key_backups WHERE user_id = ?", id)
        .execute(&mut *conn)
        .await?;
    Ok(done.rows_affected() > 0)
}
