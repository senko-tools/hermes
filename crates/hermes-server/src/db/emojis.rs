//! Servers' own emoji.

use hermes_proto::id::Id;
use hermes_proto::models::CustomEmoji;
use sqlx::{SqliteExecutor, SqlitePool};

/// Every server's, by name.
pub async fn all(pool: &SqlitePool) -> Result<Vec<(Id, CustomEmoji)>, sqlx::Error> {
    let rows = sqlx::query!("SELECT id, space_id, name FROM custom_emojis ORDER BY name")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let emoji = CustomEmoji {
                id: Id::from_i64(r.id),
                name: r.name,
            };
            (Id::from_i64(r.space_id), emoji)
        })
        .collect())
}

pub async fn insert(
    e: impl SqliteExecutor<'_>,
    space: Id,
    emoji: &CustomEmoji,
    by: Id,
) -> Result<(), sqlx::Error> {
    let (id, space, by) = (emoji.id.to_i64(), space.to_i64(), by.to_i64());
    sqlx::query!(
        "INSERT INTO custom_emojis (id, space_id, name, created_by) VALUES (?, ?, ?, ?)",
        id,
        space,
        emoji.name,
        by
    )
    .execute(e)
    .await?;
    Ok(())
}

pub async fn rename(e: impl SqliteExecutor<'_>, id: Id, name: &str) -> Result<(), sqlx::Error> {
    let id = id.to_i64();
    sqlx::query!("UPDATE custom_emojis SET name = ? WHERE id = ?", name, id)
        .execute(e)
        .await?;
    Ok(())
}

pub async fn delete(e: impl SqliteExecutor<'_>, id: Id) -> Result<(), sqlx::Error> {
    let id = id.to_i64();
    sqlx::query!("DELETE FROM custom_emojis WHERE id = ?", id)
        .execute(e)
        .await?;
    Ok(())
}
