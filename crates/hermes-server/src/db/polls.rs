//! Polls and their votes.

use hermes_proto::id::Id;
use hermes_proto::models::Poll;
use sqlx::{SqliteConnection, SqliteExecutor};

use super::{id_list, int};

pub async fn insert(
    e: impl SqliteExecutor<'_>,
    message_id: Id,
    poll: &Poll,
) -> Result<(), sqlx::Error> {
    let id = message_id.to_i64();
    let count = i64::try_from(poll.votes.len()).unwrap_or(i64::MAX);
    let options = serde_json::to_string(&poll.options).unwrap_or_else(|_| "[]".into());
    sqlx::query!(
        "INSERT INTO polls (message_id, count, options, multiple, closes_at) VALUES (?, ?, ?, ?, ?)",
        id,
        count,
        options,
        poll.multiple,
        poll.closes_at
    )
    .execute(e)
    .await?;
    Ok(())
}

pub async fn exists(e: impl SqliteExecutor<'_>, message_id: Id) -> Result<bool, sqlx::Error> {
    let id = message_id.to_i64();
    let found = sqlx::query!("SELECT message_id FROM polls WHERE message_id = ?", id)
        .fetch_optional(e)
        .await?;
    Ok(found.is_some())
}

/// The polls among these messages, as `viewer` sees them.
pub async fn of_messages(
    conn: &mut SqliteConnection,
    ids: &[Id],
    viewer: Id,
) -> Result<Vec<(Id, Poll)>, sqlx::Error> {
    let list = id_list(ids);
    let rows = sqlx::query!(
        r#"SELECT message_id, count, options, multiple AS "multiple: bool", closes_at
           FROM polls WHERE message_id IN (SELECT value FROM json_each(?))"#,
        list
    )
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut polls = Vec::with_capacity(rows.len());
    for r in rows {
        let count: u8 = int(r.count, "polls.count")?;
        let poll = Poll {
            options: serde_json::from_str(&r.options).unwrap_or_default(),
            multiple: r.multiple,
            closes_at: r.closes_at,
            votes: vec![0; usize::from(count)],
            voters: 0,
            mine: Vec::new(),
        };
        polls.push((Id::from_i64(r.message_id), poll));
    }
    let viewer = viewer.to_i64();
    let votes = sqlx::query!(
        r#"SELECT message_id AS "message_id!", choice AS "choice!", COUNT(*) AS "count!: i64", MAX(user_id = ?) AS "me!: bool"
           FROM poll_votes WHERE message_id IN (SELECT value FROM json_each(?))
           GROUP BY message_id, choice ORDER BY message_id, choice"#,
        viewer,
        list
    )
    .fetch_all(&mut *conn)
    .await?;
    for v in votes {
        let id = Id::from_i64(v.message_id);
        let choice: u8 = int(v.choice, "poll_votes.choice")?;
        let Some((_, poll)) = polls.iter_mut().find(|(m, _)| *m == id) else {
            continue;
        };
        if let Some(votes) = poll.votes.get_mut(usize::from(choice)) {
            *votes = int(v.count, "poll_votes")?;
            if v.me {
                poll.mine.push(choice);
            }
        }
    }
    let voters = sqlx::query!(
        r#"SELECT message_id AS "message_id!", COUNT(DISTINCT user_id) AS "count!: i64"
           FROM poll_votes WHERE message_id IN (SELECT value FROM json_each(?))
           GROUP BY message_id"#,
        list
    )
    .fetch_all(&mut *conn)
    .await?;
    for v in voters {
        let id = Id::from_i64(v.message_id);
        if let Some((_, poll)) = polls.iter_mut().find(|(m, _)| *m == id) {
            poll.voters = int(v.count, "poll_votes")?;
        }
    }
    Ok(polls)
}

/// Makes `choices` all that this person voted for.
pub async fn set_votes(
    conn: &mut SqliteConnection,
    message_id: Id,
    user_id: Id,
    choices: &[u8],
) -> Result<(), sqlx::Error> {
    let (message, user) = (message_id.to_i64(), user_id.to_i64());
    sqlx::query!(
        "DELETE FROM poll_votes WHERE message_id = ? AND user_id = ?",
        message,
        user
    )
    .execute(&mut *conn)
    .await?;
    for &choice in choices {
        sqlx::query!(
            "INSERT INTO poll_votes (message_id, user_id, choice) VALUES (?, ?, ?)",
            message,
            user,
            choice
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub async fn close(
    e: impl SqliteExecutor<'_>,
    message_id: Id,
    now: i64,
) -> Result<(), sqlx::Error> {
    let id = message_id.to_i64();
    sqlx::query!(
        "UPDATE polls SET closes_at = ? WHERE message_id = ?",
        now,
        id
    )
    .execute(e)
    .await?;
    Ok(())
}

/// The polls of deleted messages go with their votes.
pub async fn remove(conn: &mut SqliteConnection, message_ids: &[Id]) -> Result<(), sqlx::Error> {
    let ids = id_list(message_ids);
    sqlx::query!(
        "DELETE FROM poll_votes WHERE message_id IN (SELECT value FROM json_each(?))",
        ids
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "DELETE FROM polls WHERE message_id IN (SELECT value FROM json_each(?))",
        ids
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}
