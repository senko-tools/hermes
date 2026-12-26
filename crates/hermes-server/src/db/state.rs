//! Queries that load everything the state cache holds (PLAN.md section 4: "State cache").

use std::collections::HashMap;

use hermes_proto::id::Id;
use hermes_proto::models::{
    AfkChannel, AttachmentRef, Channel, ChannelKind, Override, PrivacySettings, Role, Space, User,
    split_handle,
};
use hermes_proto::permissions::Permissions;
use sqlx::SqlitePool;

use super::int;

/// A user row: the wire `User` plus the server-only flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRow {
    pub user: User,
    pub instance_admin: bool,
    pub instance_owner: bool,
    pub disabled: bool,
    /// Deleted, waiting out the grace period (Unix milliseconds of the request).
    pub deletion_requested_at: Option<i64>,
    pub privacy: PrivacySettings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    pub space_id: Id,
    pub user_id: Id,
    pub nickname: Option<String>,
    pub joined_at: i64,
    pub timeout_until: Option<i64>,
    pub voice_mute: bool,
    pub voice_deaf: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberRoleRow {
    pub space_id: Id,
    pub user_id: Id,
    pub role_id: Id,
}

/// Every cached table, as loaded at startup.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub users: Vec<UserRow>,
    pub spaces: Vec<Space>,
    pub roles: Vec<Role>,
    pub members: Vec<MemberRow>,
    pub member_roles: Vec<MemberRoleRow>,
    /// `overrides` and `recipients` are empty; they come in `overrides` and `dm_recipients`.
    pub channels: Vec<Channel>,
    pub overrides: Vec<(Id, Override)>,
    /// How many messages each thread has.
    pub thread_messages: Vec<(Id, u32)>,
    pub dm_recipients: Vec<DmRecipientRow>,
    pub relationships: Vec<super::friends::Row>,
    pub blocks: Vec<(Id, Id)>,
    /// Servers' own emoji, with their server.
    pub emojis: Vec<(Id, hermes_proto::models::CustomEmoji)>,
    pub bots: Vec<super::bots::BotRow>,
    pub space_bots: Vec<super::bots::SpaceBotRow>,
    pub bot_reads: Vec<super::bots::BotReadsRow>,
    pub afk: Vec<(Id, AfkChannel)>,
    /// Reports nobody dealt with yet: their server, themselves and their channel.
    pub reports: Vec<(Id, Id, Id)>,
}

async fn afk_channels(pool: &SqlitePool) -> Result<Vec<(Id, AfkChannel)>, sqlx::Error> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT id, afk_channel_id, afk_minutes FROM spaces WHERE afk_channel_id IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(space, channel, minutes)| {
            let afk = AfkChannel {
                channel_id: Id::from_i64(channel),
                minutes: u32::try_from(minutes).unwrap_or(10),
            };
            (Id::from_i64(space), afk)
        })
        .collect())
}

async fn open_reports(pool: &SqlitePool) -> Result<Vec<(Id, Id, Id)>, sqlx::Error> {
    let rows: Vec<(i64, i64, i64)> =
        sqlx::query_as("SELECT space_id, id, channel_id FROM reports WHERE space_id IS NOT NULL")
            .fetch_all(pool)
            .await?;
    let id = Id::from_i64;
    Ok((rows.into_iter())
        .map(|(space, report, channel)| (id(space), id(report), id(channel)))
        .collect())
}

async fn blocks(pool: &SqlitePool) -> Result<Vec<(Id, Id)>, sqlx::Error> {
    let rows = sqlx::query!("SELECT user_id, blocked_id FROM user_blocks")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (Id::from_i64(r.user_id), Id::from_i64(r.blocked_id)))
        .collect())
}

/// Who may register, if an instance admin changed it from the config file's.
pub async fn registration_override(
    pool: &SqlitePool,
) -> Result<Option<crate::config::RegistrationMode>, sqlx::Error> {
    let value =
        sqlx::query_scalar!("SELECT value FROM instance_settings WHERE key = 'registration_mode'")
            .fetch_optional(pool)
            .await?;
    Ok(value.and_then(|v| serde_json::from_str(&v).ok()))
}

/// What instance admins changed from the config file's ([`crate::live_config`]).
pub async fn config_overrides(
    pool: &SqlitePool,
) -> Result<crate::live_config::Values, sqlx::Error> {
    let prefix = crate::live_config::PREFIX;
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM instance_settings")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(key, value)| {
            let key = key.strip_prefix(prefix)?.to_owned();
            Some((key, serde_json::from_str(&value).ok()?))
        })
        .collect())
}

pub async fn load(pool: &SqlitePool) -> Result<Snapshot, sqlx::Error> {
    Ok(Snapshot {
        users: users(pool).await?,
        spaces: spaces(pool).await?,
        roles: roles(pool).await?,
        members: members(pool).await?,
        member_roles: member_roles(pool).await?,
        channels: channels(pool).await?,
        overrides: overrides(pool).await?,
        thread_messages: thread_messages(pool).await?,
        dm_recipients: dm_recipients(pool).await?,
        relationships: super::friends::all(pool).await?,
        blocks: blocks(pool).await?,
        emojis: super::emojis::all(pool).await?,
        bots: super::bots::all(pool).await?,
        space_bots: super::bots::in_spaces(pool).await?,
        bot_reads: super::bots::all_reads(pool).await?,
        afk: afk_channels(pool).await?,
        reports: open_reports(pool).await?,
    })
}

fn attachment(id: Option<i64>, filename: Option<String>) -> Option<AttachmentRef> {
    Some(AttachmentRef {
        id: Id::from_i64(id?),
        filename: filename?,
    })
}

fn permissions(bits: i64) -> Permissions {
    // Unknown bits are kept so that writing a row back never loses them.
    Permissions::from_bits_retain(bits as u64)
}

async fn users(pool: &SqlitePool) -> Result<Vec<UserRow>, sqlx::Error> {
    sqlx::query!(
        r#"SELECT u.id, u.username, u.display_name, u.status_text,
                  u.instance_admin AS "instance_admin: bool", u.disabled AS "disabled: bool",
                  u.instance_owner AS "instance_owner: bool", u.deletion_requested_at,
                  u.dm_from, u.message_requests AS "message_requests: bool",
                  u.show_last_online AS "show_last_online: bool",
                  u.avatar_id, a.filename AS "avatar_filename?",
                  u.banner_id, b.filename AS "banner_filename?"
           FROM users u LEFT JOIN attachments a ON a.id = u.avatar_id
                        LEFT JOIN attachments b ON b.id = u.banner_id"#
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| {
        let (name, tag) = split_handle(&r.username);
        Ok(UserRow {
            user: User {
                id: Id::from_i64(r.id),
                username: name.to_owned(),
                discriminator: tag.map(str::to_owned),
                display_name: r.display_name,
                avatar: attachment(r.avatar_id, r.avatar_filename),
                status_text: r.status_text,
                banner: attachment(r.banner_id, r.banner_filename),
                bot: None,
            },
            instance_admin: r.instance_admin,
            instance_owner: r.instance_owner,
            disabled: r.disabled,
            deletion_requested_at: r.deletion_requested_at,
            privacy: PrivacySettings {
                dm_from: super::users::parse_dm_from(&r.dm_from),
                message_requests: r.message_requests,
                show_last_online: r.show_last_online,
            },
        })
    })
    .collect()
}

async fn spaces(pool: &SqlitePool) -> Result<Vec<Space>, sqlx::Error> {
    sqlx::query!(
        r#"SELECT s.id, s.name, s.description, s.owner_id, s.icon_id, a.filename AS "icon_filename?"
           FROM spaces s LEFT JOIN attachments a ON a.id = s.icon_id"#
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| {
        Ok(Space {
            id: Id::from_i64(r.id),
            name: r.name,
            description: r.description,
            icon: attachment(r.icon_id, r.icon_filename),
            owner_id: Id::from_i64(r.owner_id),
            afk: None,
        })
    })
    .collect()
}

async fn roles(pool: &SqlitePool) -> Result<Vec<Role>, sqlx::Error> {
    sqlx::query!(
        r#"SELECT id, space_id, name, color, hoist AS "hoist: bool",
                  mentionable AS "mentionable: bool", position, permissions
           FROM roles"#
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| {
        Ok(Role {
            id: Id::from_i64(r.id),
            space_id: Id::from_i64(r.space_id),
            name: r.name,
            color: r.color.map(|c| int(c, "roles.color")).transpose()?,
            hoist: r.hoist,
            mentionable: r.mentionable,
            position: int(r.position, "roles.position")?,
            permissions: permissions(r.permissions),
        })
    })
    .collect()
}

async fn members(pool: &SqlitePool) -> Result<Vec<MemberRow>, sqlx::Error> {
    let held: Vec<(i64, i64, bool, bool)> = sqlx::query_as(
        "SELECT space_id, user_id, voice_mute, voice_deaf FROM space_members
         WHERE voice_mute = 1 OR voice_deaf = 1",
    )
    .fetch_all(pool)
    .await?;
    let held: HashMap<(i64, i64), (bool, bool)> = held
        .into_iter()
        .map(|(space, user, mute, deaf)| ((space, user), (mute, deaf)))
        .collect();
    let voice = |space, user| held.get(&(space, user)).copied().unwrap_or_default();
    let rows = sqlx::query!(
        "SELECT space_id, user_id, nickname, joined_at, timeout_until FROM space_members"
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| MemberRow {
            space_id: Id::from_i64(r.space_id),
            user_id: Id::from_i64(r.user_id),
            nickname: r.nickname,
            joined_at: r.joined_at,
            timeout_until: r.timeout_until,
            voice_mute: voice(r.space_id, r.user_id).0,
            voice_deaf: voice(r.space_id, r.user_id).1,
        })
        .collect())
}

async fn member_roles(pool: &SqlitePool) -> Result<Vec<MemberRoleRow>, sqlx::Error> {
    let rows = sqlx::query!("SELECT space_id, user_id, role_id FROM member_roles")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| MemberRoleRow {
            space_id: Id::from_i64(r.space_id),
            user_id: Id::from_i64(r.user_id),
            role_id: Id::from_i64(r.role_id),
        })
        .collect())
}

fn channel_kind(kind: &str) -> Result<ChannelKind, sqlx::Error> {
    Ok(match kind {
        "text" => ChannelKind::Text,
        "voice" => ChannelKind::Voice,
        "category" => ChannelKind::Category,
        "dm" => ChannelKind::Dm,
        "group_dm" => ChannelKind::GroupDm,
        other => {
            return Err(sqlx::Error::ColumnDecode {
                index: "channels.kind".into(),
                source: format!("unknown channel kind {other:?}").into(),
            });
        }
    })
}

async fn channels(pool: &SqlitePool) -> Result<Vec<Channel>, sqlx::Error> {
    sqlx::query!(
        r#"SELECT id, space_id, kind, parent_id, name, topic, position, bitrate, user_limit,
                slowmode_secs, owner_id, last_message_id, thread AS "thread: bool",
                feed AS "feed: bool"
         FROM channels"#
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| {
        Ok(Channel {
            id: Id::from_i64(r.id),
            space_id: r.space_id.map(Id::from_i64),
            kind: if r.thread {
                ChannelKind::Thread
            } else if r.feed {
                ChannelKind::Feed
            } else {
                channel_kind(&r.kind)?
            },
            parent_id: r.parent_id.map(Id::from_i64),
            name: r.name,
            topic: r.topic,
            position: int(r.position, "channels.position")?,
            bitrate: r.bitrate.map(|b| int(b, "channels.bitrate")).transpose()?,
            user_limit: r
                .user_limit
                .map(|l| int(l, "channels.user_limit"))
                .transpose()?,
            slowmode_secs: int(r.slowmode_secs, "channels.slowmode_secs")?,
            overrides: Vec::new(),
            recipients: Vec::new(),
            owner_id: r.owner_id.map(Id::from_i64),
            last_message_id: r.last_message_id.map(Id::from_i64),
            request: false,
        })
    })
    .collect()
}

async fn thread_messages(pool: &SqlitePool) -> Result<Vec<(Id, u32)>, sqlx::Error> {
    sqlx::query!(
        r#"SELECT c.id, COUNT(*) AS "count!: i64" FROM channels c
           JOIN messages m ON m.channel_id = c.id AND m.deleted = 0
           WHERE c.thread = 1 GROUP BY c.id"#
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| Ok((Id::from_i64(r.id), int(r.count, "messages")?)))
    .collect()
}

async fn overrides(pool: &SqlitePool) -> Result<Vec<(Id, Override)>, sqlx::Error> {
    let rows = sqlx::query!("SELECT channel_id, role_id, allow, deny FROM channel_overrides")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let o = Override {
                role_id: Id::from_i64(r.role_id),
                allow: permissions(r.allow),
                deny: permissions(r.deny),
            };
            (Id::from_i64(r.channel_id), o)
        })
        .collect())
}

/// A row of `dm_recipients`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmRecipientRow {
    pub channel_id: Id,
    pub user_id: Id,
    /// They closed the DM (it is not listed for them until it reopens).
    pub closed: bool,
    /// It is a message request they have not accepted.
    pub request: bool,
}

async fn dm_recipients(pool: &SqlitePool) -> Result<Vec<DmRecipientRow>, sqlx::Error> {
    let rows = sqlx::query!("SELECT channel_id, user_id, closed, request FROM dm_recipients")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| DmRecipientRow {
            channel_id: Id::from_i64(r.channel_id),
            user_id: Id::from_i64(r.user_id),
            closed: r.closed != 0,
            request: r.request != 0,
        })
        .collect())
}
