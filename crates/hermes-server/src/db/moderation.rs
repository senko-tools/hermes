//! Reports of messages, the instance admins' log and the settings they change while the server
//! runs.

use hermes_proto::api::AdminLogEntry;
use hermes_proto::id::Id;
use hermes_proto::models::Report;
use sqlx::SqliteExecutor;

pub struct NewReport<'a> {
    pub id: Id,
    /// `None`: a DM, which instance admins see.
    pub space_id: Option<Id>,
    pub channel_id: Id,
    pub message_id: Id,
    pub reporter_id: Id,
    pub author_id: Id,
    pub reason: &'a str,
    pub excerpt: &'a str,
    pub created_at: i64,
}

pub async fn insert_report(
    e: impl SqliteExecutor<'_>,
    report: &NewReport<'_>,
) -> Result<(), sqlx::Error> {
    let (id, space, channel, message, reporter, author) = (
        report.id.to_i64(),
        report.space_id.map(Id::to_i64),
        report.channel_id.to_i64(),
        report.message_id.to_i64(),
        report.reporter_id.to_i64(),
        report.author_id.to_i64(),
    );
    sqlx::query!(
        "INSERT INTO reports
           (id, space_id, channel_id, message_id, reporter_id, author_id, reason, excerpt, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        space,
        channel,
        message,
        reporter,
        author,
        report.reason,
        report.excerpt,
        report.created_at
    )
    .execute(e)
    .await?;
    Ok(())
}

/// Newest first: a server's reports, or with `None` the ones from DMs.
pub async fn reports(
    e: impl SqliteExecutor<'_>,
    space_id: Option<Id>,
    limit: i64,
) -> Result<Vec<Report>, sqlx::Error> {
    let space = space_id.map(Id::to_i64);
    let rows = sqlx::query!(
        "SELECT id, channel_id, message_id, reporter_id, author_id, reason, excerpt, created_at
         FROM reports WHERE space_id IS ? ORDER BY id DESC LIMIT ?",
        space,
        limit
    )
    .fetch_all(e)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Report {
            id: Id::from_i64(r.id),
            channel_id: Id::from_i64(r.channel_id),
            message_id: Id::from_i64(r.message_id),
            reporter_id: Id::from_i64(r.reporter_id),
            author_id: Id::from_i64(r.author_id),
            reason: r.reason,
            excerpt: r.excerpt,
            created_at: r.created_at,
        })
        .collect())
}

/// The channel a report of that server is about.
pub async fn report_channel(
    e: impl SqliteExecutor<'_>,
    space_id: Id,
    report: Id,
) -> Result<Option<Id>, sqlx::Error> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT channel_id FROM reports WHERE id = ? AND space_id = ?")
            .bind(report.to_i64())
            .bind(space_id.to_i64())
            .fetch_optional(e)
            .await?;
    Ok(found.map(Id::from_i64))
}

/// Deletes a report of that server, or with `None` of a DM. `false`: there was none.
pub async fn delete_report(
    e: impl SqliteExecutor<'_>,
    space_id: Option<Id>,
    report: Id,
) -> Result<bool, sqlx::Error> {
    let (id, space) = (report.to_i64(), space_id.map(Id::to_i64));
    let done = sqlx::query!(
        "DELETE FROM reports WHERE id = ? AND space_id IS ?",
        id,
        space
    )
    .execute(e)
    .await?;
    Ok(done.rows_affected() > 0)
}

pub struct NewLogEntry<'a> {
    pub id: Id,
    pub actor_id: Id,
    pub target_id: Option<Id>,
    pub action: &'a str,
    pub details: &'a str,
    pub created_at: i64,
}

pub async fn write_log(
    e: impl SqliteExecutor<'_>,
    entry: &NewLogEntry<'_>,
) -> Result<(), sqlx::Error> {
    let (id, actor, target) = (
        entry.id.to_i64(),
        entry.actor_id.to_i64(),
        entry.target_id.map(Id::to_i64),
    );
    sqlx::query!(
        "INSERT INTO admin_log (id, actor_id, target_id, action, details, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
        id,
        actor,
        target,
        entry.action,
        entry.details,
        entry.created_at
    )
    .execute(e)
    .await?;
    Ok(())
}

/// Newest first.
pub async fn log(
    e: impl SqliteExecutor<'_>,
    limit: i64,
) -> Result<Vec<AdminLogEntry>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT id, actor_id, target_id, action, details, created_at
         FROM admin_log ORDER BY id DESC LIMIT ?",
        limit
    )
    .fetch_all(e)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| AdminLogEntry {
            id: Id::from_i64(r.id),
            actor_id: Id::from_i64(r.actor_id),
            target_id: r.target_id.map(Id::from_i64),
            action: r.action,
            details: r.details,
            created_at: r.created_at,
        })
        .collect())
}

pub async fn set_instance_setting(
    e: impl SqliteExecutor<'_>,
    key: &str,
    value: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "INSERT INTO instance_settings (key, value) VALUES (?, ?)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        key,
        value
    )
    .execute(e)
    .await?;
    Ok(())
}

pub async fn clear_instance_setting(
    e: impl SqliteExecutor<'_>,
    key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM instance_settings WHERE key = ?")
        .bind(key)
        .execute(e)
        .await?;
    Ok(())
}
