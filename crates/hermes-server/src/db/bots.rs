//! Bots, where they are, and channels' letterboxes.

use std::collections::HashMap;

use hermes_proto::bots::{BotCommand, Hears};
use hermes_proto::e2ee::{Letterbox, SignedLetterbox};
use hermes_proto::id::Id;
use hermes_proto::permissions::Permissions;
use sqlx::{SqliteConnection, SqliteExecutor, SqlitePool};

use super::id_list;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRow {
    pub id: Id,
    pub owner: Id,
    pub public: bool,
    pub commands: Vec<BotCommand>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceBotRow {
    pub space_id: Id,
    pub bot_id: Id,
    pub added_by: Id,
    pub permissions: Permissions,
    pub hears: Hears,
}

pub async fn all(pool: &SqlitePool) -> Result<Vec<BotRow>, sqlx::Error> {
    let rows: Vec<(i64, i64, bool, String, i64)> =
        sqlx::query_as("SELECT user_id, owner_id, public, commands, created_at FROM bots")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, owner, public, commands, created_at)| BotRow {
            id: Id::from_i64(id),
            owner: Id::from_i64(owner),
            public,
            commands: serde_json::from_str(&commands).unwrap_or_default(),
            created_at,
        })
        .collect())
}

const JOINS: i64 = 1;
const MODERATION: i64 = 2;

pub async fn in_spaces(pool: &SqlitePool) -> Result<Vec<SpaceBotRow>, sqlx::Error> {
    let rows: Vec<(i64, i64, i64, i64, i64)> =
        sqlx::query_as("SELECT space_id, bot_id, added_by, permissions, hears FROM space_bots")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(space, bot, by, permissions, hears)| SpaceBotRow {
            space_id: Id::from_i64(space),
            bot_id: Id::from_i64(bot),
            added_by: Id::from_i64(by),
            permissions: Permissions::from_bits_retain(permissions as u64),
            hears: Hears {
                joins: hears & JOINS != 0,
                moderation: hears & MODERATION != 0,
            },
        })
        .collect())
}

pub async fn insert(
    conn: &mut SqliteConnection,
    id: Id,
    owner: Id,
    now: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO bots (user_id, owner_id, created_at) VALUES (?, ?, ?)")
        .bind(id.to_i64())
        .bind(owner.to_i64())
        .bind(now)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn set_public(
    e: impl SqliteExecutor<'_>,
    id: Id,
    public: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE bots SET public = ? WHERE user_id = ?")
        .bind(public)
        .bind(id.to_i64())
        .execute(e)
        .await?;
    Ok(())
}

pub async fn set_commands(
    e: impl SqliteExecutor<'_>,
    id: Id,
    commands: &[BotCommand],
) -> Result<(), sqlx::Error> {
    let commands = serde_json::to_string(commands).unwrap_or_else(|_| "[]".to_owned());
    sqlx::query("UPDATE bots SET commands = ? WHERE user_id = ?")
        .bind(commands)
        .bind(id.to_i64())
        .execute(e)
        .await?;
    Ok(())
}

pub async fn put_in_space(
    conn: &mut SqliteConnection,
    row: &SpaceBotRow,
    now: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO space_bots (space_id, bot_id, added_by, permissions, added_at, hears)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT (space_id, bot_id) DO UPDATE
         SET added_by = excluded.added_by, permissions = excluded.permissions,
             hears = excluded.hears",
    )
    .bind(row.space_id.to_i64())
    .bind(row.bot_id.to_i64())
    .bind(row.added_by.to_i64())
    .bind(row.permissions.bits() as i64)
    .bind(now)
    .bind(i64::from(row.hears.joins) * JOINS + i64::from(row.hears.moderation) * MODERATION)
    .execute(conn)
    .await?;
    Ok(())
}

/// A channel a bot reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotReadsRow {
    pub channel_id: Id,
    pub space_id: Id,
    pub bot_id: Id,
    pub allowed_by: Id,
    pub from_epoch: u32,
}

pub async fn all_reads(pool: &SqlitePool) -> Result<Vec<BotReadsRow>, sqlx::Error> {
    let rows: Vec<(i64, i64, i64, i64, u32)> = sqlx::query_as(
        "SELECT channel_id, space_id, bot_id, allowed_by, from_epoch FROM bot_reads",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(channel, space, bot, by, from_epoch)| BotReadsRow {
            channel_id: Id::from_i64(channel),
            space_id: Id::from_i64(space),
            bot_id: Id::from_i64(bot),
            allowed_by: Id::from_i64(by),
            from_epoch,
        })
        .collect())
}

pub async fn let_read(
    conn: &mut SqliteConnection,
    row: &BotReadsRow,
    now: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR REPLACE INTO bot_reads
           (channel_id, space_id, bot_id, allowed_by, from_epoch, allowed_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(row.channel_id.to_i64())
    .bind(row.space_id.to_i64())
    .bind(row.bot_id.to_i64())
    .bind(row.allowed_by.to_i64())
    .bind(row.from_epoch)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

/// The bot reads `channel` no longer, or with `None` no channel at all.
pub async fn stop_reading(
    conn: &mut SqliteConnection,
    bot: Id,
    channel: Option<Id>,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM bot_reads WHERE bot_id = ?1 AND (?2 IS NULL OR channel_id = ?2)")
        .bind(bot.to_i64())
        .bind(channel.map(Id::to_i64))
        .execute(conn)
        .await?;
    Ok(())
}

/// Whether the bot has a key in use.
pub async fn with_keys(pool: &SqlitePool, bots: &[Id]) -> Result<Vec<Id>, sqlx::Error> {
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT user_id FROM devices
         WHERE revoked_at IS NULL AND user_id IN (SELECT value FROM json_each(?))",
    )
    .bind(id_list(bots))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(Id::from_i64).collect())
}

type LetterboxRow = (i64, i64, String, i64, String, String);

/// The letterboxes of these channels' current keys.
pub async fn letterboxes(
    pool: &SqlitePool,
    channels: &[Id],
) -> Result<HashMap<Id, SignedLetterbox>, sqlx::Error> {
    let rows: Vec<LetterboxRow> = sqlx::query_as(
        "SELECT l.channel_id, l.epoch, l.key, l.user_id, l.device_id, l.sig
         FROM channel_letterboxes l
         WHERE l.channel_id IN (SELECT value FROM json_each(?))
           AND l.epoch = (SELECT MAX(epoch) FROM channel_key_epochs e
                          WHERE e.channel_id = l.channel_id)",
    )
    .bind(id_list(channels))
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(channel, epoch, key, user, device, sig)| {
            let signed = SignedLetterbox {
                letterbox: Letterbox {
                    epoch: u32::try_from(epoch).ok()?,
                    key,
                },
                user_id: Id::from_i64(user),
                device,
                sig,
            };
            Some((Id::from_i64(channel), signed))
        })
        .collect())
}

/// Keeps a letterbox; one that is there already only goes if `replace`. Whether it was kept.
pub async fn put_letterbox(
    conn: &mut SqliteConnection,
    channel: Id,
    signed: &SignedLetterbox,
    replace: bool,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO channel_letterboxes (channel_id, epoch, key, user_id, device_id, sig)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (channel_id, epoch) DO UPDATE
         SET key = excluded.key, user_id = excluded.user_id, device_id = excluded.device_id,
             sig = excluded.sig
         WHERE ?7",
    )
    .bind(channel.to_i64())
    .bind(signed.letterbox.epoch)
    .bind(&signed.letterbox.key)
    .bind(signed.user_id.to_i64())
    .bind(&signed.device)
    .bind(&signed.sig)
    .bind(replace)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}
