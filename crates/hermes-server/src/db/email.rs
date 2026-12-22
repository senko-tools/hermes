//! Email addresses and the codes mailed to them.

use hermes_proto::id::Id;
use sqlx::{SqliteConnection, SqliteExecutor};

/// What a code is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Register,
    Confirm,
    Reset,
}

impl Purpose {
    fn name(self) -> &'static str {
        match self {
            Purpose::Register => "register",
            Purpose::Confirm => "confirm",
            Purpose::Reset => "reset",
        }
    }
}

pub struct Code {
    pub user_id: Option<Id>,
    pub email: String,
}

pub async fn address(e: impl SqliteExecutor<'_>, user: Id) -> Result<Option<String>, sqlx::Error> {
    let id = user.to_i64();
    sqlx::query_scalar!("SELECT email FROM users WHERE id = ?", id)
        .fetch_optional(e)
        .await
        .map(Option::flatten)
}

pub async fn set_address(
    e: impl SqliteExecutor<'_>,
    user: Id,
    email: Option<&str>,
) -> Result<(), sqlx::Error> {
    let id = user.to_i64();
    sqlx::query!("UPDATE users SET email = ? WHERE id = ?", email, id)
        .execute(e)
        .await?;
    Ok(())
}

/// The accounts with this address that can be signed in to, and their handles.
pub async fn accounts_of(
    e: impl SqliteExecutor<'_>,
    email: &str,
    limit: i64,
) -> Result<Vec<(Id, String)>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT id AS "id!", username FROM users
           WHERE email = ? AND disabled = 0 ORDER BY id LIMIT ?"#,
        email,
        limit
    )
    .fetch_all(e)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (Id::from_i64(r.id), r.username))
        .collect())
}

/// Keeps a code. Earlier ones go on working until one is used: otherwise a stranger who keeps
/// asking for resets would cancel the code its owner was just mailed.
pub async fn put_code(
    conn: &mut SqliteConnection,
    hash: &[u8],
    purpose: Purpose,
    user: Option<Id>,
    email: &str,
    expires_at: i64,
) -> Result<(), sqlx::Error> {
    let (purpose, user) = (purpose.name(), user.map(Id::to_i64));
    sqlx::query!(
        "INSERT INTO email_codes (code_hash, purpose, user_id, email, expires_at)
         VALUES (?, ?, ?, ?, ?)",
        hash,
        purpose,
        user,
        email,
        expires_at
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// The code, if it is still good.
pub async fn code(
    e: impl SqliteExecutor<'_>,
    hash: &[u8],
    purpose: Purpose,
    now: i64,
) -> Result<Option<Code>, sqlx::Error> {
    let purpose = purpose.name();
    let row = sqlx::query!(
        "SELECT user_id, email FROM email_codes
         WHERE code_hash = ? AND purpose = ? AND expires_at > ?",
        hash,
        purpose,
        now
    )
    .fetch_optional(e)
    .await?;
    Ok(row.map(|r| Code {
        user_id: r.user_id.map(Id::from_i64),
        email: r.email,
    }))
}

/// Uses the code up. `false` if someone was quicker.
pub async fn use_code(e: impl SqliteExecutor<'_>, hash: &[u8]) -> Result<bool, sqlx::Error> {
    let done = sqlx::query!("DELETE FROM email_codes WHERE code_hash = ?", hash)
        .execute(e)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Codes of an account that must not work any more, whatever they were for.
pub async fn forget_codes(e: impl SqliteExecutor<'_>, user: Id) -> Result<(), sqlx::Error> {
    let id = user.to_i64();
    sqlx::query!("DELETE FROM email_codes WHERE user_id = ?", id)
        .execute(e)
        .await?;
    Ok(())
}

pub async fn clear_expired(e: impl SqliteExecutor<'_>, now: i64) -> Result<(), sqlx::Error> {
    sqlx::query!("DELETE FROM email_codes WHERE expires_at <= ?", now)
        .execute(e)
        .await?;
    Ok(())
}
