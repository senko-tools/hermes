//! `/auth/*`: register, login, logout, sessions.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::api::{
    AuthResponse, DeviceDetails, EmailMode, LoginRequest, PreloginRequest, PreloginResponse,
    RegisterRequest, SessionInfo, SessionPatch,
};
use hermes_proto::bots::Happened;
use hermes_proto::e2ee::KeyLocks;
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::{PrivacySettings, User};
use hermes_proto::{ApiError, ErrorCode};
use sqlx::SqliteConnection;

use super::validate::{self, Fields};
use super::{ApiResult, ClientAddr, Error, Json, Path};
use crate::auth::{self, Auth};
use crate::config::RegistrationMode;
use crate::db;
use crate::gateway::bus::Audience;
use crate::invites;
use crate::logging::{self, AUTH};
use crate::ratelimit;
use crate::setup::DefaultSpace;
use crate::state::{AppState, CachedUser};
use crate::time::now_ms;

fn registration_closed(message: &str) -> Error {
    Error::new(ErrorCode::RegistrationClosed, message)
}

/// How long the guesses at one account are counted over.
const ACCOUNT_GUESS_PERIOD: std::time::Duration = std::time::Duration::from_secs(10 * 60);

fn invite_invalid() -> Error {
    Error::new(
        ErrorCode::InviteInvalid,
        "This invite is invalid, expired or used up",
    )
}

/// Whether registering is allowed at all, given whether the instance has users yet and whether
/// an invite was given. The very first account always needs the setup invite, whatever the mode,
/// so a random visitor cannot become the instance admin.
fn check_mode(mode: RegistrationMode, first_user: bool, has_invite: bool) -> ApiResult<()> {
    if first_user {
        return if has_invite {
            Ok(())
        } else {
            Err(registration_closed(
                "Use the setup invite printed in the server console to create the first account",
            ))
        };
    }
    match mode {
        RegistrationMode::Open => Ok(()),
        RegistrationMode::InviteOnly if has_invite => Ok(()),
        RegistrationMode::InviteOnly => Err(registration_closed(
            "This instance requires an invite to register",
        )),
        RegistrationMode::Closed => Err(registration_closed("Registration is closed")),
    }
}

/// Whether someone with this invite, or none, can make an account now, before the costly part.
/// `true` if it is the server's first.
pub(super) async fn may_register(state: &AppState, invite: Option<&str>) -> ApiResult<bool> {
    let invite = invite.map(str::trim).filter(|c| !c.is_empty());
    let first_user = state.cache().users.is_empty();
    check_mode(state.registration_mode(), first_user, invite.is_some())?;
    if let Some(code) = invite {
        // Hashing is what costs, so a made-up code must not get that far.
        let usable = invites::is_valid_code(code)
            && db::invites::get(&state.db.read, code)
                .await?
                .is_some_and(|invite| invite.is_usable(now_ms()));
        if !usable {
            return Err(invite_invalid());
        }
    }
    Ok(first_user)
}

pub async fn register(
    State(state): State<Arc<AppState>>,
    ClientAddr(ip): ClientAddr,
    Json(req): Json<RegisterRequest>,
) -> ApiResult<Json<AuthResponse>> {
    let mut fields = Fields::new();
    let username = fields.check("username", validate::username(&req.username));
    fields.check(
        "password",
        validate::password_or_secret(
            &req.password,
            req.kdf.as_ref(),
            state.config().registration.min_password_length,
        ),
    );
    let device_name = fields.check("device_name", validate::device_name(&req.device_name));
    if let Some(lock) = &req.password_lock
        && (req.kdf.is_none() || !super::key_recovery::valid_lock(lock))
    {
        fields.add("password_lock", "is not valid");
    }
    let invite_code = req
        .invite_code
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    fields.finish()?;
    let (Some(username), Some(device_name)) = (username, device_name) else {
        unreachable!("finish() returned Ok, so every field is valid");
    };

    // Cheap checks before hashing; repeated authoritatively inside the transaction.
    let first_user = may_register(&state, invite_code).await?;
    let email = match (&req.email, &req.email_code) {
        _ if crate::email::mode(&state) == EmailMode::Off => None,
        (Some(email), Some(code)) => Some((email, code)),
        // Whoever sets the server up does so before its email.
        _ if crate::email::mode(&state) == EmailMode::Required && !first_user => {
            return Err(validate::field_error(
                "email",
                "is needed on this server. Update Hermes if it does not ask for one.",
            ));
        }
        _ => None,
    };
    let password_hash = auth::hash_password(req.password).await?;

    let now = now_ms();
    let user_id = state.ids.next();
    let token = auth::new_token();
    let mut tx = state.db.write.begin().await?;

    let first_user = db::auth::count_users(&mut *tx).await? == 0;
    check_mode(state.registration_mode(), first_user, invite_code.is_some())?;
    let join_space = match invite_code {
        Some(code) => db::invites::take_use(&mut tx, code, now)
            .await?
            .ok_or_else(invite_invalid)?,
        None => None,
    };
    // The instance's first account, its owner, goes without a tag; everyone else gets a random
    // free one. Two registrations can pick the same tag, so it tries again on that.
    let mut discriminator = None;
    for _ in 0..TAG_ATTEMPTS {
        discriminator = if first_user {
            None
        } else {
            Some(
                state
                    .cache()
                    .free_tag(&username)
                    .ok_or_else(username_taken)?,
            )
        };
        let handle = match &discriminator {
            Some(tag) => format!("{username}#{tag}"),
            None => username.clone(),
        };
        let new_user = db::auth::NewUser {
            id: user_id,
            username: &handle,
            password_hash: &password_hash,
            instance_admin: first_user,
            created_at: now,
        };
        match db::auth::insert_user(&mut tx, &new_user).await {
            Err(sqlx::Error::Database(err)) if err.is_unique_violation() => {
                discriminator = None;
                if first_user {
                    return Err(username_taken());
                }
                continue;
            }
            result => {
                result?;
                break;
            }
        }
    }
    if discriminator.is_none() && !first_user {
        return Err(username_taken());
    }
    if let Some((email, code)) = email {
        let address = super::email::take_register_code(&mut tx, email, code).await?;
        db::email::set_address(&mut *tx, user_id, Some(&address)).await?;
    }
    if req.kdf.is_some() {
        db::auth::set_password_hash(&mut tx, user_id, &password_hash, req.kdf.as_ref()).await?;
    }
    if let Some(lock) = req.password_lock {
        let locks = KeyLocks {
            password: Some(lock),
            ..KeyLocks::default()
        };
        db::key_backups::put(&mut tx, user_id, "", 0, Some(&locks), now).await?;
    }
    let default_space = if first_user {
        let space = DefaultSpace::new(&state, user_id, state.config().instance.name.clone());
        space.insert(&mut tx, now).await?;
        Some(space)
    } else {
        None
    };
    if let Some(space_id) = join_space {
        db::spaces::insert_member(&mut tx, space_id, user_id, now).await?;
    }
    let session_id = insert_session(
        &mut tx,
        &state,
        user_id,
        &token,
        &device_name,
        req.device,
        ip,
    )
    .await?;
    tx.commit().await?;

    let user = CachedUser {
        user: User {
            id: user_id,
            username,
            discriminator,
            display_name: None,
            avatar: None,
            status_text: None,
            banner: None,
            bot: None,
        },
        instance_admin: first_user,
        instance_owner: first_user,
        disabled: false,
        deletion_requested_at: None,
        privacy: PrivacySettings::default(),
    };
    let current = user.current_user();
    state.cache_mut().insert_user(user);
    if let Some(space) = default_space {
        tracing::info!(
            user = %current.user.username,
            "first account created; it is the instance admin and owns the space {:?}",
            space.space.name
        );
        space.cache(&state, now);
    }
    if let Some(space_id) = join_space {
        let member = {
            let mut cache = state.cache_mut();
            cache.insert_member(space_id, user_id, now);
            cache.member(space_id, user_id)
        };
        if let Some(member) = member {
            state.publish(ServerEvent::MemberAdd(member), Audience::space(space_id));
            super::bots::happened(&state, space_id, user_id, Happened::Joined);
        }
    }
    tracing::debug!(user_id = %user_id, session_id = %session_id, "registered");
    tracing::info!(
        target: AUTH,
        "{} created an account from {ip}",
        logging::who(&state, user_id)
    );
    Ok(Json(AuthResponse {
        token,
        user: current,
    }))
}

fn username_taken() -> Error {
    Error::new(ErrorCode::Conflict, "This username is taken")
}

/// How many random tags registering tries before giving up.
const TAG_ATTEMPTS: usize = 5;

/// Inserts a session for `token` and returns its ID.
async fn insert_session(
    conn: &mut SqliteConnection,
    state: &AppState,
    user_id: Id,
    token: &str,
    device_name: &str,
    device: DeviceDetails,
    ip: std::net::IpAddr,
) -> ApiResult<Id> {
    let id = state.ids.next();
    // Tests serve without connect info: no address then.
    let ip = (!ip.is_unspecified()).then(|| ip.to_string());
    let session = db::auth::NewSession {
        id,
        user_id,
        token_hash: &auth::token_hash(token),
        device_name,
        device: &validate::device_details(device),
        created_at: now_ms(),
        ip: ip.as_deref(),
    };
    db::auth::insert_session(conn, &session).await?;
    Ok(id)
}

/// How to sign in as a name. One nobody has is answered like a new account, so asking does not
/// tell who exists (only that an account from before easy sign-in does).
pub async fn prelogin(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PreloginRequest>,
) -> ApiResult<Json<PreloginResponse>> {
    let login = login_name(&req.username);
    let handle = db::auth::resolve_handle(&state.db.read, &login)
        .await?
        .unwrap_or(None);
    let known = match &handle {
        Some(handle) => db::auth::password_kdf(&state.db.read, handle).await?,
        None => None,
    };
    let kdf = match known {
        Some(kdf) => kdf,
        None => {
            let secret = db::auth::prelogin_secret(&state.db.read).await?;
            Some(auth::derived::made_up_kdf(&secret, &login))
        }
    };
    Ok(Json(PreloginResponse { kdf }))
}

/// A name as typed at sign-in.
pub(super) fn login_name(typed: &str) -> String {
    typed.trim().trim_start_matches('@').to_lowercase()
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    ClientAddr(ip): ClientAddr,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Json<AuthResponse>> {
    let name = req.username.trim().to_owned();
    let device = device_words(&req);
    let result = login_checked(&state, req, ip).await;
    match &result {
        Ok(Json(res)) => tracing::info!(
            target: AUTH,
            "{} signed in from {ip}",
            logging::who(&state, res.user.user.id)
        ),
        // Asking for the code is a step of signing in, not a failure.
        Err(Error(err)) if err.code == ErrorCode::TwoFactorRequired => {}
        Err(Error(err)) => tracing::info!(
            target: AUTH,
            "sign-in as {name:?} from {ip} refused: {}",
            err.message
        ),
    }
    if let Ok(Json(res)) = &result {
        super::email::tell_of_sign_in(&state, res.user.user.id, &device).await;
    }
    result
}

/// The device as it introduced itself, on one line.
fn device_words(req: &LoginRequest) -> String {
    let device = validate::device_details(req.device.clone());
    let parts = [
        Some(req.device_name.clone()),
        device.client_version,
        device.os,
    ];
    let words: Vec<String> = parts
        .into_iter()
        .flatten()
        .map(|part| part.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|part| !part.is_empty())
        .collect();
    words.join(", ").chars().take(200).collect()
}

/// Guesses from many addresses still count against the one account.
pub(super) fn count_guess(state: &AppState, login: &str) -> ApiResult<()> {
    let limits = &state.config().limits;
    state
        .account_limiter
        .check(
            &login.to_owned(),
            limits.login_attempts_per_minute.saturating_mul(2),
            ACCOUNT_GUESS_PERIOD,
        )
        .map_err(|wait| Error(ApiError::rate_limited(ratelimit::retry_ms(wait))))
}

async fn login_checked(
    state: &AppState,
    req: LoginRequest,
    ip: std::net::IpAddr,
) -> ApiResult<Json<AuthResponse>> {
    let mut fields = Fields::new();
    let device_name = fields.check("device_name", validate::device_name(&req.device_name));
    if req.password.chars().count() > validate::MAX_PASSWORD_CHARS {
        fields.add("password", "is too long");
    }
    fields.finish()?;
    let device_name = device_name.unwrap_or_default();

    let login = login_name(&req.username);
    count_guess(state, &login)?;
    // Whether a name is taken, or by how many, is not told to whoever asks.
    let handle = db::auth::resolve_handle(&state.db.read, &login)
        .await?
        .unwrap_or(None);
    let credentials = match &handle {
        Some(handle) => db::auth::credentials_by_username(&state.db.read, handle).await?,
        None => None,
    };
    let hash = credentials.as_ref().map(|c| c.password_hash.clone());
    // Unknown users are checked against a dummy hash, so they take as long and never verify.
    let verified = auth::verify_password(req.password, hash).await?;
    let Some(credentials) = credentials.filter(|_| verified) else {
        // Said to every older client, so it does not tell which accounts have moved.
        return Err(Error::new(
            ErrorCode::InvalidCredentials,
            if req.derived {
                "Wrong name or password. If several people have your name, add its # number."
            } else {
                "Wrong name or password. If several people have your name, add its # number. If \
                 you used a newer Hermes with this account, update this one first."
            },
        ));
    };
    // Asked before the code, so the code is only used once: by the sign-in that restores it.
    let pending = state
        .cache()
        .users
        .get(&credentials.user_id)
        .and_then(|u| u.deletion_requested_at);
    if let Some(requested_at) = pending
        && !req.restore
    {
        let deletes_at =
            crate::accounts::deletes_at(requested_at, state.config().accounts.deletion_grace_days);
        return Err(Error(ApiError {
            deletes_at: Some(deletes_at),
            ..ApiError::new(
                ErrorCode::AccountPendingDeletion,
                "This account is scheduled for deletion. The desktop app can restore it when you sign in.",
            )
        }));
    }
    if let Some(secret) = &credentials.totp_secret {
        let now = u64::try_from(now_ms() / 1000).unwrap_or(0);
        match req.totp.as_deref() {
            None => {
                return Err(Error::new(
                    ErrorCode::TwoFactorRequired,
                    "Enter the code from your authenticator",
                ));
            }
            Some(code) => {
                let Some(step) = auth::totp::matching_step(secret, code, now) else {
                    return Err(Error::new(
                        ErrorCode::InvalidCredentials,
                        "That code is not right",
                    ));
                };
                if !db::auth::use_totp_step(&state.db.write, credentials.user_id, step).await? {
                    return Err(Error::new(
                        ErrorCode::InvalidCredentials,
                        "That code was used already. Wait for the next one.",
                    ));
                }
            }
        }
    }
    if credentials.disabled {
        return Err(Error::new(
            ErrorCode::AccountDisabled,
            "This account is disabled",
        ));
    }
    if pending.is_some() {
        let _writes = state.writes.lock().await;
        // Checked again under the lock: another sign-in may have restored it, or the purge run.
        if state.cache().pending_deletion(credentials.user_id) {
            crate::accounts::restore(state, credentials.user_id).await?;
            tracing::info!(
                target: AUTH,
                "{} restored their account",
                logging::who(state, credentials.user_id)
            );
        } else if state
            .cache()
            .users
            .get(&credentials.user_id)
            .is_none_or(|u| u.disabled)
        {
            return Err(Error::new(
                ErrorCode::InvalidCredentials,
                "This account no longer exists",
            ));
        }
    }
    let user = state
        .cache()
        .users
        .get(&credentials.user_id)
        .map(CachedUser::current_user)
        .ok_or_else(|| Error::internal("user missing from the cache"))?;

    let token = auth::new_token();
    let mut conn = state.db.write.acquire().await?;
    insert_session(
        &mut conn,
        state,
        credentials.user_id,
        &token,
        &device_name,
        req.device,
        ip,
    )
    .await?;
    Ok(Json(AuthResponse { token, user }))
}

/// Revokes the current session and closes its gateway connections (4011).
pub async fn logout(
    State(state): State<Arc<AppState>>,
    ClientAddr(ip): ClientAddr,
    auth: Auth,
) -> ApiResult<StatusCode> {
    db::auth::delete_session(&state.db.write, auth.user_id, auth.session_id).await?;
    tracing::info!(
        target: AUTH,
        "{} signed out from {ip}",
        logging::who(&state, auth.user_id)
    );
    state.revoke_sessions(&[auth.session_id]);
    super::devices::revoke_sessions(&state, &[auth.session_id]).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_sessions(
    State(state): State<Arc<AppState>>,
    auth: Auth,
) -> ApiResult<Json<Vec<SessionInfo>>> {
    let sessions = db::auth::list_sessions(&state.db.read, auth.user_id).await?;
    Ok(Json(
        sessions
            .into_iter()
            .map(|s| SessionInfo {
                id: s.id,
                device_name: s.device_name,
                created_at: s.created_at,
                last_seen_at: s.last_seen_at,
                current: s.id == auth.session_id,
                device: s.device,
                last_ip: s.last_ip,
                label: s.label,
            })
            .collect(),
    ))
}

/// Renames one of my sessions; for the current one the device may also update what it says
/// about itself (a client that signed in before it sent that).
pub async fn update_session(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(session_id): Path<Id>,
    Json(req): Json<SessionPatch>,
) -> ApiResult<StatusCode> {
    if req.device.is_some() && session_id != auth.session_id {
        return Err(Error::bad_request(
            "Only the device itself can say what it is",
        ));
    }
    let label = match &req.label {
        None => None,
        Some(None) => Some(None),
        Some(Some(text)) if text.trim().is_empty() => Some(None),
        Some(Some(text)) => {
            Some(Some(validate::device_name(text).map_err(|problem| {
                validate::field_error("label", problem)
            })?))
        }
    };
    let device = req.device.map(validate::device_details);
    let found = db::auth::update_session(
        &state.db.write,
        auth.user_id,
        session_id,
        label.as_ref().map(|l| l.as_deref()),
        device.as_ref(),
    )
    .await?;
    if found {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Error::not_found("session"))
    }
}

/// Revokes one of the caller's own sessions and closes its gateway connections (4011).
pub async fn delete_session(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(session_id): Path<Id>,
) -> ApiResult<StatusCode> {
    if db::auth::delete_session(&state.db.write, auth.user_id, session_id).await? {
        state.revoke_sessions(&[session_id]);
        super::devices::revoke_sessions(&state, &[session_id]).await?;
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Error::not_found("session"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_modes() {
        use RegistrationMode::*;
        let code = |r: ApiResult<()>| r.err().map(|e| e.0.code);
        // First user: invite required in every mode.
        for mode in [Open, InviteOnly, Closed] {
            assert_eq!(code(check_mode(mode, true, true)), None);
            assert_eq!(
                code(check_mode(mode, true, false)),
                Some(ErrorCode::RegistrationClosed)
            );
        }
        assert_eq!(code(check_mode(Open, false, false)), None);
        assert_eq!(code(check_mode(Open, false, true)), None);
        assert_eq!(code(check_mode(InviteOnly, false, true)), None);
        assert_eq!(
            code(check_mode(InviteOnly, false, false)),
            Some(ErrorCode::RegistrationClosed)
        );
        assert_eq!(
            code(check_mode(Closed, false, true)),
            Some(ErrorCode::RegistrationClosed)
        );
    }
}
