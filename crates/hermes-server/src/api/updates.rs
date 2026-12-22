//! `/updates`: the desktop app's updates (`hermes_proto::updates`), for servers that host them
//! (`[updates]` in the config). Reading needs no account. Publishing needs none either: a
//! release is taken only if a trusted key signed it, and a file only if such a release names it.

use std::collections::HashSet;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use hermes_proto::ErrorCode;
use hermes_proto::updates::{
    Envelope, LATEST, Latest, Manifest, Object, Published, Version, is_hash,
};
use tower::ServiceExt as _;
use tower_http::services::ServeFile;

use super::{ApiResult, Error, Json, Path};
use crate::config::Config;
use crate::state::AppState;

/// The largest `latest.json`: mostly release notes.
const ENVELOPE_LIMIT: usize = 1024 * 1024;
/// The release before the newest stays, for apps that are downloading it.
const PREVIOUS: &str = "previous.json";
/// A release whose files are on their way.
const PENDING: &str = "pending.json";

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/latest.json", get(latest))
        .route(
            "/publish",
            post(publish).layer(DefaultBodyLimit::max(ENVELOPE_LIMIT)),
        )
        .route(
            "/objects/{hash}",
            get(object)
                .put(put_object)
                .layer(DefaultBodyLimit::disable()),
        )
}

fn key(text: &str) -> Option<VerifyingKey> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()?;
    VerifyingKey::from_bytes(&bytes.try_into().ok()?).ok()
}

/// The keys releases may be signed with, or the text that is not one.
pub fn keys(config: &Config) -> Result<Vec<VerifyingKey>, String> {
    let set = &config.updates.public_keys;
    if !set.is_empty() {
        return (set.iter())
            .map(|k| key(k).ok_or_else(|| k.clone()))
            .collect();
    }
    let built_in = option_env!("HERMES_UPDATE_PUBLIC_KEY").unwrap_or_default();
    Ok(built_in.split(',').filter_map(key).collect())
}

fn open(config: &Config, envelope: &Envelope) -> Result<Latest, String> {
    let keys = keys(config)?;
    envelope.open(|text, signature| {
        let Some(signature) = base64::engine::general_purpose::STANDARD
            .decode(signature)
            .ok()
            .and_then(|bytes| Signature::from_slice(&bytes).ok())
        else {
            return false;
        };
        keys.iter()
            .any(|key| key.verify_strict(text, &signature).is_ok())
    })
}

/// The store's folder, on a server that hosts updates.
fn store(config: &Config) -> ApiResult<PathBuf> {
    if !config.updates.enabled {
        return Err(Error::not_found("page"));
    }
    Ok(config.storage.data_dir.join("updates"))
}

fn store_for_upload(config: &Config) -> ApiResult<PathBuf> {
    let store = store(config)?;
    if !config.updates.accept_uploads {
        return Err(Error::forbidden("This server takes no updates"));
    }
    Ok(store)
}

fn object_path(store: &FsPath, hash: &str) -> PathBuf {
    store.join("objects").join(hash)
}

async fn latest(State(state): State<Arc<AppState>>, request: Request) -> ApiResult<Response> {
    let store = store(&state.config())?;
    serve(&store.join(LATEST), request, "application/json", "no-cache").await
}

async fn object(
    State(state): State<Arc<AppState>>,
    Path(hash): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let store = store(&state.config())?;
    if !is_hash(&hash) {
        return Err(Error::not_found("file"));
    }
    serve(
        &object_path(&store, &hash),
        request,
        "application/octet-stream",
        "public, max-age=31536000, immutable",
    )
    .await
}

/// The file, whole or the range asked for.
async fn serve(
    path: &FsPath,
    request: Request,
    content_type: &'static str,
    cache: &'static str,
) -> ApiResult<Response> {
    let mut response = match ServeFile::new(path).oneshot(request).await {
        Ok(response) => response.map(Body::new).into_response(),
        Err(never) => match never {},
    };
    if response.status() == StatusCode::NOT_FOUND {
        return Err(Error::not_found("file"));
    }
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok(response)
}

/// The release in one of the store's files, if it is there and signed.
async fn read(config: &Config, path: &FsPath) -> Option<(Envelope, Latest)> {
    let envelope: Envelope = serde_json::from_slice(&tokio::fs::read(path).await.ok()?).ok()?;
    let latest = open(config, &envelope).ok()?;
    Some((envelope, latest))
}

async fn is_there(store: &FsPath, object: &Object) -> bool {
    tokio::fs::metadata(object_path(store, &object.hash))
        .await
        .is_ok_and(|meta| meta.len() == object.size)
}

/// Everything a release consists of, as far as its manifests are there to say so.
async fn objects(store: &FsPath, latest: &Latest) -> ApiResult<Vec<Object>> {
    let mut all: Vec<Object> = latest.manifests.values().cloned().collect();
    for manifest in latest.manifests.values() {
        if !is_there(store, manifest).await {
            continue;
        }
        let bytes = tokio::fs::read(object_path(store, &manifest.hash))
            .await
            .map_err(io("read a manifest"))?;
        let named = serde_json::from_slice::<Manifest>(&bytes)
            .ok()
            .filter(|m| m.version == latest.version)
            .and_then(|m| m.objects())
            .ok_or_else(|| Error::bad_request("A manifest of this release is broken"))?;
        all.extend(named);
    }
    let mut seen = HashSet::new();
    all.retain(|o| seen.insert(o.hash.clone()));
    Ok(all)
}

/// Offers a release. Answers what is still to be uploaded; with nothing left it goes live.
async fn publish(
    State(state): State<Arc<AppState>>,
    Json(envelope): Json<Envelope>,
) -> ApiResult<Json<Published>> {
    let config = state.config();
    let store = store_for_upload(&config)?;
    let new =
        open(&config, &envelope).map_err(|why| Error::forbidden(format!("Refused: {why}")))?;
    let _publishing = state.publishing.lock().await;
    let live = read(&config, &store.join(LATEST)).await;
    if let Some((now, live)) = &live {
        if *now == envelope {
            return Ok(Json(Published {
                live: true,
                missing: Vec::new(),
            }));
        }
        // An old release, signed as it is, must not take anyone back.
        if Version::parse(&new.version) <= Version::parse(&live.version) {
            return Err(Error::new(
                ErrorCode::Conflict,
                format!("This server already has {}", live.version),
            ));
        }
    }
    tokio::fs::create_dir_all(store.join("objects"))
        .await
        .map_err(io("make the update store"))?;
    let mut missing = Vec::new();
    for object in objects(&store, &new).await? {
        if !is_there(&store, &object).await {
            missing.push(object);
        }
    }
    let text = serde_json::to_vec(&envelope)
        .map_err(|err| Error::internal(format!("a release: {err}")))?;
    let pending = store.join(PENDING);
    tokio::fs::write(&pending, text)
        .await
        .map_err(io("write a release"))?;
    if !missing.is_empty() {
        return Ok(Json(Published {
            live: false,
            missing,
        }));
    }
    if live.is_some() {
        tokio::fs::copy(store.join(LATEST), store.join(PREVIOUS))
            .await
            .map_err(io("keep the last release"))?;
    }
    tokio::fs::rename(&pending, store.join(LATEST))
        .await
        .map_err(io("put a release live"))?;
    tracing::info!("app update {} is live", new.version);
    if let Err(err) = tidy(&config, &store).await {
        tracing::warn!("old app updates were not cleared: {}", err.0.message);
    }
    Ok(Json(Published {
        live: true,
        missing,
    }))
}

/// Removes what neither the newest release nor the one before consists of. Nothing goes if it
/// is not certain what they consist of.
async fn tidy(config: &Config, store: &FsPath) -> ApiResult<()> {
    let mut keep = HashSet::new();
    for name in [LATEST, PREVIOUS] {
        if let Some((_, latest)) = read(config, &store.join(name)).await {
            keep.extend(objects(store, &latest).await?.into_iter().map(|o| o.hash));
        }
    }
    let mut dir = tokio::fs::read_dir(store.join("objects"))
        .await
        .map_err(io("list the update store"))?;
    while let Some(entry) = dir
        .next_entry()
        .await
        .map_err(io("list the update store"))?
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Objects, and uploads that were cut off.
        let ours = is_hash(name.split('.').next().unwrap_or_default());
        if ours && !keep.contains(&name) {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
    Ok(())
}

/// Takes a file the waiting release names; its bytes have to be the ones named.
async fn put_object(
    State(state): State<Arc<AppState>>,
    Path(hash): Path<String>,
    body: Body,
) -> ApiResult<StatusCode> {
    let config = state.config();
    let store = store_for_upload(&config)?;
    let wanted = match read(&config, &store.join(PENDING)).await {
        Some((_, pending)) => objects(&store, &pending).await?,
        None => Vec::new(),
    };
    let object = wanted
        .into_iter()
        .find(|o| o.hash == hash)
        .ok_or_else(|| Error::not_found("file in a release that is being published"))?;
    if is_there(&store, &object).await {
        return Ok(StatusCode::NO_CONTENT);
    }
    let path = object_path(&store, &hash);
    let part = path.with_extension(format!("part-{}", state.ids.next()));
    let received = super::attachments::receive(&part, body, object.size).await;
    let right = matches!(&received, Ok(Some((sha256, size)))
        if *size == object.size && hex(sha256) == hash);
    if !right {
        let _ = tokio::fs::remove_file(&part).await;
        received?;
        return Err(Error::bad_request(
            "These are not the bytes the release names",
        ));
    }
    tokio::fs::rename(&part, &path)
        .await
        .map_err(io("keep an update file"))?;
    Ok(StatusCode::NO_CONTENT)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn io(what: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    move |err| Error::internal(format!("{what}: {err}"))
}
