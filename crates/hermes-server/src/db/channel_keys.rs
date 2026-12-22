//! Sealed channel keys, who is waiting for them, and who may get them (docs/e2ee.md).

use std::collections::{BTreeSet, HashMap};

use hermes_proto::e2ee::{
    EpochCheck, KeyHandover, KeyPolicy, KeyPolicyOverride, KeyRequest, SealedChannelKey,
};
use hermes_proto::id::Id;
use sqlx::{SqliteConnection, SqlitePool};

fn handover_name(handover: KeyHandover) -> &'static str {
    match handover {
        KeyHandover::Automatic => "automatic",
        KeyHandover::Approved => "approved",
    }
}

fn parse_handover(name: &str) -> KeyHandover {
    match name {
        "approved" => KeyHandover::Approved,
        _ => KeyHandover::Automatic,
    }
}

/// The newest epoch of a channel; 0 while it has none.
pub async fn current_epoch(pool: &SqlitePool, channel: Id) -> Result<u32, sqlx::Error> {
    let id = channel.to_i64();
    let epoch = sqlx::query_scalar!(
        r#"SELECT COALESCE(MAX(epoch), 0) AS "epoch!: i64" FROM channel_key_epochs
           WHERE channel_id = ?"#,
        id
    )
    .fetch_one(pool)
    .await?;
    Ok(epoch as u32)
}

/// Whether epoch `epoch` of the channel exists.
pub async fn has_epoch(pool: &SqlitePool, channel: Id, epoch: u32) -> Result<bool, sqlx::Error> {
    let id = channel.to_i64();
    let found = sqlx::query_scalar!(
        "SELECT 1 FROM channel_key_epochs WHERE channel_id = ? AND epoch = ?",
        id,
        epoch
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Starts `epoch` if it is the next one. `false` if someone else got there first.
pub async fn start_epoch(
    conn: &mut SqliteConnection,
    channel: Id,
    epoch: u32,
    by: Id,
    check: Option<&EpochCheck>,
    now: i64,
) -> Result<bool, sqlx::Error> {
    let (id, by) = (channel.to_i64(), by.to_i64());
    let current = sqlx::query_scalar!(
        r#"SELECT COALESCE(MAX(epoch), 0) AS "epoch!: i64" FROM channel_key_epochs
           WHERE channel_id = ?"#,
        id
    )
    .fetch_one(&mut *conn)
    .await?;
    if i64::from(epoch) != current + 1 {
        return Ok(false);
    }
    let (device, hash, sig) = match check {
        Some(c) => (Some(&c.device), Some(&c.hash), Some(&c.sig)),
        None => (None, None, None),
    };
    sqlx::query!(
        "INSERT INTO channel_key_epochs
           (channel_id, epoch, created_by, created_at, check_device, check_hash, check_sig)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        id,
        epoch,
        by,
        now,
        device,
        hash,
        sig
    )
    .execute(conn)
    .await?;
    Ok(true)
}

/// What the makers of this channel's keys said they are.
pub async fn checks(pool: &SqlitePool, channel: Id) -> Result<Vec<EpochCheck>, sqlx::Error> {
    let id = channel.to_i64();
    let rows = sqlx::query!(
        r#"SELECT epoch AS "epoch!: i64", created_by, check_device AS "device!",
                  check_hash AS "hash!", check_sig AS "sig!"
           FROM channel_key_epochs
           WHERE channel_id = ? AND check_device IS NOT NULL AND check_hash IS NOT NULL
             AND check_sig IS NOT NULL
           ORDER BY epoch"#,
        id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| EpochCheck {
            epoch: r.epoch as u32,
            user_id: Id::from_i64(r.created_by),
            device: r.device,
            hash: r.hash,
            sig: r.sig,
        })
        .collect())
}

/// Stores handed-over keys, and ends the requests they answer in full (`whole_past`: the channel
/// gives new devices its earlier keys too). A key already there is replaced only by the member
/// who stored it, so nobody can swap the key someone else handed to a device; one its device
/// turned down only by another device.
pub async fn store_keys(
    conn: &mut SqliteConnection,
    channel: Id,
    keys: &[SealedChannelKey],
    whole_past: bool,
) -> Result<(), sqlx::Error> {
    let id = channel.to_i64();
    for key in keys {
        let (user, sender) = (key.user_id.to_i64(), key.sender_id.to_i64());
        sqlx::query!(
            "INSERT INTO channel_keys
               (channel_id, epoch, user_id, device_id, sender_id, sender_device, eph, key, sig,
                proof)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (channel_id, epoch, user_id, device_id) DO UPDATE SET
               sender_id = excluded.sender_id, sender_device = excluded.sender_device,
               eph = excluded.eph, key = excluded.key, sig = excluded.sig,
               proof = excluded.proof, rejected = 0
             WHERE (channel_keys.rejected = 0 AND channel_keys.sender_id = excluded.sender_id)
                OR (channel_keys.rejected = 1
                    AND channel_keys.sender_device <> excluded.sender_device)",
            id,
            key.epoch,
            user,
            key.device,
            sender,
            key.sender_device,
            key.eph,
            key.key,
            key.sig,
            key.proof
        )
        .execute(&mut *conn)
        .await?;
    }
    let devices: BTreeSet<(Id, &str)> = keys
        .iter()
        .map(|k| (k.user_id, k.device.as_str()))
        .collect();
    for (user, device) in devices {
        end_answered(conn, channel, user, device, whole_past).await?;
    }
    Ok(())
}

/// Ends a device's request once it has all it can get: every key, or the current one where the
/// past stays hidden.
async fn end_answered(
    conn: &mut SqliteConnection,
    channel: Id,
    user: Id,
    device: &str,
    whole_past: bool,
) -> Result<(), sqlx::Error> {
    let (id, user) = (channel.to_i64(), user.to_i64());
    let Some(from_elsewhere) = sqlx::query_scalar!(
        "SELECT held FROM channel_key_requests
         WHERE channel_id = ? AND user_id = ? AND device_id = ?",
        id,
        user,
        device
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(());
    };
    let missing = sqlx::query_scalar!(
        r#"SELECT e.epoch AS "epoch!: i64" FROM channel_key_epochs e
           WHERE e.channel_id = ?1
             AND e.epoch NOT IN (SELECT value FROM json_each(?2))
             AND NOT EXISTS (
               SELECT 1 FROM channel_keys k
               WHERE k.channel_id = ?1 AND k.epoch = e.epoch AND k.user_id = ?3
                 AND k.device_id = ?4 AND k.rejected = 0)
           ORDER BY e.epoch DESC"#,
        id,
        from_elsewhere,
        user,
        device
    )
    .fetch_all(&mut *conn)
    .await?;
    let current = sqlx::query_scalar!(
        r#"SELECT COALESCE(MAX(epoch), 0) AS "epoch!: i64" FROM channel_key_epochs
           WHERE channel_id = ?"#,
        id
    )
    .fetch_one(&mut *conn)
    .await?;
    let answered = if whole_past {
        missing.is_empty()
    } else {
        missing.first() != Some(&current)
    };
    if answered {
        sqlx::query!(
            "DELETE FROM channel_key_requests
             WHERE channel_id = ? AND user_id = ? AND device_id = ?",
            id,
            user,
            device
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Every device's copy of the current key, for clients to check who was let in.
pub async fn handovers(
    pool: &SqlitePool,
    channel: Id,
    epoch: u32,
) -> Result<Vec<SealedChannelKey>, sqlx::Error> {
    let id = channel.to_i64();
    let rows = sqlx::query!(
        r#"SELECT user_id, device_id, sender_id, sender_device, eph, key, sig, proof
           FROM channel_keys WHERE channel_id = ? AND epoch = ? AND rejected = 0"#,
        id,
        epoch
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| SealedChannelKey {
            epoch,
            user_id: Id::from_i64(r.user_id),
            device: r.device_id,
            sender_id: Id::from_i64(r.sender_id),
            sender_device: r.sender_device,
            eph: r.eph,
            key: r.key,
            sig: r.sig,
            proof: r.proof,
        })
        .collect())
}

/// A device turned these keys down: they no longer count as handed over.
pub async fn reject(
    conn: &mut SqliteConnection,
    channel: Id,
    user: Id,
    device: &str,
    epochs: &[u32],
) -> Result<(), sqlx::Error> {
    let (id, user) = (channel.to_i64(), user.to_i64());
    let epochs = serde_json::to_string(epochs).unwrap_or_else(|_| "[]".to_owned());
    sqlx::query!(
        "UPDATE channel_keys SET rejected = 1
         WHERE channel_id = ? AND user_id = ? AND device_id = ?
           AND epoch IN (SELECT value FROM json_each(?))",
        id,
        user,
        device,
        epochs
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Every key of the channel sealed for this device.
pub async fn keys_for_device(
    pool: &SqlitePool,
    channel: Id,
    user: Id,
    device: &str,
) -> Result<Vec<SealedChannelKey>, sqlx::Error> {
    let (id, user_id) = (channel.to_i64(), user.to_i64());
    let rows = sqlx::query!(
        r#"SELECT epoch AS "epoch!: i64", sender_id, sender_device, eph, key, sig, proof
           FROM channel_keys
           WHERE channel_id = ? AND user_id = ? AND device_id = ? AND rejected = 0
           ORDER BY epoch"#,
        id,
        user_id,
        device
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| SealedChannelKey {
            epoch: r.epoch as u32,
            user_id: user,
            device: device.to_owned(),
            sender_id: Id::from_i64(r.sender_id),
            sender_device: r.sender_device,
            eph: r.eph,
            key: r.key,
            sig: r.sig,
            proof: r.proof,
        })
        .collect())
}

/// Who holds the current key: each user, and whether all their holding devices are still in use.
pub async fn holders(
    pool: &SqlitePool,
    channel: Id,
    epoch: u32,
) -> Result<Vec<(Id, bool)>, sqlx::Error> {
    let id = channel.to_i64();
    let rows = sqlx::query!(
        r#"SELECT k.user_id AS "user_id!: i64",
                  COALESCE(MIN(d.revoked_at IS NULL), 1) AS "live!: i64"
           FROM channel_keys k
           LEFT JOIN devices d ON d.user_id = k.user_id AND d.device_id = k.device_id
           WHERE k.channel_id = ? AND k.epoch = ? AND k.rejected = 0
           GROUP BY k.user_id"#,
        id,
        epoch
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (Id::from_i64(r.user_id), r.live != 0))
        .collect())
}

/// Notes that a device is waiting for keys, and which it has from elsewhere. `false` if it
/// already was waiting.
pub async fn add_request(
    conn: &mut SqliteConnection,
    channel: Id,
    user: Id,
    device: &str,
    held: &[u32],
    now: i64,
) -> Result<bool, sqlx::Error> {
    let (id, user) = (channel.to_i64(), user.to_i64());
    let held = serde_json::to_string(held).unwrap_or_else(|_| "[]".to_owned());
    let done = sqlx::query!(
        "INSERT OR IGNORE INTO channel_key_requests
           (channel_id, user_id, device_id, created_at, held)
         VALUES (?, ?, ?, ?, ?)",
        id,
        user,
        device,
        now,
        held
    )
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() > 0 {
        return Ok(true);
    }
    sqlx::query!(
        "UPDATE channel_key_requests SET held = ?
         WHERE channel_id = ? AND user_id = ? AND device_id = ?",
        held,
        id,
        user,
        device
    )
    .execute(conn)
    .await?;
    Ok(false)
}

/// Turns a waiting request down, or takes that back. Whether it was the other way before.
pub async fn set_declined(
    conn: &mut SqliteConnection,
    channel: Id,
    user: Id,
    device: &str,
    declined: bool,
) -> Result<bool, sqlx::Error> {
    let (channel, user) = (channel.to_i64(), user.to_i64());
    let done = sqlx::query!(
        "UPDATE channel_key_requests SET declined = ?1
         WHERE channel_id = ?2 AND user_id = ?3 AND device_id = ?4 AND declined <> ?1",
        declined,
        channel,
        user,
        device
    )
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether this device asked and was turned down.
pub async fn is_declined(
    pool: &SqlitePool,
    channel: Id,
    user: Id,
    device: &str,
) -> Result<bool, sqlx::Error> {
    let (channel, user) = (channel.to_i64(), user.to_i64());
    let found = sqlx::query_scalar!(
        "SELECT declined FROM channel_key_requests
         WHERE channel_id = ? AND user_id = ? AND device_id = ?",
        channel,
        user,
        device
    )
    .fetch_optional(pool)
    .await?;
    Ok(found == Some(1))
}

/// The devices waiting for keys of these channels, oldest first, with what each has already.
pub async fn requests_in(
    pool: &SqlitePool,
    channels: &[Id],
) -> Result<Vec<KeyRequest>, sqlx::Error> {
    let ids = super::id_list(channels);
    let rows = sqlx::query!(
        r#"SELECT r.channel_id, r.user_id, r.device_id, r.held, r.created_at,
                  (SELECT json_group_array(k.epoch) FROM channel_keys k
                   WHERE k.channel_id = r.channel_id AND k.user_id = r.user_id
                     AND k.device_id = r.device_id AND k.rejected = 0) AS "delivered!: String"
           FROM channel_key_requests r
           WHERE r.channel_id IN (SELECT value FROM json_each(?)) AND r.declined = 0
           ORDER BY r.created_at"#,
        ids
    )
    .fetch_all(pool)
    .await?;
    let epochs = |json: &str| serde_json::from_str::<BTreeSet<u32>>(json).unwrap_or_default();
    Ok(rows
        .into_iter()
        .map(|r| {
            let mut held = epochs(&r.held);
            held.extend(epochs(&r.delivered));
            KeyRequest {
                channel_id: Id::from_i64(r.channel_id),
                user_id: Id::from_i64(r.user_id),
                device: r.device_id,
                held: held.into_iter().collect(),
                asked_at: r.created_at,
            }
        })
        .collect())
}

/// Every epoch of these channels, and those `device` was handed: `(channel, epoch, handed)`.
pub async fn epochs_for_device(
    pool: &SqlitePool,
    channels: &[Id],
    user: Id,
    device: &str,
) -> Result<HashMap<Id, Vec<(u32, bool)>>, sqlx::Error> {
    let (ids, user) = (super::id_list(channels), user.to_i64());
    let rows = sqlx::query!(
        r#"SELECT e.channel_id, e.epoch AS "epoch!: i64",
                  EXISTS (SELECT 1 FROM channel_keys k
                          WHERE k.channel_id = e.channel_id AND k.epoch = e.epoch
                            AND k.user_id = ? AND k.device_id = ? AND k.rejected = 0)
                    AS "handed!: bool"
           FROM channel_key_epochs e
           WHERE e.channel_id IN (SELECT value FROM json_each(?))"#,
        user,
        device,
        ids
    )
    .fetch_all(pool)
    .await?;
    let mut out: HashMap<Id, Vec<(u32, bool)>> = HashMap::new();
    for r in rows {
        out.entry(Id::from_i64(r.channel_id))
            .or_default()
            .push((r.epoch as u32, r.handed));
    }
    Ok(out)
}

/// What the channel and its server say, the channel's choices first.
pub async fn policy(pool: &SqlitePool, channel: Id, space: Id) -> Result<KeyPolicy, sqlx::Error> {
    let own = channel_policy(pool, channel).await?;
    let default = space_policy(pool, space).await?;
    Ok(KeyPolicy {
        handover: own.handover.unwrap_or(default.handover),
        new_members_read_history: own
            .new_members_read_history
            .unwrap_or(default.new_members_read_history),
    })
}

pub async fn space_policy(pool: &SqlitePool, space: Id) -> Result<KeyPolicy, sqlx::Error> {
    let id = space.to_i64();
    let row = sqlx::query!(
        "SELECT key_handover, new_members_read_history FROM spaces WHERE id = ?",
        id
    )
    .fetch_one(pool)
    .await?;
    Ok(KeyPolicy {
        handover: parse_handover(&row.key_handover),
        new_members_read_history: row.new_members_read_history != 0,
    })
}

pub async fn channel_policy(
    pool: &SqlitePool,
    channel: Id,
) -> Result<KeyPolicyOverride, sqlx::Error> {
    let id = channel.to_i64();
    let row = sqlx::query!(
        "SELECT key_handover, new_members_read_history FROM channels WHERE id = ?",
        id
    )
    .fetch_one(pool)
    .await?;
    Ok(KeyPolicyOverride {
        handover: row.key_handover.as_deref().map(parse_handover),
        new_members_read_history: row.new_members_read_history.map(|v| v != 0),
    })
}

pub async fn set_space_policy(
    e: impl sqlx::SqliteExecutor<'_>,
    space: Id,
    policy: KeyPolicy,
) -> Result<(), sqlx::Error> {
    let id = space.to_i64();
    let handover = handover_name(policy.handover);
    sqlx::query!(
        "UPDATE spaces SET key_handover = ?, new_members_read_history = ? WHERE id = ?",
        handover,
        policy.new_members_read_history,
        id
    )
    .execute(e)
    .await?;
    Ok(())
}

pub async fn set_channel_policy(
    e: impl sqlx::SqliteExecutor<'_>,
    channel: Id,
    policy: KeyPolicyOverride,
) -> Result<(), sqlx::Error> {
    let id = channel.to_i64();
    let handover = policy.handover.map(handover_name);
    sqlx::query!(
        "UPDATE channels SET key_handover = ?, new_members_read_history = ? WHERE id = ?",
        handover,
        policy.new_members_read_history,
        id
    )
    .execute(e)
    .await?;
    Ok(())
}
