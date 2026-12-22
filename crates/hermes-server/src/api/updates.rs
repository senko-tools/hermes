//! `/updates`: the desktop app's updates (`hermes_proto::updates`), for servers that host them
//! (`[updates]` in the config). Reading needs no account. Publishing needs none either: a
//! release is taken only if a trusted key signed it, and a file only if such a release names it.
//!
//! The store also runs on its own (`hermes-server updates`), so updates don't depend on the chat
//! server being up. Its folder can be served by any web server: the names in it are the ones in
//! the addresses.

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
use crate::snowflake::Snowflake;

/// The largest `latest.json`: mostly release notes.
const ENVELOPE_LIMIT: usize = 1024 * 1024;
/// The release before the newest stays, for apps that are downloading it.
const PREVIOUS: &str = "previous.json";
/// A release whose files are on their way.
const PENDING: &str = "pending.json";

/// Where the updates are, and who may publish them.
pub struct Store {
    /// `None` = this server hosts none.
    dir: Option<PathBuf>,
    accept_uploads: bool,
    keys: Vec<VerifyingKey>,
    /// Held while a release is put into the store.
    publishing: tokio::sync::Mutex<()>,
    ids: Snowflake,
}

impl Store {
    /// A store that takes releases, in a folder of its own.
    pub fn new(dir: PathBuf, keys: Vec<VerifyingKey>) -> Self {
        Self {
            dir: Some(dir),
            accept_uploads: true,
            keys,
            publishing: Default::default(),
            ids: Snowflake::new(),
        }
    }

    /// The store of a chat server, in its data folder.
    pub fn of(config: &Config) -> Self {
        // A key that is none stops the server at its start (`Config::check`).
        let keys = keys(&config.updates.public_keys).unwrap_or_default();
        Self {
            dir: (config.updates.enabled).then(|| config.storage.data_dir.join("updates")),
            accept_uploads: config.updates.accept_uploads,
            ..Self::new(PathBuf::new(), keys)
        }
    }

    fn dir(&self) -> ApiResult<&FsPath> {
        self.dir.as_deref().ok_or_else(|| Error::not_found("page"))
    }

    fn dir_for_upload(&self) -> ApiResult<&FsPath> {
        let dir = self.dir()?;
        if !self.accept_uploads {
            return Err(Error::forbidden("This server takes no updates"));
        }
        Ok(dir)
    }

    fn open(&self, envelope: &Envelope) -> Result<Latest, String> {
        envelope.open(|text, signature| {
            let Some(signature) = base64::engine::general_purpose::STANDARD
                .decode(signature)
                .ok()
                .and_then(|bytes| Signature::from_slice(&bytes).ok())
            else {
                return false;
            };
            (self.keys.iter()).any(|key| key.verify_strict(text, &signature).is_ok())
        })
    }

    /// The release in one of the store's files, if it is there and signed.
    async fn read(&self, path: &FsPath) -> Option<(Envelope, Latest)> {
        let envelope: Envelope = serde_json::from_slice(&tokio::fs::read(path).await.ok()?).ok()?;
        let latest = self.open(&envelope).ok()?;
        Some((envelope, latest))
    }
}

/// The routes under [`hermes_proto::updates::PATH`].
pub fn router<S>(store: Store) -> Router<S> {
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
        .with_state(Arc::new(store))
}

fn key(text: &str) -> Option<VerifyingKey> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()?;
    VerifyingKey::from_bytes(&bytes.try_into().ok()?).ok()
}

/// The keys releases may be signed with (those built in when `set` names none), or the text that
/// is not one.
pub fn keys(set: &[String]) -> Result<Vec<VerifyingKey>, String> {
    if !set.is_empty() {
        return (set.iter())
            .map(|k| key(k).ok_or_else(|| k.clone()))
            .collect();
    }
    let built_in = option_env!("HERMES_UPDATE_PUBLIC_KEY").unwrap_or_default();
    Ok(built_in.split(',').filter_map(key).collect())
}

fn object_path(store: &FsPath, hash: &str) -> PathBuf {
    store.join("objects").join(hash)
}

async fn latest(State(store): State<Arc<Store>>, request: Request) -> ApiResult<Response> {
    let dir = store.dir()?;
    serve(&dir.join(LATEST), request, "application/json", "no-cache").await
}

async fn object(
    State(store): State<Arc<Store>>,
    Path(hash): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let dir = store.dir()?;
    if !is_hash(&hash) {
        return Err(Error::not_found("file"));
    }
    serve(
        &object_path(dir, &hash),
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

async fn is_there(dir: &FsPath, object: &Object) -> bool {
    tokio::fs::metadata(object_path(dir, &object.hash))
        .await
        .is_ok_and(|meta| meta.len() == object.size)
}

/// Everything a release consists of, as far as its manifests are there to say so.
async fn objects(dir: &FsPath, latest: &Latest) -> ApiResult<Vec<Object>> {
    let mut all: Vec<Object> = latest.manifests.values().cloned().collect();
    for manifest in latest.manifests.values() {
        if !is_there(dir, manifest).await {
            continue;
        }
        let bytes = tokio::fs::read(object_path(dir, &manifest.hash))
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
    State(store): State<Arc<Store>>,
    Json(envelope): Json<Envelope>,
) -> ApiResult<Json<Published>> {
    let dir = store.dir_for_upload()?;
    let new = (store.open(&envelope)).map_err(|why| Error::forbidden(format!("Refused: {why}")))?;
    let _publishing = store.publishing.lock().await;
    let live = store.read(&dir.join(LATEST)).await;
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
    tokio::fs::create_dir_all(dir.join("objects"))
        .await
        .map_err(io("make the update store"))?;
    let mut missing = Vec::new();
    for object in objects(dir, &new).await? {
        if !is_there(dir, &object).await {
            missing.push(object);
        }
    }
    let text = serde_json::to_vec(&envelope)
        .map_err(|err| Error::internal(format!("a release: {err}")))?;
    let pending = dir.join(PENDING);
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
        tokio::fs::copy(dir.join(LATEST), dir.join(PREVIOUS))
            .await
            .map_err(io("keep the last release"))?;
    }
    tokio::fs::rename(&pending, dir.join(LATEST))
        .await
        .map_err(io("put a release live"))?;
    tracing::info!("app update {} is live", new.version);
    if let Err(err) = tidy(&store, dir).await {
        tracing::warn!("old app updates were not cleared: {}", err.0.message);
    }
    Ok(Json(Published {
        live: true,
        missing,
    }))
}

/// Removes what neither the newest release nor the one before consists of. Nothing goes if it
/// is not certain what they consist of.
async fn tidy(store: &Store, dir: &FsPath) -> ApiResult<()> {
    let mut keep = HashSet::new();
    for name in [LATEST, PREVIOUS] {
        if let Some((_, latest)) = store.read(&dir.join(name)).await {
            keep.extend(objects(dir, &latest).await?.into_iter().map(|o| o.hash));
        }
    }
    let mut entries = tokio::fs::read_dir(dir.join("objects"))
        .await
        .map_err(io("list the update store"))?;
    while let Some(entry) = entries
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
    State(store): State<Arc<Store>>,
    Path(hash): Path<String>,
    body: Body,
) -> ApiResult<StatusCode> {
    let dir = store.dir_for_upload()?;
    let wanted = match store.read(&dir.join(PENDING)).await {
        Some((_, pending)) => objects(dir, &pending).await?,
        None => Vec::new(),
    };
    let object = wanted
        .into_iter()
        .find(|o| o.hash == hash)
        .ok_or_else(|| Error::not_found("file in a release that is being published"))?;
    if is_there(dir, &object).await {
        return Ok(StatusCode::NO_CONTENT);
    }
    let path = object_path(dir, &hash);
    let part = path.with_extension(format!("part-{}", store.ids.next()));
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
