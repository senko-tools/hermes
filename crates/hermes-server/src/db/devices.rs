//! The `devices` table: public keys of users' devices (docs/e2ee.md).

use std::collections::HashMap;

use hermes_proto::e2ee::{DeviceKeys, RegisterDeviceRequest, Vouch};
use hermes_proto::id::Id;
use sqlx::{SqliteConnection, SqlitePool};

use super::id_list;

fn vouch(by: Option<String>, signature: Option<String>) -> Option<Vouch> {
    Some(Vouch {
        by: by?,
        signature: signature?,
    })
}

/// Every device of `user_id`, revoked ones included, oldest first.
pub async fn of_user(pool: &SqlitePool, user_id: Id) -> Result<Vec<DeviceKeys>, sqlx::Error> {
    let id = user_id.to_i64();
    let rows = sqlx::query!(
        "SELECT device_id, sign_key, dh_key, signature, revoked_at, vouch_by, vouch_sig FROM devices
         WHERE user_id = ? ORDER BY created_at, device_id",
        id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| DeviceKeys {
            device_id: r.device_id,
            sign_key: r.sign_key,
            dh_key: r.dh_key,
            signature: r.signature,
            revoked: r.revoked_at.is_some(),
            vouch: vouch(r.vouch_by, r.vouch_sig),
        })
        .collect())
}

/// [`of_user`] for several users in one query. Users without devices have no entry.
pub async fn of_users(
    pool: &SqlitePool,
    user_ids: &[Id],
) -> Result<HashMap<Id, Vec<DeviceKeys>>, sqlx::Error> {
    let ids = id_list(user_ids);
    let rows = sqlx::query!(
        "SELECT user_id, device_id, sign_key, dh_key, signature, revoked_at, vouch_by, vouch_sig
         FROM devices
         WHERE user_id IN (SELECT value FROM json_each(?))
         ORDER BY user_id, created_at, device_id",
        ids
    )
    .fetch_all(pool)
    .await?;
    let mut out: HashMap<Id, Vec<DeviceKeys>> = HashMap::new();
    for r in rows {
        out.entry(Id::from_i64(r.user_id))
            .or_default()
            .push(DeviceKeys {
                device_id: r.device_id,
                sign_key: r.sign_key,
                dh_key: r.dh_key,
                signature: r.signature,
                revoked: r.revoked_at.is_some(),
                vouch: vouch(r.vouch_by, r.vouch_sig),
            });
    }
    Ok(out)
}

/// How many devices of `user_id` are in use, not counting `except` or the account's own key pair.
pub async fn count_live(pool: &SqlitePool, user_id: Id, except: &str) -> Result<i64, sqlx::Error> {
    let id = user_id.to_i64();
    sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "n!: i64" FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND account = 0 AND device_id <> ?"#,
        id,
        except
    )
    .fetch_one(pool)
    .await
}

/// Adds a device or brings one back. Its keys never change: a device ID is a hash of its signing
/// key, so a different key under a known ID is refused (`false`).
pub async fn register(
    conn: &mut SqliteConnection,
    user_id: Id,
    session_id: Id,
    req: &RegisterDeviceRequest,
    now: i64,
) -> Result<bool, sqlx::Error> {
    let user = user_id.to_i64();
    let session = (!req.account).then(|| session_id.to_i64());
    let by = req.vouch.as_ref().map(|v| &v.by);
    let signature = req.vouch.as_ref().map(|v| &v.signature);
    let done = sqlx::query!(
        "INSERT INTO devices
           (user_id, device_id, sign_key, dh_key, signature, session_id, created_at, account,
            vouch_by, vouch_sig)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (user_id, device_id) DO UPDATE
         SET session_id = excluded.session_id, account = excluded.account, revoked_at = NULL,
             vouch_by = excluded.vouch_by, vouch_sig = excluded.vouch_sig
         WHERE sign_key = excluded.sign_key AND dh_key = excluded.dh_key",
        user,
        req.device_id,
        req.sign_key,
        req.dh_key,
        req.signature,
        session,
        now,
        req.account,
        by,
        signature
    )
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Revokes the account's own key pair unless it is `except`; whether there was one.
pub async fn revoke_account_device(
    conn: &mut SqliteConnection,
    user_id: Id,
    except: &str,
    now: i64,
) -> Result<bool, sqlx::Error> {
    let id = user_id.to_i64();
    let done = sqlx::query!(
        "UPDATE devices SET revoked_at = ?
         WHERE user_id = ? AND account = 1 AND revoked_at IS NULL AND device_id <> ?",
        now,
        id,
        except
    )
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether `device_id` is the account's own key pair, in use.
pub async fn is_account_device(
    pool: &SqlitePool,
    user_id: Id,
    device_id: &str,
) -> Result<bool, sqlx::Error> {
    let id = user_id.to_i64();
    let found = sqlx::query_scalar!(
        "SELECT account FROM devices
         WHERE user_id = ? AND device_id = ? AND account = 1 AND revoked_at IS NULL",
        id,
        device_id
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Whether this exact device is live under this session already. One vouched for by a device that
/// is gone since is not: another has to stand for it now.
pub async fn is_live(
    pool: &SqlitePool,
    user_id: Id,
    req: &RegisterDeviceRequest,
    session_id: Id,
) -> Result<bool, sqlx::Error> {
    let user = user_id.to_i64();
    let session = (!req.account).then(|| session_id.to_i64());
    let by = req.vouch.as_ref().map(|v| &v.by);
    let found = sqlx::query_scalar!(
        "SELECT user_id FROM devices
         WHERE user_id = ? AND device_id = ? AND sign_key = ? AND dh_key = ?
               AND session_id IS ? AND account = ? AND revoked_at IS NULL
               AND (? IS NULL OR vouch_by IN
                    (SELECT v.device_id FROM devices v
                     WHERE v.user_id = devices.user_id AND v.revoked_at IS NULL))",
        user,
        req.device_id,
        req.sign_key,
        req.dh_key,
        session,
        req.account,
        by
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Revokes the devices these sessions registered; returns their users, once each.
pub async fn revoke_sessions(
    conn: &mut SqliteConnection,
    session_ids: &[Id],
    now: i64,
) -> Result<Vec<Id>, sqlx::Error> {
    let sessions = id_list(session_ids);
    let rows = sqlx::query_scalar!(
        "UPDATE devices SET revoked_at = ?
         WHERE session_id IN (SELECT value FROM json_each(?)) AND revoked_at IS NULL
         RETURNING user_id",
        now,
        sessions
    )
    .fetch_all(conn)
    .await?;
    let mut users: Vec<Id> = rows.into_iter().map(Id::from_i64).collect();
    users.sort_unstable();
    users.dedup();
    Ok(users)
}
