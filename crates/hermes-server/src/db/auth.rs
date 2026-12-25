//! Users and sessions (PLAN.md sections 7.3 and 13).

use hermes_proto::api::DeviceDetails;
use hermes_proto::api::PasswordKdf;
use hermes_proto::id::Id;
use sqlx::{SqliteConnection, SqliteExecutor, SqlitePool};

pub async fn count_users(e: impl SqliteExecutor<'_>) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: i64" FROM users"#)
        .fetch_one(e)
        .await
}

/// What login needs to know about a user.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub user_id: Id,
    pub password_hash: String,
    pub disabled: bool,
    pub totp_secret: Option<String>,
}

/// The stored handle a login name means: itself if an account has exactly that handle, or, for a
/// name without a tag, the one account of that name. `Err(())`: several, it needs the tag.
pub async fn resolve_handle(
    pool: &SqlitePool,
    login: &str,
) -> Result<Result<Option<String>, ()>, sqlx::Error> {
    let exact = sqlx::query_scalar!("SELECT username FROM users WHERE username = ?", login)
        .fetch_optional(pool)
        .await?;
    if exact.is_some() || login.contains('#') {
        return Ok(Ok(exact));
    }
    // `$` is the character after `#`: every `name#...` and nothing else.
    let (from, to) = (format!("{login}#"), format!("{login}$"));
    let mut rows = sqlx::query_scalar!(
        "SELECT username FROM users WHERE username >= ? AND username < ?
           AND id NOT IN (SELECT user_id FROM bots) LIMIT 2",
        from,
        to
    )
    .fetch_all(pool)
    .await?;
    Ok(match rows.len() {
        0 => Ok(None),
        1 => Ok(rows.pop()),
        _ => Err(()),
    })
}

pub async fn credentials_by_username(
    e: impl SqliteExecutor<'_>,
    username: &str,
) -> Result<Option<Credentials>, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT id, password_hash, disabled AS "disabled: bool", totp_secret
           FROM users WHERE username = ? AND id NOT IN (SELECT user_id FROM bots)"#,
        username
    )
    .fetch_optional(e)
    .await?;
    Ok(row.map(|r| Credentials {
        user_id: Id::from_i64(r.id),
        password_hash: r.password_hash,
        disabled: r.disabled,
        totp_secret: r.totp_secret,
    }))
}

pub async fn password_hash(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
) -> Result<Option<String>, sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query_scalar!("SELECT password_hash FROM users WHERE id = ?", id)
        .fetch_optional(e)
        .await
}

/// The two-factor secret in use, or with `pending` the one waiting to be confirmed.
pub async fn totp_secret(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
    pending: bool,
) -> Result<Option<String>, sqlx::Error> {
    let id = user_id.to_i64();
    let row = sqlx::query!(
        "SELECT totp_secret, totp_pending FROM users WHERE id = ?",
        id
    )
    .fetch_optional(e)
    .await?;
    Ok(row.and_then(|r| {
        if pending {
            r.totp_pending
        } else {
            r.totp_secret
        }
    }))
}

pub async fn set_totp_pending(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
    secret: &str,
) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query!("UPDATE users SET totp_pending = ? WHERE id = ?", secret, id)
        .execute(e)
        .await?;
    Ok(())
}

/// Turns on the pending secret, but only if it is still the one whose code was checked: a new
/// setup started in between would otherwise switch on a secret nobody confirmed. The code's step
/// counts as used. `false`: the pending secret changed.
pub async fn confirm_totp(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
    checked: &str,
    step: u64,
) -> Result<bool, sqlx::Error> {
    let (id, step) = (user_id.to_i64(), i64::try_from(step).unwrap_or(i64::MAX));
    let done = sqlx::query!(
        "UPDATE users SET totp_secret = totp_pending, totp_pending = NULL, totp_last_step = ?
         WHERE id = ? AND totp_pending = ?",
        step,
        id,
        checked
    )
    .execute(e)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub async fn clear_totp(e: impl SqliteExecutor<'_>, user_id: Id) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query!(
        "UPDATE users SET totp_secret = NULL, totp_pending = NULL, totp_last_step = NULL
         WHERE id = ?",
        id
    )
    .execute(e)
    .await?;
    Ok(())
}

/// Marks a two-factor code's time step as used. `false`: that step or a later one was used
/// already, so the code is a replay.
pub async fn use_totp_step(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
    step: u64,
) -> Result<bool, sqlx::Error> {
    let (id, step) = (user_id.to_i64(), i64::try_from(step).unwrap_or(i64::MAX));
    let done = sqlx::query!(
        "UPDATE users SET totp_last_step = ?
         WHERE id = ? AND (totp_last_step IS NULL OR totp_last_step < ?)",
        step,
        id,
        step
    )
    .execute(e)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Deletes these sessions in one statement.
pub async fn delete_sessions(e: impl SqliteExecutor<'_>, ids: &[Id]) -> Result<(), sqlx::Error> {
    let list = super::id_list(ids);
    sqlx::query!(
        "DELETE FROM sessions WHERE id IN (SELECT value FROM json_each(?))",
        list
    )
    .execute(e)
    .await?;
    Ok(())
}

pub struct NewUser<'a> {
    pub id: Id,
    pub username: &'a str,
    pub password_hash: &'a str,
    /// The first account: an instance admin and owner.
    pub instance_admin: bool,
    pub created_at: i64,
}

pub async fn insert_user(
    conn: &mut SqliteConnection,
    user: &NewUser<'_>,
) -> Result<(), sqlx::Error> {
    let id = user.id.to_i64();
    sqlx::query!(
        "INSERT INTO users (id, username, password_hash, instance_admin, instance_owner, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
        id,
        user.username,
        user.password_hash,
        user.instance_admin,
        user.instance_admin,
        user.created_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_password_hash(
    conn: &mut SqliteConnection,
    user_id: Id,
    hash: &str,
    kdf: Option<&PasswordKdf>,
) -> Result<(), sqlx::Error> {
    let id = user_id.to_i64();
    let kdf = kdf.and_then(|kdf| serde_json::to_string(kdf).ok());
    sqlx::query!(
        "UPDATE users SET password_hash = ?, password_kdf = ? WHERE id = ?",
        hash,
        kdf,
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// How the password of the account with this handle is turned into what is sent. The outer
/// `None`: no such account; the inner one: the password itself is sent.
pub async fn password_kdf(
    pool: &SqlitePool,
    handle: &str,
) -> Result<Option<Option<PasswordKdf>>, sqlx::Error> {
    let row = sqlx::query_scalar!("SELECT password_kdf FROM users WHERE username = ?", handle)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|kdf| kdf.and_then(|kdf| serde_json::from_str(&kdf).ok())))
}

/// What the made-up settings of names nobody has are made with.
pub async fn prelogin_secret(pool: &SqlitePool) -> Result<String, sqlx::Error> {
    sqlx::query_scalar!("SELECT value FROM instance_settings WHERE key = 'prelogin_secret'")
        .fetch_one(pool)
        .await
}

pub struct NewSession<'a> {
    pub id: Id,
    pub user_id: Id,
    pub token_hash: &'a [u8],
    pub device_name: &'a str,
    pub device: &'a DeviceDetails,
    pub created_at: i64,
    pub ip: Option<&'a str>,
}

pub async fn insert_session(
    conn: &mut SqliteConnection,
    s: &NewSession<'_>,
) -> Result<(), sqlx::Error> {
    let (id, user_id) = (s.id.to_i64(), s.user_id.to_i64());
    sqlx::query!(
        "INSERT INTO sessions (id, user_id, token_hash, device_name, created_at, last_seen_at,
           last_ip, client_version, os, hostname)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        s.token_hash,
        s.device_name,
        s.created_at,
        s.created_at,
        s.ip,
        s.device.client_version,
        s.device.os,
        s.device.hostname
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// The session a bearer token belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRow {
    pub id: Id,
    pub user_id: Id,
    pub last_seen_at: i64,
}

pub async fn session_by_token_hash(
    e: impl SqliteExecutor<'_>,
    token_hash: &[u8],
) -> Result<Option<SessionRow>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT id, user_id, last_seen_at FROM sessions WHERE token_hash = ?",
        token_hash
    )
    .fetch_optional(e)
    .await?;
    Ok(row.map(|r| SessionRow {
        id: Id::from_i64(r.id),
        user_id: Id::from_i64(r.user_id),
        last_seen_at: r.last_seen_at,
    }))
}

/// The session was used now, from `ip` (unknown: kept as it was).
pub async fn touch_session(
    e: impl SqliteExecutor<'_>,
    session_id: Id,
    now: i64,
    ip: Option<&str>,
) -> Result<(), sqlx::Error> {
    let id = session_id.to_i64();
    sqlx::query!(
        "UPDATE sessions SET last_seen_at = ?, last_ip = COALESCE(?, last_ip) WHERE id = ?",
        now,
        ip,
        id
    )
    .execute(e)
    .await?;
    Ok(())
}

/// Renames one of `user_id`'s sessions (`Some(None)` clears the name) and/or replaces what its
/// device says about itself. `false`: no such session of theirs.
pub async fn update_session(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
    session_id: Id,
    label: Option<Option<&str>>,
    device: Option<&DeviceDetails>,
) -> Result<bool, sqlx::Error> {
    let (uid, sid) = (user_id.to_i64(), session_id.to_i64());
    let (set_label, label) = (label.is_some(), label.flatten());
    let set_device = device.is_some();
    let empty = DeviceDetails::default();
    let device = device.unwrap_or(&empty);
    let done = sqlx::query!(
        "UPDATE sessions SET
           label = CASE WHEN ? THEN ? ELSE label END,
           client_version = CASE WHEN ? THEN ? ELSE client_version END,
           os = CASE WHEN ? THEN ? ELSE os END,
           hostname = CASE WHEN ? THEN ? ELSE hostname END
         WHERE id = ? AND user_id = ?",
        set_label,
        label,
        set_device,
        device.client_version,
        set_device,
        device.os,
        set_device,
        device.hostname,
        sid,
        uid
    )
    .execute(e)
    .await?;
    Ok(done.rows_affected() > 0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionListRow {
    pub id: Id,
    pub device_name: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub device: DeviceDetails,
    pub last_ip: Option<String>,
    pub label: Option<String>,
}

/// A user's sessions, oldest first.
pub async fn list_sessions(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
) -> Result<Vec<SessionListRow>, sqlx::Error> {
    let id = user_id.to_i64();
    let rows = sqlx::query!(
        "SELECT id, device_name, created_at, last_seen_at, client_version, os, hostname, last_ip,
           label
         FROM sessions WHERE user_id = ? ORDER BY id",
        id
    )
    .fetch_all(e)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| SessionListRow {
            id: Id::from_i64(r.id),
            device_name: r.device_name,
            created_at: r.created_at,
            last_seen_at: r.last_seen_at,
            device: DeviceDetails {
                client_version: r.client_version,
                os: r.os,
                hostname: r.hostname,
            },
            last_ip: r.last_ip,
            label: r.label,
        })
        .collect())
}

/// Deletes one session of `user_id`; `false` if it does not exist or belongs to someone else.
pub async fn delete_session(
    e: impl SqliteExecutor<'_>,
    user_id: Id,
    session_id: Id,
) -> Result<bool, sqlx::Error> {
    let (uid, sid) = (user_id.to_i64(), session_id.to_i64());
    let done = sqlx::query!(
        "DELETE FROM sessions WHERE id = ? AND user_id = ?",
        sid,
        uid
    )
    .execute(e)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Deletes every session of `user_id` except `keep`; returns the deleted IDs.
pub async fn delete_other_sessions(
    conn: &mut SqliteConnection,
    user_id: Id,
    keep: Id,
) -> Result<Vec<Id>, sqlx::Error> {
    let (uid, keep) = (user_id.to_i64(), keep.to_i64());
    let ids = sqlx::query_scalar!(
        "DELETE FROM sessions WHERE user_id = ? AND id != ? RETURNING id",
        uid,
        keep
    )
    .fetch_all(conn)
    .await?;
    Ok(ids.into_iter().map(Id::from_i64).collect())
}
