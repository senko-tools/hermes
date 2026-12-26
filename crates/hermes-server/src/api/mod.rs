//! REST API under `/api/v1` (PLAN.md section 10): routers per resource, validation and the
//! mapping of errors to HTTP responses.

mod account;
mod admin;
mod attachments;
mod audit;
mod auth;
pub(crate) mod bots;
mod channel_keys;
mod channels;
pub mod conn_limit;
pub mod devices;
pub mod dms;
mod email;
mod emojis;
mod friends;
pub(crate) mod instance;
mod invites;
pub mod key_recovery;
pub(crate) mod members;
mod messages;
pub mod pages;
mod perms;
mod polls;
mod reports;
mod roles;
mod search;
mod spaces;
mod threads;
pub mod updates;
mod users;
mod validate;
mod voice;
mod webhooks;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::connect_info::Connected;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{ConnectInfo, DefaultBodyLimit};
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::http::{Extensions, HeaderMap, StatusCode, Version};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::serve::IncomingStream;
use hermes_proto::id::Id;
use hermes_proto::{ApiError, ErrorBody, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpListener;
use tower_http::compression::CompressionLayer;
use tower_http::timeout::TimeoutBody;

use self::conn_limit::{Capped, Caps};
use crate::config::ProxyRange;
use crate::ratelimit;
use crate::state::AppState;
use crate::tls::{Tls, TlsListener};

/// How long a request body may pause between pieces.
const BODY_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Largest JSON request body; uploads (`POST /attachments`) stream and have their own limit.
pub const JSON_BODY_LIMIT: usize = 256 * 1024;

/// The `/api/v1` router plus everything outside it. Must run inside a tokio runtime (the rate
/// limiters start cleanup tasks).
pub fn router(state: Arc<AppState>) -> Router {
    let trusted = &state.config().network.trusted_proxies;
    let config = state.config();
    let limits = &config.limits;
    let api = Router::new()
        .route("/gateway", get(crate::gateway::handler))
        .route("/instance", get(instance::get))
        .route(
            "/auth/register",
            ratelimit::limit_login(
                post(auth::register),
                trusted,
                limits.login_attempts_per_minute,
            ),
        )
        .route(
            "/auth/login",
            ratelimit::limit_login(post(auth::login), trusted, limits.login_attempts_per_minute),
        )
        .route(
            "/auth/prelogin",
            ratelimit::limit_login(
                post(auth::prelogin),
                trusted,
                limits.login_attempts_per_minute.saturating_mul(2),
            ),
        )
        .route(
            "/auth/email-code",
            ratelimit::limit_login(
                post(email::register_code),
                trusted,
                limits.login_attempts_per_minute,
            ),
        )
        .route(
            "/auth/reset",
            ratelimit::limit_login(
                post(email::ask_reset),
                trusted,
                limits.login_attempts_per_minute,
            ),
        )
        .route(
            "/auth/reset/finish",
            ratelimit::limit_login(
                post(email::finish_reset),
                trusted,
                limits.login_attempts_per_minute,
            ),
        )
        .route("/auth/logout", post(auth::logout))
        .route("/auth/sessions", get(auth::list_sessions))
        .route(
            "/auth/sessions/{id}",
            delete(auth::delete_session).patch(auth::update_session),
        )
        .route("/users/@me", get(users::me).patch(users::update_me))
        .route(
            "/users/@me/password",
            post(users::change_password).layer(DefaultBodyLimit::max(key_recovery::BODY_LIMIT)),
        )
        .route("/users/@me/username", post(users::change_username))
        .route("/users/@me/email", get(email::get).post(email::set))
        .route("/users/@me/email/confirm", post(email::confirm))
        .route("/users/@me/email/remove", post(email::remove))
        .route("/admin/email/test", post(email::test))
        .route("/users/@me/devices", put(devices::register))
        .route("/users/devices", post(devices::query))
        .route(
            "/users/@me/key-backup",
            get(key_recovery::get_backup)
                .put(key_recovery::put_backup)
                .delete(key_recovery::delete_backup)
                .layer(DefaultBodyLimit::max(key_recovery::BODY_LIMIT)),
        )
        .route(
            "/users/@me/key-links",
            get(key_recovery::list_links).post(key_recovery::start_link),
        )
        .route(
            "/users/@me/key-links/{id}",
            patch(key_recovery::step_link)
                .delete(key_recovery::end_link)
                .layer(DefaultBodyLimit::max(key_recovery::BODY_LIMIT)),
        )
        .route(
            "/users/@me/key-requests",
            get(channel_keys::requests).post(channel_keys::request_all),
        )
        .route(
            "/channels/{id}/keys",
            get(channel_keys::get).put(channel_keys::deliver),
        )
        .route("/channels/{id}/keys/members", get(channel_keys::members))
        .route(
            "/channels/{id}/keys/epochs",
            post(channel_keys::start_epoch),
        )
        .route("/channels/{id}/keys/requests", post(channel_keys::request))
        .route(
            "/channels/{id}/keys/requests/decline",
            post(channel_keys::decline),
        )
        .route(
            "/channels/{id}/key-policy",
            get(channel_keys::channel_policy).put(channel_keys::set_channel_policy),
        )
        .route(
            "/spaces/{id}/key-policy",
            get(channel_keys::space_policy).put(channel_keys::set_space_policy),
        )
        .route("/users/@me/friends", get(friends::list).post(friends::add))
        .route(
            "/users/@me/friends/{id}",
            put(friends::accept).delete(friends::remove),
        )
        .route("/users/@me/mentions", get(users::mentions))
        .route(
            "/users/@me/privacy",
            get(users::privacy).patch(users::update_privacy),
        )
        .route(
            "/users/@me/notification-settings/{target_id}",
            put(users::put_notification_setting).delete(users::delete_notification_setting),
        )
        .route("/users/@me/2fa", get(account::two_factor))
        .route("/users/@me/2fa/begin", post(account::two_factor_begin))
        .route("/users/@me/2fa/confirm", post(account::two_factor_confirm))
        .route("/users/@me/2fa/disable", post(account::two_factor_disable))
        .route("/users/@me/blocks", get(account::blocks))
        .route(
            "/users/@me/blocks/{id}",
            put(account::block).delete(account::unblock),
        )
        .route("/users/@me/export", get(account::export))
        .route("/users/@me/delete", post(account::delete))
        .route(
            "/channels/{id}/messages/bulk-delete",
            post(messages::bulk_delete),
        )
        .route(
            "/channels/{id}/messages/{mid}/report",
            post(reports::create),
        )
        .route("/spaces/{id}/reports", get(reports::list))
        .route("/spaces/{id}/reports/{rid}", delete(reports::resolve))
        .route("/admin/users/{id}/detail", get(admin::user_detail))
        .route("/admin/log", get(admin::log))
        .route("/admin/health", get(admin::health))
        .route("/admin/checks", get(admin::checks))
        .route(
            "/admin/settings",
            get(admin::settings).patch(admin::update_settings),
        )
        .route("/admin/reports", get(admin::reports))
        .route("/admin/reports/{id}", delete(admin::resolve_report))
        .route("/users/{id}", get(users::get))
        .route("/search", get(search::search))
        .route("/admin/users", get(admin::list_users))
        .route(
            "/admin/users/{id}",
            patch(admin::update_user).delete(admin::delete_user),
        )
        .route("/spaces", post(spaces::create))
        .route("/spaces/{id}", patch(spaces::update).delete(spaces::delete))
        .route("/spaces/{id}/transfer", post(spaces::transfer))
        .route("/spaces/{id}/members", get(members::list))
        .route(
            "/spaces/{id}/members/{uid}",
            patch(members::update).delete(members::remove),
        )
        .route("/spaces/{id}/members/{uid}/timeout", put(members::timeout))
        .route("/spaces/{id}/bans", get(members::list_bans))
        .route(
            "/spaces/{id}/bans/{uid}",
            put(members::ban).delete(members::unban),
        )
        .route("/spaces/{id}/audit-log", get(audit::list))
        .route("/spaces/{id}/emojis", post(emojis::create))
        .route(
            "/spaces/{id}/emojis/{eid}",
            patch(emojis::update).delete(emojis::delete),
        )
        .route("/spaces/{id}/roles", post(roles::create))
        .route("/spaces/{id}/roles/order", put(roles::reorder))
        .route(
            "/spaces/{id}/roles/{rid}",
            patch(roles::update).delete(roles::delete),
        )
        .route("/spaces/{id}/channels", post(channels::create))
        .route("/spaces/{id}/channels/order", put(channels::reorder))
        .route(
            "/channels/{id}",
            patch(channels::update).delete(channels::delete),
        )
        .route(
            "/channels/{id}/overrides/{role_id}",
            put(channels::put_override).delete(channels::delete_override),
        )
        .route(
            "/channels/{id}/messages",
            get(messages::history).post(messages::send),
        )
        .route(
            "/channels/{id}/messages/{mid}",
            get(messages::get)
                .patch(messages::edit)
                .delete(messages::delete),
        )
        .route(
            "/channels/{id}/messages/{mid}/attachments/{aid}",
            delete(messages::remove_attachment),
        )
        .route(
            "/channels/{id}/messages/{mid}/pin",
            put(messages::pin).delete(messages::unpin),
        )
        .route("/channels/{id}/pins", get(messages::pins))
        .route(
            "/channels/{id}/messages/{mid}/reactions/{emoji}",
            put(messages::add_reaction).delete(messages::remove_own_reaction),
        )
        .route(
            "/channels/{id}/messages/{mid}/reactions",
            get(messages::reactors),
        )
        .route(
            "/channels/{id}/messages/{mid}/reactions/{emoji}/{uid}",
            delete(messages::remove_reaction),
        )
        .route("/channels/{id}/messages/{mid}/poll/votes", put(polls::vote))
        .route(
            "/channels/{id}/messages/{mid}/poll/close",
            post(polls::close),
        )
        .route("/channels/{id}/messages/{mid}/thread", post(threads::open))
        .route("/channels/{id}/threads", get(threads::list))
        .route("/threads/{id}", get(threads::get))
        .route(
            "/channels/{id}/webhooks",
            get(webhooks::list).post(webhooks::create),
        )
        .route("/channels/{id}/webhooks/{wid}", delete(webhooks::delete))
        .route("/webhooks/{id}/{token}", post(webhooks::post))
        .route("/users/@me/bots", get(bots::list_own).post(bots::create))
        .route(
            "/users/@me/bots/{id}",
            patch(bots::update).delete(bots::delete),
        )
        .route("/users/@me/bots/{id}/key", put(bots::set_key))
        .route("/bots/{name}", get(bots::get))
        .route("/spaces/{id}/bots", get(bots::list))
        .route(
            "/spaces/{id}/bots/{bot}",
            put(bots::put).delete(bots::remove),
        )
        .route("/channels/{id}/letterbox", put(bots::put_letterbox))
        .route("/channels/{id}/bots/{bot}/calls", post(bots::call))
        .route(
            "/channels/{id}/bots/{bot}/reading",
            put(bots::let_read).delete(bots::stop_reading),
        )
        // Only for bots, and all there is for them.
        .route("/bot", get(bots::me))
        .route("/bot/commands", put(bots::set_commands))
        .route("/bot/devices", post(bots::devices_of))
        .route("/bot/channels/{id}/messages", post(bots::send))
        .route("/bot/channels/{id}/keys", get(bots::keys_of))
        .route(
            "/bot/channels/{id}/messages/{mid}",
            patch(bots::edit).delete(bots::delete_message),
        )
        .route("/bot/calls/{call}/replies", post(bots::reply))
        .route("/bot/spaces/{id}/members/{uid}", delete(bots::kick))
        .route("/bot/spaces/{id}/members/{uid}/timeout", put(bots::timeout))
        .route(
            "/bot/spaces/{id}/bans/{uid}",
            put(bots::ban).delete(bots::unban),
        )
        .route("/channels/{id}/typing", post(messages::typing))
        .route("/channels/{id}/ack", post(messages::ack))
        .route("/attachments", post(attachments::upload))
        .route(
            "/attachments/{id}/thumb",
            get(attachments::thumb).put(attachments::set_poster),
        )
        .route("/attachments/{id}/{filename}", get(attachments::download))
        .route("/dms", get(dms::list).post(dms::create))
        .route("/dms/{id}", delete(dms::close))
        .route("/dms/{id}/accept", post(dms::accept))
        .route(
            "/dms/{id}/recipients/{uid}",
            put(dms::add_recipient).delete(dms::remove_recipient),
        )
        .route(
            "/spaces/{id}/invites",
            post(invites::create).get(invites::list),
        )
        .route(
            "/invites/{code}",
            get(invites::preview)
                .post(invites::join)
                .delete(invites::delete),
        )
        .route("/voice/join", post(voice::join))
        .route("/voice/leave", post(voice::leave))
        .route("/voice/@me", patch(voice::update_me))
        .route(
            "/spaces/{id}/voice-states/{uid}",
            patch(voice::update_state),
        )
        .route("/channels/{id}/call/ring", post(voice::ring))
        .route("/channels/{id}/call/decline", post(voice::decline))
        .route("/channels/{id}/call/silence", post(voice::silence))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .layer(CompressionLayer::new().gzip(true).compress_when(
            |_: StatusCode, _: Version, headers: &HeaderMap, _: &Extensions| {
                headers
                    .get(CONTENT_TYPE)
                    .is_some_and(|t| t.as_bytes().starts_with(b"application/json"))
            },
        ))
        .layer(axum::middleware::map_request(limit_body_idle))
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(tokio::sync::Semaphore::new(
                limits.max_inflight_requests.max(1) as usize,
            )),
            limit_inflight,
        ));
    let api = ratelimit::limit_rest(api, trusted, limits.requests_per_second);
    let public = Router::new()
        .route("/healthz", get(healthz))
        .route("/", get(pages::landing))
        .route("/invite/{code}", get(pages::invite));
    let public = ratelimit::limit_public(public, trusted, ratelimit::PUBLIC_PER_SECOND);
    let updates = update_store(updates::Store::of(&state.config()), trusted);
    Router::new()
        .nest("/api/v1", api)
        .merge(public)
        .nest(hermes_proto::updates::PATH, updates)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            log_request,
        ))
        .with_state(state)
}

/// The update store's routes, with their limits.
fn update_store<S: Clone + Send + Sync + 'static>(
    store: updates::Store,
    trusted: &[ProxyRange],
) -> Router<S> {
    ratelimit::limit_public(
        updates::router(store),
        trusted,
        ratelimit::UPDATES_PER_SECOND,
    )
    .layer(axum::middleware::map_request(limit_body_idle))
}

/// An update store without a chat server (`hermes-server updates`), at the same addresses.
/// `trusted` are the proxies in front of it.
pub fn update_store_router(store: updates::Store, trusted: &[ProxyRange]) -> Router {
    Router::new().nest(hermes_proto::updates::PATH, update_store(store, trusted))
}

/// The `requests` log topic: one line per request, once its answer starts (a download's time
/// is until its first bytes). The query string is left out: it can hold search text.
async fn log_request(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    if !tracing::enabled!(target: crate::logging::REQUESTS, tracing::Level::INFO) {
        return next.run(request).await;
    }
    let started = std::time::Instant::now();
    let method = request.method().clone();
    let path = loggable(request.uri().path());
    let from = match request.extensions().get::<ConnectInfo<PeerAddr>>() {
        Some(ConnectInfo(PeerAddr(peer))) => state.client_ip(*peer, request.headers()).to_string(),
        None => "-".to_owned(),
    };
    let response = next.run(request).await;
    tracing::info!(
        target: crate::logging::REQUESTS,
        "{from} {method} {path} {} {} ms",
        response.status().as_u16(),
        started.elapsed().as_millis()
    );
    response
}

/// A webhook's address holds its token, which has no place in a log.
fn loggable(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((start, _)) if path.contains("/webhooks/") && !path.contains("/channels/") => {
            format!("{start}/…")
        }
        _ => path.to_owned(),
    }
}

/// How long a request turned away by [`limit_inflight`] is asked to wait.
const BUSY_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// `limits.max_inflight_requests`: past it a request is turned away at once (`RATE_LIMITED`,
/// which clients already wait out) instead of queueing behind the others. Uploads are left out:
/// a slow one would hold its turn for as long as its body takes.
async fn limit_inflight(
    axum::extract::State(turns): axum::extract::State<Arc<tokio::sync::Semaphore>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    if request.method() == axum::http::Method::POST
        && request.uri().path().ends_with("/attachments")
    {
        return next.run(request).await;
    }
    match turns.try_acquire_owned() {
        Ok(_turn) => next.run(request).await,
        Err(_) => {
            ratelimit::note_busy();
            ratelimit::rate_limited(BUSY_RETRY)
        }
    }
}

/// A request body that stops arriving ends the request, instead of holding it open.
async fn limit_body_idle(request: axum::extract::Request) -> axum::extract::Request {
    request.map(|body| axum::body::Body::new(TimeoutBody::new(BODY_IDLE_TIMEOUT, body)))
}

/// `GET /healthz`, for Docker and uptime checks.
async fn healthz(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> Result<&'static str, StatusCode> {
    match sqlx::query("SELECT 1").execute(&state.db.read).await {
        Ok(_) => Ok("ok"),
        Err(err) => {
            tracing::error!("health check: {err}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

async fn not_found() -> Error {
    Error::new(ErrorCode::NotFound, "Unknown endpoint")
}

/// Serves `app` on `tcp`, terminating TLS unless `tls` is [`Tls::Off`], until `shutdown`
/// completes and all connections have finished. Handlers can extract `ConnectInfo<PeerAddr>`.
pub async fn serve(
    tcp: Vec<TcpListener>,
    tls: &Tls,
    app: Router,
    caps: Caps,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let tcp = crate::bind::Listeners::new(tcp)?;
    let service = app.into_make_service_with_connect_info::<PeerAddr>();
    match tls {
        Tls::Off => {
            axum::serve(Capped::new(tcp, caps), service)
                .with_graceful_shutdown(shutdown)
                .await
        }
        Tls::Rustls { config, .. } => {
            axum::serve(
                Capped::new(TlsListener::new(tcp, config.clone())?, caps),
                service,
            )
            .with_graceful_shutdown(shutdown)
            .await
        }
    }
}

/// The client's address (see [`AppState::client_ip`]), for handlers that log it. Unspecified
/// when serving without connect info (tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddr(pub std::net::IpAddr);

impl FromRequestParts<Arc<AppState>> for ClientAddr {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        Ok(ClientAddr(
            match parts.extensions.get::<ConnectInfo<PeerAddr>>() {
                Some(ConnectInfo(PeerAddr(peer))) => state.client_ip(*peer, &parts.headers),
                None => std::net::Ipv4Addr::UNSPECIFIED.into(),
            },
        ))
    }
}

/// The TCP peer of a connection. Use [`AppState::client_ip`] for the client's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerAddr(pub SocketAddr);

impl Connected<IncomingStream<'_, Capped<crate::bind::Listeners>>> for PeerAddr {
    fn connect_info(stream: IncomingStream<'_, Capped<crate::bind::Listeners>>) -> Self {
        PeerAddr(*stream.remote_addr())
    }
}

impl Connected<IncomingStream<'_, Capped<TlsListener>>> for PeerAddr {
    fn connect_info(stream: IncomingStream<'_, Capped<TlsListener>>) -> Self {
        PeerAddr(*stream.remote_addr())
    }
}

/// An error response: `{ "error": { … } }` with the status of its code.
#[derive(Debug)]
pub struct Error(pub ApiError);

pub type ApiResult<T> = Result<T, Error>;

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Error(ApiError::new(code, message))
    }

    /// Logs `detail` and responds with a generic `INTERNAL` error.
    pub fn internal(detail: impl std::fmt::Display) -> Self {
        tracing::error!("internal error: {detail}");
        Error::new(ErrorCode::Internal, "Internal server error")
    }

    /// A request that cannot be done as asked (`BAD_REQUEST`).
    pub fn bad_request(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::BadRequest, message)
    }

    /// Not allowed, for a reason other than one missing permission (`MISSING_PERMISSION`).
    pub fn forbidden(message: impl Into<String>) -> Self {
        Error::new(ErrorCode::MissingPermission, message)
    }

    /// The person does not accept direct messages from the caller.
    pub fn dms_not_accepted() -> Self {
        Error::forbidden("This user does not accept direct messages from you")
    }

    pub fn not_found(what: &str) -> Self {
        Error::new(ErrorCode::NotFound, format!("Unknown {what}"))
    }

    pub fn missing_permission(permission: &str) -> Self {
        Error::new(
            ErrorCode::MissingPermission,
            format!("You need {permission} in this space"),
        )
    }
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        Error::internal(format!("database: {err}"))
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, axum::Json(ErrorBody::from(self.0))).into_response()
    }
}

/// `axum::Json` with rejections turned into `BAD_REQUEST` error bodies.
#[derive(Debug, Clone, Copy, Default)]
pub struct Json<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = Error;

    async fn from_request(req: Request, state: &S) -> ApiResult<Self> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(Json(value)),
            Err(rejection) => Err(json_rejection(rejection)),
        }
    }
}

fn json_rejection(rejection: JsonRejection) -> Error {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return Error::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "Request bodies may be at most {} KiB",
                JSON_BODY_LIMIT / 1024
            ),
        );
    }
    Error::new(ErrorCode::BadRequest, rejection.body_text())
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

/// `axum::extract::Path` with rejections turned into `BAD_REQUEST` error bodies.
#[derive(Debug, Clone, Copy)]
pub struct Path<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for Path<T> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> ApiResult<Self> {
        match axum::extract::Path::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Path(value)) => Ok(Path(value)),
            Err(rejection) => Err(path_rejection(rejection)),
        }
    }
}

fn path_rejection(rejection: PathRejection) -> Error {
    Error::new(ErrorCode::BadRequest, rejection.body_text())
}

/// `axum::extract::Query` with rejections turned into `BAD_REQUEST` error bodies.
#[derive(Debug, Clone, Copy, Default)]
pub struct Query<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Query<T> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> ApiResult<Self> {
        match axum::extract::Query::<T>::from_request_parts(parts, state).await {
            Ok(axum::extract::Query(value)) => Ok(Query(value)),
            Err(rejection) => Err(query_rejection(rejection)),
        }
    }
}

fn query_rejection(rejection: QueryRejection) -> Error {
    Error::new(ErrorCode::BadRequest, rejection.body_text())
}

/// A user ID path segment that may also be `@me`.
pub fn user_ref(segment: &str, me: Id) -> ApiResult<Id> {
    if segment == "@me" {
        return Ok(me);
    }
    segment
        .parse()
        .map_err(|_| Error::new(ErrorCode::BadRequest, "Invalid user ID"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn requests_past_the_inflight_cap_are_turned_away() {
        let release = Arc::new(tokio::sync::Notify::new());
        let turns = Arc::new(tokio::sync::Semaphore::new(1));
        let app = Router::new()
            .route(
                "/slow",
                get({
                    let release = release.clone();
                    move || async move { release.notified().await }
                }),
            )
            .route("/attachments", post(|| async {}))
            .layer(axum::middleware::from_fn_with_state(
                turns.clone(),
                limit_inflight,
            ));
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", tcp.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(tcp, app).await });
        // reqwest is built without a default crypto provider; building a client still needs one.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::new();

        let slow = tokio::spawn({
            let (client, url) = (client.clone(), format!("{root}/slow"));
            async move { client.get(url).send().await.unwrap().status() }
        });
        while turns.available_permits() > 0 {
            tokio::task::yield_now().await;
        }
        let busy = client.get(format!("{root}/slow")).send().await.unwrap();
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(busy.headers().contains_key("retry-after"));
        // Uploads do not wait for a turn.
        let upload = client
            .post(format!("{root}/attachments"))
            .send()
            .await
            .unwrap();
        assert_eq!(upload.status(), StatusCode::OK);

        release.notify_one();
        assert_eq!(slow.await.unwrap(), StatusCode::OK);
    }
}
