//! Profile, notification settings and admin flags of users.

use hermes_proto::id::Id;
use hermes_proto::models::{DmFrom, NotificationLevel, NotificationSetting, PrivacySettings, User};
use sqlx::{SqliteConnection, SqlitePool};

pub async fn update_profile(conn: &mut SqliteConnection, user: &User) -> Result<(), sqlx::Error> {
    let id = user.id.to_i64();
    let avatar_id = user.avatar.as_ref().map(|a| a.id.to_i64());
    let banner_id = user.banner.as_ref().map(|a| a.id.to_i64());
    sqlx::query!(
        "UPDATE users SET display_name = ?, avatar_id = ?, status_text = ?, banner_id = ?
         WHERE id = ?",
        user.display_name,
        avatar_id,
        user.status_text,
        banner_id,
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Notes that `users` were online at `at`; an earlier time never replaces a later one.
pub async fn set_last_online(pool: &SqlitePool, users: &[Id], at: i64) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for user in users {
        let id = user.to_i64();
        sqlx::query!(
            "UPDATE users SET last_online_at = ?1
             WHERE id = ?2 AND (last_online_at IS NULL OR last_online_at < ?1)",
            at,
            id
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// When `user` was last online, if known.
pub async fn last_online(pool: &SqlitePool, user: Id) -> Result<Option<i64>, sqlx::Error> {
    let id = user.to_i64();
    sqlx::query_scalar!("SELECT last_online_at FROM users WHERE id = ?", id)
        .fetch_optional(pool)
        .await
        .map(Option::flatten)
}

/// Their "About me" (if any) and when they were last online, in one query.
pub async fn bio_and_last_online(
    pool: &SqlitePool,
    user: Id,
) -> Result<(Option<String>, Option<i64>), sqlx::Error> {
    let row: Option<(Option<String>, Option<i64>)> =
        sqlx::query_as("SELECT bio, last_online_at FROM users WHERE id = ?")
            .bind(user.to_i64())
            .fetch_optional(pool)
            .await?;
    let (bio, last_online) = row.unwrap_or_default();
    Ok((bio.filter(|b| !b.is_empty()), last_online))
}

pub async fn set_bio(
    conn: &mut SqliteConnection,
    user: Id,
    bio: Option<&str>,
) -> Result<(), sqlx::Error> {
    let (id, bio) = (user.to_i64(), bio.unwrap_or_default());
    sqlx::query!("UPDATE users SET bio = ? WHERE id = ?", bio, id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Stores `users.username`, the whole handle.
pub async fn set_handle(
    conn: &mut SqliteConnection,
    user_id: Id,
    handle: &str,
) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query!("UPDATE users SET username = ? WHERE id = ?", handle, id)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn set_flags(
    conn: &mut SqliteConnection,
    user_id: Id,
    disabled: bool,
    instance_admin: bool,
) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query!(
        "UPDATE users SET disabled = ?, instance_admin = ? WHERE id = ?",
        disabled,
        instance_admin,
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Makes or unmakes an instance owner (the user commands only; never through the API).
pub async fn set_owner(
    conn: &mut SqliteConnection,
    user_id: Id,
    owner: bool,
) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query!(
        "UPDATE users SET instance_owner = ? WHERE id = ?",
        owner,
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_privacy(
    conn: &mut SqliteConnection,
    user_id: Id,
    privacy: &PrivacySettings,
) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    let dm_from = dm_from_name(privacy.dm_from);
    sqlx::query!(
        "UPDATE users SET dm_from = ?, message_requests = ?, show_last_online = ? WHERE id = ?",
        dm_from,
        privacy.message_requests,
        privacy.show_last_online,
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub const fn dm_from_name(dm_from: DmFrom) -> &'static str {
    match dm_from {
        DmFrom::Everyone => "everyone",
        DmFrom::Spaces => "spaces",
        DmFrom::Nobody => "nobody",
    }
}

/// The stored `users.dm_from`; anything unknown counts as the default.
pub fn parse_dm_from(name: &str) -> DmFrom {
    match name {
        "spaces" => DmFrom::Spaces,
        "nobody" => DmFrom::Nobody,
        _ => DmFrom::Everyone,
    }
}

pub const fn level_name(level: NotificationLevel) -> &'static str {
    match level {
        NotificationLevel::All => "all",
        NotificationLevel::Mentions => "mentions",
        NotificationLevel::None => "none",
    }
}

pub async fn set_notification_setting(
    conn: &mut SqliteConnection,
    user_id: Id,
    setting: &NotificationSetting,
) -> Result<(), sqlx::Error> {
    let (user_id, target_id) = (user_id.to_i64(), setting.target_id.to_i64());
    let level = level_name(setting.level);
    sqlx::query!(
        "INSERT INTO notification_settings (user_id, target_id, level, muted_until)
         VALUES (?, ?, ?, ?)
         ON CONFLICT (user_id, target_id)
         DO UPDATE SET level = excluded.level, muted_until = excluded.muted_until",
        user_id,
        target_id,
        level,
        setting.muted_until
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn delete_notification_setting(
    conn: &mut SqliteConnection,
    user_id: Id,
    target_id: Id,
) -> Result<(), sqlx::Error> {
    let (user_id, target_id) = (user_id.to_i64(), target_id.to_i64());
    sqlx::query!(
        "DELETE FROM notification_settings WHERE user_id = ? AND target_id = ?",
        user_id,
        target_id
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// What the user commands can change about an account, as the admin refresh reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flags {
    pub id: Id,
    pub disabled: bool,
    pub instance_admin: bool,
    pub instance_owner: bool,
    pub handle: String,
}

/// [`Flags`] of every user, for the admin refresh.
pub async fn flags(e: impl sqlx::SqliteExecutor<'_>) -> Result<Vec<Flags>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT id, disabled AS "disabled: bool", instance_admin AS "instance_admin: bool",
                  instance_owner AS "instance_owner: bool", username
           FROM users ORDER BY id"#
    )
    .fetch_all(e)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Flags {
            id: Id::from_i64(r.id),
            disabled: r.disabled,
            instance_admin: r.instance_admin,
            instance_owner: r.instance_owner,
            handle: r.username,
        })
        .collect())
}

/// `(id, username, disabled, instance_admin)` of the user called `username` (any case).
pub async fn by_username(
    e: impl sqlx::SqliteExecutor<'_>,
    username: &str,
) -> Result<Option<(Id, String, bool, bool)>, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT id, username, disabled AS "disabled: bool",
                  instance_admin AS "instance_admin: bool"
           FROM users WHERE username = ?"#,
        username
    )
    .fetch_optional(e)
    .await?;
    Ok(row.map(|r| (Id::from_i64(r.id), r.username, r.disabled, r.instance_admin)))
}

/// An account as `hermes-server user list` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: Id,
    pub username: String,
    pub display_name: Option<String>,
    pub disabled: bool,
    pub instance_admin: bool,
    pub instance_owner: bool,
    /// Deleted and waiting out the grace period.
    pub pending_deletion: bool,
    pub created_at: i64,
}

/// Every user, oldest first.
pub async fn list(e: impl sqlx::SqliteExecutor<'_>) -> Result<Vec<Listed>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT id, username, display_name, disabled AS "disabled: bool",
                  instance_admin AS "instance_admin: bool",
                  instance_owner AS "instance_owner: bool",
                  deletion_requested_at IS NOT NULL AS "pending: bool", created_at
           FROM users ORDER BY id"#
    )
    .fetch_all(e)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Listed {
            id: Id::from_i64(r.id),
            username: r.username,
            display_name: r.display_name,
            disabled: r.disabled,
            instance_admin: r.instance_admin,
            instance_owner: r.instance_owner,
            pending_deletion: r.pending,
            created_at: r.created_at,
        })
        .collect())
}

/// Every live session ID.
pub async fn session_ids(e: impl sqlx::SqliteExecutor<'_>) -> Result<Vec<Id>, sqlx::Error> {
    let ids = sqlx::query_scalar!("SELECT id FROM sessions")
        .fetch_all(e)
        .await?;
    Ok(ids.into_iter().map(Id::from_i64).collect())
}
