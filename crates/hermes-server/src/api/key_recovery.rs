//! Getting an account's keys onto a new device (docs/e2ee.md): a backup sealed with a recovery
//! key the server never sees, and links that relay sealed keys between one account's own
//! devices. The server only stores and passes on what it cannot open.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::ErrorCode;
use hermes_proto::e2ee::{
    KEY_LINK_TTL_MS, KeyBackup, KeyLink, KeyLinkStep, KeyLocks, MAX_KEY_BACKUP_CHARS,
    MAX_KEY_LINK_CHARS, MAX_KEY_LOCK_CHARS, PutKeyBackup, StartKeyLink,
};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use sqlx::SqliteConnection;

use super::{ApiResult, Error, Json, Path};
use crate::auth::Auth;
use crate::db;
use crate::gateway::bus::Audience;
use crate::ratelimit::Action;
use crate::state::AppState;
use crate::time::now_ms;

/// Sealed keys can be larger than other requests: a backup or a link, with room for its JSON.
pub const BODY_LIMIT: usize = MAX_KEY_BACKUP_CHARS + 4096;

/// Links one account may have waiting at once.
const MAX_LINKS_PER_USER: usize = 3;
/// Longest one-time key or commitment, base64 (32 bytes take 44).
const MAX_LINK_KEY_CHARS: usize = 64;

/// Links waiting, by id: whose they are, and how far they got. Kept in memory only: a link
/// lives for minutes, and a restart just means asking again.
#[derive(Debug, Default)]
pub struct KeyLinks(Mutex<HashMap<Id, (Id, KeyLink)>>);

impl KeyLinks {
    fn with<T>(&self, f: impl FnOnce(&mut HashMap<Id, (Id, KeyLink)>) -> T) -> T {
        let mut links = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = now_ms();
        links.retain(|_, (_, link)| now - link.created_at < KEY_LINK_TTL_MS);
        f(&mut links)
    }
}

fn base64ish(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
}

pub(super) fn valid_lock(lock: &str) -> bool {
    base64ish(lock, MAX_KEY_LOCK_CHARS)
}

/// Whether a backup may be stored: sealed keys, and at least one lock if it says any.
pub(super) fn check_backup(req: &PutKeyBackup) -> ApiResult<()> {
    let locks_ok = req.locks.as_ref().is_none_or(|locks| {
        let mut all = locks.password.iter().chain(&locks.recovery).peekable();
        (locks.relock || all.peek().is_some()) && all.all(|lock| valid_lock(lock))
    });
    if base64ish(&req.data, MAX_KEY_BACKUP_CHARS) && locks_ok {
        Ok(())
    } else {
        Err(Error::bad_request("Malformed or too large key backup"))
    }
}

/// Stores a backup checked before, if it was made from the one kept now; its version.
pub(super) async fn store_backup(
    conn: &mut SqliteConnection,
    user: Id,
    req: &PutKeyBackup,
) -> ApiResult<KeyBackup> {
    let now = now_ms();
    let base = req.base_version.unwrap_or(0);
    db::key_backups::put(conn, user, &req.data, base, req.locks.as_ref(), now)
        .await?
        .map(|version| KeyBackup {
            version,
            data: String::new(),
            updated_at: now,
            locks: None::<KeyLocks>,
        })
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Conflict,
                "Another device changed your key backup first",
            )
        })
}

fn device_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `GET /users/@me/key-backup`.
pub async fn get_backup(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<KeyBackup>> {
    state.throttle(auth.user_id, Action::KeyBackup)?;
    db::key_backups::get(&state.db.read, auth.user_id)
        .await?
        .map(Json)
        .ok_or_else(|| Error::not_found("key backup"))
}

/// `PUT /users/@me/key-backup`: replaces the backup it was made from; answers with the stored
/// one, without its data. A client from before `base_version` can only make the first: it would
/// overwrite keys it never saw.
pub async fn put_backup(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<PutKeyBackup>,
) -> ApiResult<Json<KeyBackup>> {
    state.throttle(auth.user_id, Action::KeyBackup)?;
    check_backup(&req)?;
    let mut tx = state.db.write.begin().await?;
    let stored = store_backup(&mut tx, auth.user_id, &req).await?;
    tx.commit().await?;
    Ok(Json(stored))
}

/// `DELETE /users/@me/key-backup`. The account's own key pair goes with it: its secret was there.
pub async fn delete_backup(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<StatusCode> {
    let mut conn = state.db.write.acquire().await?;
    db::key_backups::delete(&mut conn, auth.user_id).await?;
    let revoked = db::devices::revoke_account_device(&mut conn, auth.user_id, "", now_ms()).await?;
    drop(conn);
    if revoked {
        super::devices::devices_changed(&state, auth.user_id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

fn tell(state: &AppState, user: Id, link: KeyLink, gone: bool) {
    state.publish(
        ServerEvent::KeyLinkUpdate { link, gone },
        Audience::User(user),
    );
}

/// `POST /users/@me/key-links`: a new device asks my other devices for my keys.
pub async fn start_link(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<StartKeyLink>,
) -> ApiResult<Json<KeyLink>> {
    state.throttle(auth.user_id, Action::KeyLink)?;
    if !device_id(&req.device) || !base64ish(&req.commit, MAX_LINK_KEY_CHARS) {
        return Err(Error::bad_request("Malformed key link"));
    }
    let link = KeyLink {
        id: state.ids.next(),
        device: req.device,
        commit: req.commit,
        answer_device: None,
        answer: None,
        reveal: None,
        data: None,
        created_at: now_ms(),
    };
    state.key_links.with(|links| {
        let mine = links.values().filter(|(u, _)| *u == auth.user_id).count();
        if mine >= MAX_LINKS_PER_USER {
            return Err(Error::bad_request(
                "Too many devices are waiting for keys: try again in a few minutes",
            ));
        }
        links.insert(link.id, (auth.user_id, link.clone()));
        Ok(())
    })?;
    tell(&state, auth.user_id, link.clone(), false);
    Ok(Json(link))
}

/// `GET /users/@me/key-links`: the links waiting, for a device that missed their events.
pub async fn list_links(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<Vec<KeyLink>>> {
    Ok(Json(state.key_links.with(|links| {
        let mut mine: Vec<KeyLink> = links
            .values()
            .filter(|(u, _)| *u == auth.user_id)
            .map(|(_, l)| l.clone())
            .collect();
        mine.sort_by_key(|l| l.id);
        mine
    })))
}

/// `PATCH /users/@me/key-links/{id}`: the next step. Each is set once and in order, so a step
/// can never be swapped for another after the other side acted on it.
pub async fn step_link(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(id): Path<Id>,
    Json(step): Json<KeyLinkStep>,
) -> ApiResult<Json<KeyLink>> {
    let link = state.key_links.with(|links| {
        let Some((_, link)) = links.get_mut(&id).filter(|(u, _)| *u == auth.user_id) else {
            return Err(Error::not_found("key link"));
        };
        let out_of_order = || Error::bad_request("This key link is not at that step");
        match step {
            KeyLinkStep::Answer { device, key } => {
                if !device_id(&device) || !base64ish(&key, MAX_LINK_KEY_CHARS) {
                    return Err(Error::bad_request("Malformed key link"));
                }
                if link.answer.is_some() || device == link.device {
                    return Err(out_of_order());
                }
                link.answer_device = Some(device);
                link.answer = Some(key);
            }
            KeyLinkStep::Reveal { key } => {
                if !base64ish(&key, MAX_LINK_KEY_CHARS) {
                    return Err(Error::bad_request("Malformed key link"));
                }
                if link.answer.is_none() || link.reveal.is_some() {
                    return Err(out_of_order());
                }
                link.reveal = Some(key);
            }
            KeyLinkStep::Data { data } => {
                if !base64ish(&data, MAX_KEY_LINK_CHARS) {
                    return Err(Error::bad_request("Malformed or too large keys"));
                }
                if link.reveal.is_none() || link.data.is_some() {
                    return Err(out_of_order());
                }
                link.data = Some(data);
            }
        }
        Ok(link.clone())
    })?;
    tell(&state, auth.user_id, link.clone(), false);
    Ok(Json(link))
}

/// `DELETE /users/@me/key-links/{id}`: either side gives up, or the new device got its keys.
pub async fn end_link(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(id): Path<Id>,
) -> ApiResult<StatusCode> {
    let gone = state.key_links.with(|links| {
        if links.get(&id).is_some_and(|(u, _)| *u == auth.user_id) {
            links.remove(&id).map(|(_, l)| l)
        } else {
            None
        }
    });
    let Some(link) = gone else {
        return Err(Error::not_found("key link"));
    };
    tell(&state, auth.user_id, link, true);
    Ok(StatusCode::NO_CONTENT)
}
