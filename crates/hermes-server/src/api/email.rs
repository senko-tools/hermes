//! Email addresses and what is done with them (`crate::email`): confirming one, before an
//! account is made or later, and setting a new password with a mailed code.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use hermes_proto::api::{
    AdminTestEmailRequest, EmailAddress, EmailCodeRequest, EmailMode, RemoveEmailRequest,
    ResetPasswordRequest, ResetRequest, ResetResponse, SetEmailRequest, TwoFactorCode,
};
use hermes_proto::{ApiError, ErrorCode};
use sqlx::SqliteConnection;

use super::validate;
use super::{ApiResult, ClientAddr, Error, Json};
use crate::auth::{self, Auth};
use crate::db::{self, email::Purpose};
use crate::email::{self, CODE_MS};
use crate::logging::{self, AUTH};
use crate::state::AppState;
use crate::time::now_ms;

/// Accounts one address gets reset codes for.
const RESET_ACCOUNTS: i64 = 5;

fn wrong_code() -> Error {
    Error::new(
        ErrorCode::InvalidCredentials,
        "That code is not right, or it is too old. Ask for a new one.",
    )
}

fn uses_email(state: &AppState) -> ApiResult<EmailMode> {
    match email::mode(state) {
        EmailMode::Off => Err(Error::not_found("page: this server does not use email")),
        mode => Ok(mode),
    }
}

fn checked(typed: &str) -> ApiResult<String> {
    email::address(typed).map_err(|problem| validate::field_error("email", problem))
}

/// What the person hears when a mail did not go out; admins find the reason in the log.
fn not_sent(err: String) -> Error {
    tracing::warn!(target: AUTH, "a code was not mailed: {err}");
    Error::new(
        ErrorCode::BadRequest,
        "The mail could not be sent. Try again later, or tell whoever runs this server.",
    )
}

/// Mails a code that confirms `to`.
async fn mail_code(
    state: &AppState,
    purpose: Purpose,
    user: Option<hermes_proto::id::Id>,
    to: &str,
) -> ApiResult<()> {
    let code = email::new_code();
    let expires = now_ms() + CODE_MS;
    let mut conn = state.db.write.acquire().await?;
    db::email::clear_expired(&mut *conn, now_ms()).await?;
    let hash = email::code_hash(&code);
    db::email::put_code(&mut conn, &hash, purpose, user, to, expires).await?;
    drop(conn);
    let body = format!(
        "Your code: {code}\n\nType it in Hermes to confirm this address. It works for 30 minutes. \
         If you did not ask for it, you can ignore this mail."
    );
    email::send(state, to, "confirm your address", &body)
        .await
        .map_err(not_sent)
}

/// `POST /auth/email-code`: a code for the address of an account about to be made.
pub async fn register_code(
    State(state): State<Arc<AppState>>,
    ClientAddr(ip): ClientAddr,
    Json(req): Json<EmailCodeRequest>,
) -> ApiResult<StatusCode> {
    uses_email(&state)?;
    let to = checked(&req.email)?;
    // Only for those who could go on to register: this is not for mailing strangers.
    super::auth::may_register(&state, req.invite_code.as_deref()).await?;
    email::count_stranger(&state, ip)
        .map_err(|wait| Error(ApiError::rate_limited(crate::ratelimit::retry_ms(wait))))?;
    mail_code(&state, Purpose::Register, None, &to).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The confirmed address of an account being made, whose code is used up here.
pub async fn take_register_code(
    conn: &mut SqliteConnection,
    typed: &str,
    code: &str,
) -> ApiResult<String> {
    let to = checked(typed)?;
    let hash = email::code_hash(code);
    let known = db::email::code(&mut *conn, &hash, Purpose::Register, now_ms()).await?;
    if known.is_none_or(|c| c.email != to) || !db::email::use_code(conn, &hash).await? {
        return Err(validate::field_error(
            "email_code",
            "is not right, or too old",
        ));
    }
    Ok(to)
}

async fn check_password(state: &AppState, auth: &Auth, password: String) -> ApiResult<()> {
    if password.chars().count() > validate::MAX_PASSWORD_CHARS {
        return Err(validate::field_error("password", "is too long"));
    }
    let hash = db::auth::password_hash(&state.db.read, auth.user_id).await?;
    if auth::verify_password(password, hash).await? {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::InvalidCredentials,
        "The password is wrong",
    ))
}

pub async fn get(State(state): State<Arc<AppState>>, auth: Auth) -> ApiResult<Json<EmailAddress>> {
    let email = db::email::address(&state.db.read, auth.user_id).await?;
    Ok(Json(EmailAddress { email }))
}

/// Mails a code to a new address; it counts once that comes back.
pub async fn set(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<SetEmailRequest>,
) -> ApiResult<StatusCode> {
    uses_email(&state)?;
    state.throttle(auth.user_id, crate::ratelimit::Action::Password)?;
    let to = checked(&req.email)?;
    check_password(&state, &auth, req.password).await?;
    mail_code(&state, Purpose::Confirm, Some(auth.user_id), &to).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn confirm(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<TwoFactorCode>,
) -> ApiResult<Json<EmailAddress>> {
    state.throttle(auth.user_id, crate::ratelimit::Action::Password)?;
    let hash = email::code_hash(&req.code);
    let mut tx = state.db.write.begin().await?;
    let known = db::email::code(&mut *tx, &hash, Purpose::Confirm, now_ms()).await?;
    let new = known
        .filter(|c| c.user_id == Some(auth.user_id))
        .ok_or_else(wrong_code)?
        .email;
    let old = db::email::address(&mut *tx, auth.user_id).await?;
    db::email::set_address(&mut *tx, auth.user_id, Some(&new)).await?;
    // A reset code on its way to the old address must not work any more either.
    db::email::forget_codes(&mut *tx, auth.user_id).await?;
    tx.commit().await?;
    if let Some(old) = old.filter(|old| *old != new) {
        tell_of_change(&state, &auth, old);
    }
    Ok(Json(EmailAddress { email: Some(new) }))
}

fn tell_of_change(state: &Arc<AppState>, auth: &Auth, old: String) {
    let body = format!(
        "The account {} does not use this address any more. If that was not you, change your \
         password now and tell whoever runs the server.",
        handle(state, auth.user_id)
    );
    email::send_later(state, old, "your address was changed", body);
}

fn handle(state: &AppState, user: hermes_proto::id::Id) -> String {
    let cache = state.cache();
    cache
        .users
        .get(&user)
        .map(|u| u.user.handle())
        .unwrap_or_default()
}

pub async fn remove(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<RemoveEmailRequest>,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, crate::ratelimit::Action::Password)?;
    if email::mode(&state) == EmailMode::Required {
        return Err(Error::forbidden(
            "This server needs an email address for every account. You can change it.",
        ));
    }
    check_password(&state, &auth, req.password).await?;
    let mut tx = state.db.write.begin().await?;
    let old = db::email::address(&mut *tx, auth.user_id).await?;
    db::email::set_address(&mut *tx, auth.user_id, None).await?;
    db::email::forget_codes(&mut *tx, auth.user_id).await?;
    tx.commit().await?;
    if let Some(old) = old {
        tell_of_change(&state, &auth, old);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /auth/reset`: mails codes to an address or to the account of that name. The answer is
/// always the same, and as quick: it does not tell whether there is such an account.
pub async fn ask_reset(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ResetRequest>,
) -> ApiResult<StatusCode> {
    uses_email(&state)?;
    let later = state.clone();
    tokio::spawn(async move {
        if let Err(Error(err)) = mail_reset(&later, &req.login).await {
            tracing::warn!(target: AUTH, "a reset was not mailed: {}", err.message);
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

async fn mail_reset(state: &AppState, login: &str) -> ApiResult<()> {
    let mut accounts = Vec::new();
    if let Ok(address) = email::address(login) {
        for (id, name) in db::email::accounts_of(&state.db.read, &address, RESET_ACCOUNTS).await? {
            accounts.push((id, name, address.clone()));
        }
    } else {
        let login = super::auth::login_name(login);
        let name = db::auth::resolve_handle(&state.db.read, &login)
            .await?
            .unwrap_or(None);
        if let Some(name) = name
            && let Some(known) = db::auth::credentials_by_username(&state.db.read, &name).await?
            && !known.disabled
            && let Some(address) = db::email::address(&state.db.read, known.user_id).await?
        {
            accounts.push((known.user_id, name, address));
        }
    }
    if accounts.is_empty() {
        return Ok(());
    }
    // One mail, however many accounts: each has a code of its own.
    let to = accounts[0].2.clone();
    let mut lines = Vec::new();
    let mut conn = state.db.write.acquire().await?;
    db::email::clear_expired(&mut *conn, now_ms()).await?;
    for (id, name, address) in &accounts {
        let code = email::new_code();
        let (hash, expires) = (email::code_hash(&code), now_ms() + CODE_MS);
        db::email::put_code(
            &mut conn,
            &hash,
            Purpose::Reset,
            Some(*id),
            address,
            expires,
        )
        .await?;
        lines.push(format!("Code for {name}: {code}"));
    }
    drop(conn);
    let body = format!(
        "{}\n\nType it in Hermes to choose a new password. It works for 30 minutes. This signs out \
         all devices of the account. Older messages then need your recovery key, or a device that \
         still has them.\n\nIf you did not ask for this, ignore this mail: nothing has changed.",
        lines.join("\n")
    );
    email::send(state, &to, "a new password", &body)
        .await
        .map_err(Error::internal)
}

/// `POST /auth/reset/finish`: a new password for the account the code was mailed for. It resets
/// the sign-in only: the lock the old password had on the account's keys goes, and nothing here
/// could open them.
pub async fn finish_reset(
    State(state): State<Arc<AppState>>,
    ClientAddr(ip): ClientAddr,
    Json(req): Json<ResetPasswordRequest>,
) -> ApiResult<Json<ResetResponse>> {
    uses_email(&state)?;
    validate::password_or_secret(
        &req.new_password,
        req.kdf.as_ref(),
        state.config().registration.min_password_length,
    )
    .map_err(|problem| validate::field_error("new_password", problem))?;
    let hash = email::code_hash(&req.code);
    let user = db::email::code(&state.db.read, &hash, Purpose::Reset, now_ms())
        .await?
        .and_then(|code| code.user_id)
        .ok_or_else(wrong_code)?;
    let name = handle(&state, user);
    let known = db::auth::credentials_by_username(&state.db.read, &name)
        .await?
        .filter(|known| known.user_id == user && !known.disabled)
        .ok_or_else(wrong_code)?;
    if req.kdf.is_none()
        && matches!(
            db::auth::password_kdf(&state.db.read, &name).await?,
            Some(Some(_))
        )
    {
        return Err(validate::field_error(
            "new_password",
            "must stay on your device: update Hermes first",
        ));
    }
    if let Some(secret) = &known.totp_secret {
        let Some(code) = req.totp.as_deref() else {
            return Err(Error::new(
                ErrorCode::TwoFactorRequired,
                "Enter the code from your authenticator",
            ));
        };
        // Whoever reads the mail must not be able to try all the codes there are.
        super::auth::count_guess(&state, &name)?;
        let now = u64::try_from(now_ms() / 1000).unwrap_or(0);
        let used = match auth::totp::matching_step(secret, code, now) {
            Some(step) => db::auth::use_totp_step(&state.db.write, user, step).await?,
            None => false,
        };
        if !used {
            return Err(Error(ApiError::new(
                ErrorCode::InvalidCredentials,
                "The code from your authenticator is not right, or was used already",
            )));
        }
    }
    let password_hash = auth::hash_password(req.new_password).await?;
    let mut tx = state.db.write.begin().await?;
    if !db::email::use_code(&mut *tx, &hash).await? {
        return Err(wrong_code());
    }
    db::email::forget_codes(&mut *tx, user).await?;
    db::auth::set_password_hash(&mut tx, user, &password_hash, req.kdf.as_ref()).await?;
    db::key_backups::drop_password_lock(&mut tx, user).await?;
    let nobody = hermes_proto::id::Id(0);
    let revoked = db::auth::delete_other_sessions(&mut tx, user, nobody).await?;
    tx.commit().await?;
    state.revoke_sessions(&revoked);
    super::devices::revoke_sessions(&state, &revoked).await?;
    tracing::info!(
        target: AUTH,
        "{} set a new password by email from {ip}",
        logging::who(&state, user)
    );
    Ok(Json(ResetResponse { username: name }))
}

/// Tells the account's address of a sign-in.
pub async fn tell_of_sign_in(state: &Arc<AppState>, user: hermes_proto::id::Id, device: &str) {
    if email::mode(state) == EmailMode::Off {
        return;
    }
    let Ok(Some(to)) = db::email::address(&state.db.read, user).await else {
        return;
    };
    let body = format!(
        "Someone signed in to {} on this device: {device}\n\nIf that was you, all is well. If not, \
         sign that device out in Hermes under Settings, Account, and change your password.",
        handle(state, user)
    );
    email::send_later(state, to, "a new sign-in", body);
}

/// `POST /admin/email/test`: a mail to the admin's choice. They are told what went wrong.
pub async fn test(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Json(req): Json<AdminTestEmailRequest>,
) -> ApiResult<StatusCode> {
    super::admin::require_admin(&state, auth.user_id)?;
    state.throttle(auth.user_id, crate::ratelimit::Action::Password)?;
    let to = checked(&req.email)?;
    email::test(&state, &to)
        .await
        .map_err(|err| Error::bad_request(format!("The mail was not sent: {err}")))?;
    Ok(StatusCode::NO_CONTENT)
}
