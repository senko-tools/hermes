//! The `key_backups` table: each account's keys, sealed with a key only its devices know.

use hermes_proto::e2ee::{KeyBackup, KeyLocks};
use hermes_proto::id::Id;
use sqlx::{SqliteConnection, SqlitePool};

pub async fn get(pool: &SqlitePool, user_id: Id) -> Result<Option<KeyBackup>, sqlx::Error> {
    let id = user_id.to_i64();
    let row = sqlx::query!(
        r#"SELECT version, data, updated_at, password_lock, recovery_lock,
                  relock AS "relock: bool"
           FROM key_backups WHERE user_id = ?"#,
        id
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| KeyBackup {
        version: u32::try_from(r.version).unwrap_or(0),
        data: r.data,
        updated_at: r.updated_at,
        locks: (r.password_lock.is_some() || r.recovery_lock.is_some() || r.relock).then_some(
            KeyLocks {
                password: r.password_lock,
                recovery: r.recovery_lock,
                relock: r.relock,
            },
        ),
    }))
}

/// Stores `data` as the next version and returns that, if the one kept now is `base` (0: none).
/// `None` when it is not: another device was quicker. Without `locks`, those there are stay.
/// Call it in a write transaction.
pub async fn put(
    conn: &mut SqliteConnection,
    user_id: Id,
    data: &str,
    base: u32,
    locks: Option<&KeyLocks>,
    now: i64,
) -> Result<Option<u32>, sqlx::Error> {
    let id = user_id.to_i64();
    let kept = sqlx::query_scalar!("SELECT version FROM key_backups WHERE user_id = ?", id)
        .fetch_optional(&mut *conn)
        .await?;
    if kept.unwrap_or(0) != i64::from(base) {
        return Ok(None);
    }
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
    if let Some(locks) = locks {
        sqlx::query!(
            "UPDATE key_backups SET password_lock = ?, recovery_lock = ?, relock = ?
             WHERE user_id = ?",
            locks.password,
            locks.recovery,
            locks.relock,
            id
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(Some(u32::try_from(version).unwrap_or(0)))
}

/// The password changed and its lock was not renewed: removes it, for a device to renew.
pub async fn drop_password_lock(
    conn: &mut SqliteConnection,
    user_id: Id,
) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query!(
        "UPDATE key_backups SET password_lock = NULL, relock = 1, version = version + 1
         WHERE user_id = ? AND password_lock IS NOT NULL",
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Whether there was one to delete.
pub async fn delete(conn: &mut SqliteConnection, user_id: Id) -> Result<bool, sqlx::Error> {
    let id = user_id.to_i64();
    let done = sqlx::query!("DELETE FROM key_backups WHERE user_id = ?", id)
        .execute(&mut *conn)
        .await?;
    Ok(done.rows_affected() > 0)
}
