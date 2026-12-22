//! `/attachments`: uploads, downloads and thumbnails (PLAN.md sections 10 and 13).

use std::path::{Path as FsPath, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use axum::body::{Body, HttpBody};
use axum::extract::{Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use hermes_proto::ErrorCode;
use hermes_proto::api::PICTURE_MAX_BYTES;
use hermes_proto::id::Id;
use hermes_proto::models::{Attachment, AttachmentRef};
use hermes_proto::permissions::Permissions;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::validate;
use super::{ApiResult, Error, Json, Path, perms};
use crate::auth::Auth;
use crate::db;
use crate::db::attachments::AttachmentRow;
use crate::state::AppState;
use crate::time::now_ms;

/// Longest filename, in bytes.
const MAX_FILENAME_BYTES: usize = 255;
/// Longest stored `Content-Type`.
const MAX_CONTENT_TYPE_LEN: usize = 127;
const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Raw body with `Content-Type` and `X-Filename` (URL-encoded) → `Attachment`, unattached until
/// a message (or avatar/icon) uses it. A sound or video may come with what its uploader
/// measured: `X-Waveform` (hex, a byte per bar) and `X-Duration-Ms`.
pub async fn upload(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<(StatusCode, Json<Attachment>)> {
    let raw_name = headers
        .get("x-filename")
        .ok_or_else(|| validate::field_error("X-Filename", "is required"))?;
    let filename = raw_name
        .to_str()
        .map_err(|_| "must be URL-encoded".to_owned())
        .and_then(filename)
        .map_err(|problem| validate::field_error("X-Filename", problem))?;
    let declared_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map_or_else(|| DEFAULT_CONTENT_TYPE.to_owned(), content_type);
    let measured = measured(&headers)?;

    let config = state.config();
    let storage = &config.storage;
    let max = u64::from(storage.max_upload_mb) * MIB;
    let too_large = || {
        Error::new(
            ErrorCode::PayloadTooLarge,
            format!("Files may be at most {} MB", storage.max_upload_mb),
        )
    };
    let declared_len = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared_len.is_some_and(|len| len > max) {
        return Err(too_large());
    }
    state.throttle(auth.user_id, crate::ratelimit::Action::Upload)?;
    // Refused before the body is read, if it is known already.
    check_user_quota(&state, auth.user_id, declared_len.unwrap_or(0)).await?;
    let _upload = state.files.upload_slot(auth.user_id).ok_or_else(|| {
        Error::new(
            ErrorCode::RateLimited,
            "Too many uploads at once; wait for one to finish",
        )
    })?;

    let id = state.ids.next();
    let part = state.files.tmp_path(id, ".part");
    let thumb_part = state.files.tmp_path(id, ".thumb.part");
    let result = receive(&part, body, max).await;
    let (sha256, size) = match result {
        Ok(Some(received)) => received,
        Ok(None) => {
            remove(&part).await;
            return Err(too_large());
        }
        Err(err) => {
            remove(&part).await;
            return Err(err);
        }
    };
    if let Err(err) = check_user_quota(&state, auth.user_id, size).await {
        remove(&part).await;
        return Err(err);
    }
    if !state.files.reserve(size, total_quota(&state)) {
        remove(&part).await;
        return Err(Error::new(
            ErrorCode::StorageFull,
            "The server's storage for uploads is full",
        ));
    }

    let stored = store(
        &state,
        &auth,
        id,
        filename,
        declared_type,
        &part,
        &thumb_part,
        sha256,
        size,
        measured,
    )
    .await;
    remove(&part).await;
    remove(&thumb_part).await;
    match stored {
        Ok(row) => Ok((StatusCode::CREATED, Json(row.to_wire()))),
        Err(err) => {
            state.files.release(size);
            state.files.remove(&sha256, id);
            Err(err)
        }
    }
}

/// What uploads may take up in all (0 = no limit), leaving room for the database if it counts.
fn total_quota(state: &AppState) -> u64 {
    let config = state.config();
    let storage = &config.storage;
    let quota = u64::from(storage.max_total_storage_gb) * GIB;
    if quota == 0 || !storage.limit_includes_messages {
        return quota;
    }
    // Never 0, which would mean no limit.
    quota
        .saturating_sub(db::database_size(&storage.data_dir))
        .max(1)
}

/// Refuses an upload of `size` bytes that takes `user` past `storage.max_user_storage_mb`.
async fn check_user_quota(state: &AppState, user: Id, size: u64) -> ApiResult<()> {
    let limit_mb = state.config().storage.max_user_storage_mb;
    if limit_mb == 0 {
        return Ok(());
    }
    let used = db::attachments::total_size_of(&state.db.read, user).await?;
    if used.saturating_add(size) > u64::from(limit_mb) * MIB {
        return Err(Error::new(
            ErrorCode::StorageFull,
            format!("You have used all of your {limit_mb} MB of storage on this server"),
        ));
    }
    Ok(())
}

/// The image `id` as an avatar, banner or server icon: `user_id` uploaded it and it is at most
/// [`PICTURE_MAX_BYTES`]. A refusal names `field`.
pub async fn own_picture(
    state: &AppState,
    id: Id,
    user_id: Id,
    field: &str,
) -> ApiResult<AttachmentRef> {
    let picture = db::spaces::own_image(&state.db.read, id, user_id)
        .await?
        .ok_or_else(|| validate::field_error(field, "must be an image you uploaded"))?;
    let size = db::attachments::get(&state.db.read, id)
        .await?
        .map_or(0, |row| row.size);
    if size > PICTURE_MAX_BYTES {
        return Err(validate::field_error(
            field,
            format!("must be at most {} MB", PICTURE_MAX_BYTES / MIB),
        ));
    }
    Ok(picture)
}

/// Streams `body` into `path`. `None` when it is larger than `max` bytes.
pub(super) async fn receive(
    path: &FsPath,
    mut body: Body,
    max: u64,
) -> ApiResult<Option<([u8; 32], u64)>> {
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|err| Error::internal(format!("create {}: {err}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let frame = frame.map_err(|err| Error::bad_request(format!("Upload failed: {err}")))?;
        let Ok(data) = frame.into_data() else {
            continue; // trailers
        };
        size += data.len() as u64;
        if size > max {
            return Ok(None);
        }
        hasher.update(&data);
        file.write_all(&data)
            .await
            .map_err(|err| Error::internal(format!("write {}: {err}", path.display())))?;
    }
    file.sync_all()
        .await
        .map_err(|err| Error::internal(format!("write {}: {err}", path.display())))?;
    Ok(Some((hasher.finalize().into(), size)))
}

/// Probes the received file, moves it (and its thumbnail) into place and inserts the row.
#[allow(clippy::too_many_arguments)]
async fn store(
    state: &AppState,
    auth: &Auth,
    id: Id,
    filename: String,
    declared_type: String,
    part: &FsPath,
    thumb_part: &FsPath,
    sha256: [u8; 32],
    size: u64,
    measured: Measured,
) -> ApiResult<AttachmentRow> {
    let thumb = state
        .config()
        .storage
        .thumbnails
        .then(|| thumb_part.to_owned());
    let image = state.files.probe(part.to_owned(), thumb).await;
    let path = state.files.path(&sha256, id);
    let io_err = |action: &str, path: &FsPath| {
        let detail = format!("{action} {}", path.display());
        move |err: std::io::Error| Error::internal(format!("{detail}: {err}"))
    };
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(io_err("create", dir))?;
    }
    tokio::fs::rename(part, &path)
        .await
        .map_err(io_err("move upload to", &path))?;
    let has_thumb = image.as_ref().is_some_and(|i| i.has_thumb);
    if has_thumb {
        let thumb = state.files.thumb_path(&sha256, id);
        tokio::fs::rename(thumb_part, &thumb)
            .await
            .map_err(io_err("move thumbnail to", &thumb))?;
    }
    // An image's type comes from its bytes; anything else keeps the declared type but is
    // always served as a download.
    let content_type = image
        .as_ref()
        .map_or(declared_type, |i| i.content_type.to_owned());
    // Only a sound or a video has a waveform or a length.
    let media = content_type.starts_with("audio/") || content_type.starts_with("video/");
    let Measured {
        waveform,
        duration_ms,
        size: measured_size,
    } = if media { measured } else { Measured::default() };
    // A video's size comes from its sender; a picture's from its bytes.
    let video_size = measured_size.filter(|_| content_type.starts_with("video/"));
    let row = AttachmentRow {
        id,
        uploader_id: auth.user_id,
        message_id: None,
        filename,
        content_type,
        size,
        width: image.as_ref().map(|i| i.width).or(video_size.map(|s| s.0)),
        height: image.as_ref().map(|i| i.height).or(video_size.map(|s| s.1)),
        has_thumb,
        sha256,
        created_at: now_ms(),
        waveform,
        duration_ms,
    };
    db::attachments::insert(&state.db.write, &row).await?;
    Ok(row)
}

/// What an uploader measured of a sound or video.
#[derive(Debug, Default, PartialEq, Eq)]
struct Measured {
    waveform: Option<Vec<u8>>,
    duration_ms: Option<u64>,
    /// A video's picture size (`X-Width`, `X-Height`), so clients draw its box the right shape
    /// before it loads.
    size: Option<(u32, u32)>,
}

/// The largest side a measured video may claim.
const MAX_MEASURED_SIDE: u32 = 16_384;

/// Reads `X-Waveform` and `X-Duration-Ms`; either may be missing.
fn measured(headers: &HeaderMap) -> ApiResult<Measured> {
    let text = |name: &str| headers.get(name).map(|v| v.to_str().unwrap_or("?").trim());
    let waveform = text("x-waveform")
        .map(|hex| {
            let bytes = (hex.len() % 2 == 0)
                .then(|| {
                    (0..hex.len())
                        .step_by(2)
                        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
                        .collect::<Option<Vec<u8>>>()
                })
                .flatten()
                .filter(|b| !b.is_empty() && b.len() <= Attachment::WAVEFORM_MAX);
            bytes.ok_or_else(|| {
                validate::field_error(
                    "X-Waveform",
                    format!("must be 1 to {} bytes in hex", Attachment::WAVEFORM_MAX),
                )
            })
        })
        .transpose()?;
    let duration_ms = text("x-duration-ms")
        .map(|ms| {
            ms.parse::<u64>()
                .ok()
                .filter(|ms| *ms <= Attachment::DURATION_MAX_MS)
                .ok_or_else(|| validate::field_error("X-Duration-Ms", "must be milliseconds"))
        })
        .transpose()?;
    let side = |name: &'static str| {
        text(name)
            .map(|v| {
                v.parse::<u32>()
                    .ok()
                    .filter(|v| (1..=MAX_MEASURED_SIDE).contains(v))
                    .ok_or_else(|| {
                        validate::field_error(name, format!("must be 1 to {MAX_MEASURED_SIDE}"))
                    })
            })
            .transpose()
    };
    let size = match (side("X-Width")?, side("X-Height")?) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    };
    Ok(Measured {
        waveform,
        duration_ms,
        size,
    })
}

/// Deletes a temporary file if it exists, without blocking the runtime.
async fn remove(path: &FsPath) {
    let _ = tokio::fs::remove_file(path).await;
}

/// The file. Images are shown inline, everything else is forced to download.
pub async fn download(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path((id, name)): Path<(Id, String)>,
    request: Request,
) -> ApiResult<Response> {
    let row = readable(&state, id, auth.user_id).await?;
    // A message with a server's own emoji says only its ID.
    if row.filename != name && state.cache().emoji(id).is_none() {
        return Err(Error::not_found("attachment"));
    }
    let path = state.files.path(&row.sha256, row.id);
    let disposition = if row.is_image() {
        "inline"
    } else {
        "attachment"
    };
    serve(
        path,
        request,
        &row.content_type,
        &content_disposition(disposition, &row.filename),
    )
    .await
}

/// The WebP thumbnail of an image (≤ 400×400).
pub async fn thumb(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(id): Path<Id>,
    request: Request,
) -> ApiResult<Response> {
    let row = readable(&state, id, auth.user_id).await?;
    if !row.has_thumb {
        return Err(Error::not_found("thumbnail"));
    }
    let path = state.files.thumb_path(&row.sha256, row.id);
    let stem = row
        .filename
        .rsplit_once('.')
        .map_or(&*row.filename, |(s, _)| s);
    let disposition = content_disposition("inline", &format!("{stem}.thumb.webp"));
    serve(path, request, "image/webp", &disposition).await
}

/// The upload if `user_id` may read it (`NOT_FOUND` otherwise): attached → `VIEW_CHANNEL` in the
/// message's channel; an avatar or icon → any user; otherwise only the uploader.
/// The largest poster a video's uploader may send.
const MAX_POSTER_BYTES: usize = 512 * 1024;

/// `PUT /attachments/{id}/thumb`: a video's uploader sends a still of it (a poster), shown
/// before the video is loaded. It is decoded and written again as the usual thumbnail, so only
/// a real picture is kept.
pub async fn set_poster(
    State(state): State<Arc<AppState>>,
    auth: Auth,
    Path(id): Path<Id>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    state.throttle(auth.user_id, crate::ratelimit::Action::Upload)?;
    if body.len() > MAX_POSTER_BYTES {
        return Err(Error::new(
            ErrorCode::PayloadTooLarge,
            format!("A poster may be at most {} KB", MAX_POSTER_BYTES / 1024),
        ));
    }
    let row = db::attachments::get(&state.db.read, id)
        .await?
        .ok_or_else(|| Error::not_found("attachment"))?;
    if row.uploader_id != auth.user_id {
        return Err(Error::forbidden("Only the uploader can set its poster"));
    }
    if !row.content_type.starts_with("video/") {
        return Err(Error::bad_request("Only a video has a poster"));
    }
    let (part, thumb_part) = (
        state.files.tmp_path(id, ".poster"),
        state.files.tmp_path(id, ".poster.webp"),
    );
    if let Some(dir) = part.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| Error::internal(format!("create {}: {e}", dir.display())))?;
    }
    tokio::fs::write(&part, &body)
        .await
        .map_err(|e| Error::internal(format!("write {}: {e}", part.display())))?;
    let image = state
        .files
        .probe(part.clone(), Some(thumb_part.clone()))
        .await;
    remove(&part).await;
    if !image.is_some_and(|i| i.has_thumb) {
        remove(&thumb_part).await;
        return Err(Error::bad_request("The poster is not a picture"));
    }
    let thumb = state.files.thumb_path(&row.sha256, id);
    tokio::fs::rename(&thumb_part, &thumb)
        .await
        .map_err(|e| Error::internal(format!("move poster to {}: {e}", thumb.display())))?;
    db::attachments::set_has_thumb(&state.db.write, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn readable(state: &AppState, id: Id, user_id: Id) -> ApiResult<AttachmentRow> {
    let not_found = || Error::not_found("attachment");
    let row = db::attachments::get(&state.db.read, id)
        .await?
        .ok_or_else(not_found)?;
    let allowed = match row.message_id {
        Some(message_id) => {
            match db::attachments::message_channel(&state.db.read, message_id).await? {
                // `perms::channel` requires VIEW_CHANNEL. Without READ_HISTORY, only what was
                // posted since joining: that is what arrives live.
                Some(channel_id) => {
                    let cache = state.cache();
                    perms::channel(&cache, channel_id, user_id).is_ok_and(|access| {
                        access.perms.contains(Permissions::READ_HISTORY)
                            || access.channel.space_id.is_some_and(|space| {
                                cache.member(space, user_id).is_some_and(|member| {
                                    message_id.timestamp_ms() as i64 >= member.joined_at
                                })
                            })
                    })
                }
                None => false,
            }
        }
        None => {
            row.uploader_id == user_id
                || db::attachments::is_avatar_or_icon(&state.db.read, id).await?
        }
    };
    if allowed { Ok(row) } else { Err(not_found()) }
}

/// Streams `path` (with range and conditional request support) with the safety headers.
async fn serve(
    path: PathBuf,
    request: Request,
    content_type: &str,
    disposition: &str,
) -> ApiResult<Response> {
    let response = match ServeFile::new(&path).oneshot(request).await {
        Ok(response) => response.map(Body::new),
        Err(never) => match never {},
    };
    let status = response.status();
    if status == StatusCode::NOT_FOUND {
        return Err(Error::internal(format!(
            "attachment file {} is missing",
            path.display()
        )));
    }
    let mut response = response.into_response();
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    if status.is_success() {
        let content_type = HeaderValue::from_str(content_type)
            .unwrap_or(HeaderValue::from_static(DEFAULT_CONTENT_TYPE));
        headers.insert(CONTENT_TYPE, content_type);
        if let Ok(value) = HeaderValue::from_str(disposition) {
            headers.insert(CONTENT_DISPOSITION, value);
        }
    }
    Ok(response)
}

/// `X-Filename` → the stored filename: percent-decoded UTF-8, without any directory part,
/// trimmed, no control characters or text direction overrides, at most 255 bytes.
fn filename(raw: &str) -> Result<String, String> {
    let decoded = percent_decode(raw).ok_or("must be URL-encoded UTF-8")?;
    let name = decoded
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    if name.is_empty() || name == "." || name == ".." {
        return Err("must be a file name".into());
    }
    validate::name_characters(name)?;
    if name.len() > MAX_FILENAME_BYTES {
        return Err(format!("must be at most {MAX_FILENAME_BYTES} bytes"));
    }
    Ok(name.to_owned())
}

/// Decodes `%XX` escapes; `None` for broken escapes or invalid UTF-8.
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = raw.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The declared `Content-Type` without parameters, lowercased; `application/octet-stream` if it
/// is not a plausible `type/subtype`.
fn content_type(raw: &str) -> String {
    let essence = raw.split(';').next().unwrap_or_default().trim();
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    match essence.split_once('/') {
        Some((kind, sub)) if token(kind) && token(sub) && essence.len() <= MAX_CONTENT_TYPE_LEN => {
            essence.to_ascii_lowercase()
        }
        _ => DEFAULT_CONTENT_TYPE.to_owned(),
    }
}

/// `inline` or `attachment` with an ASCII fallback name and the exact UTF-8 name (RFC 6266).
fn content_disposition(kind: &str, filename: &str) -> String {
    let ascii: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for b in filename.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames_are_decoded_and_cleaned() {
        assert_eq!(filename("cat%20pic.png").unwrap(), "cat pic.png");
        assert_eq!(filename("%E7%8C%AB.txt").unwrap(), "猫.txt");
        assert_eq!(filename("..%2F..%2Fetc%2Fpasswd").unwrap(), "passwd");
        assert_eq!(filename("C:%5Cdir%5Ca.txt").unwrap(), "a.txt");
        assert_eq!(filename("  a.txt ").unwrap(), "a.txt");
        assert!(filename("").is_err());
        assert!(filename("..").is_err());
        assert!(filename("dir%2F").is_err());
        assert!(filename("a%0Ab").is_err());
        // U+202E RIGHT-TO-LEFT OVERRIDE would make "invoice\u{202E}fdp.exe" read as a PDF.
        assert!(filename("invoice%E2%80%AEfdp.exe").is_err());
        // Emoji with zero-width joiners are fine.
        assert!(filename("%F0%9F%91%A9%E2%80%8D%F0%9F%92%BB.png").is_ok());
        assert!(filename("%ZZ").is_err());
        assert!(filename("%FF").is_err());
        assert!(filename(&"a".repeat(256)).is_err());
        assert!(filename(&"a".repeat(255)).is_ok());
    }

    #[test]
    fn content_types_are_normalized() {
        assert_eq!(content_type("Text/Plain; charset=utf-8"), "text/plain");
        assert_eq!(content_type("application/pdf"), "application/pdf");
        assert_eq!(content_type("nonsense"), DEFAULT_CONTENT_TYPE);
        assert_eq!(content_type("a/b c"), DEFAULT_CONTENT_TYPE);
        assert_eq!(content_type("/x"), DEFAULT_CONTENT_TYPE);
    }

    #[test]
    fn disposition_has_ascii_fallback_and_utf8_name() {
        assert_eq!(
            content_disposition("attachment", "my \"file\".txt"),
            "attachment; filename=\"my _file_.txt\"; filename*=UTF-8''my%20%22file%22.txt"
        );
        assert_eq!(
            content_disposition("inline", "猫.png"),
            "inline; filename=\"_.png\"; filename*=UTF-8''%E7%8C%AB.png"
        );
    }
}
