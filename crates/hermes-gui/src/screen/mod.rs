//! Screen sharing in the voice room (docs/DECISIONS.md 2026-11-02): capturing and encoding my
//! screen, and decoding the shares I watch, each on its own thread so the window never waits
//! for them. `hermes-client-core` carries the encoded frames; only people in the call get them.
//!
//! gpui's Windows renderer has no video surface, so a decoded picture becomes a BGRA image on the
//! decoder's thread (scaled down when the tile is small), and the shell frees the image it
//! replaces. See docs/DECISIONS.md for the numbers.

pub mod camera;
pub mod capture;
pub mod codec;
#[cfg_attr(not(windows), allow(dead_code))]
mod cursor;
#[cfg(windows)]
mod cursor_gpu;
#[cfg(windows)]
mod dxgi;
#[cfg(windows)]
mod gpu_average;
#[cfg(windows)]
mod gpu_convert;
#[cfg(windows)]
mod gpu_shrink;
#[cfg(all(test, windows))]
mod gpu_tests;
#[cfg(windows)]
mod mf_decode;
#[cfg(windows)]
mod mf_encode;
pub mod popout;
mod scale;
pub mod sound;
#[cfg(windows)]
mod wgc;
#[cfg(target_os = "linux")]
mod x11;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::{AppContext as _, Context, RenderImage, Window};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::voice::{MAX_CAMERA_DIMENSION, VideoCodec, VideoLayer, VideoSource};
use hermes_client_core::voice::RemoteFrame;
use hermes_client_core::{Core, InstanceId};
use image::Frame;

use crate::shell::Shell;

/// Frames waiting for the decoder (about a quarter of a second at 60 fps); past that the frame is
/// lost, and `hermes-client-core` holds that share back until a keyframe it asks for.
const DECODE_QUEUE: usize = 16;

/// A sharer is asked for a keyframe at most this often by this window (the server limits it too,
/// but each request is a control message).
const KEYFRAME_REQUEST_GAP: std::time::Duration = std::time::Duration::from_millis(500);

/// How often the decoder's numbers are logged.
const STATS_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// A sharer's decoder (on Windows a Direct3D device and Media Foundation decoder of its own) is
/// dropped after this long without a frame: they stopped sharing, or I stopped watching. A new
/// one starts at their next keyframe. Well over the 5 s within which a sharer repeats even a still
/// screen. (Checked every [`STATS_EVERY`] as frames come in, so the last decoders stay until
/// somebody's share is watched again.)
const DECODER_IDLE: std::time::Duration = std::time::Duration::from_secs(30);
/// A share shown at most this tall (device pixels) asks for the low layer (about 720p, 30 fps),
/// which looks the same there; at least [`LARGE_SHARE_HEIGHT`] tall, for the full one.
const SMALL_SHARE_HEIGHT: u32 = 560;
const LARGE_SHARE_HEIGHT: u32 = 700;

/// The latest picture of a share I watch, ready to draw.
pub struct Share {
    pub image: Arc<RenderImage>,
}

/// How often the watched shares' numbers are taken for the stats overlay.
const LIVE_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// What the decoder did with one sharer's frames since the last log line.
#[derive(Default)]
struct DecodeStats {
    frames: u32,
    pictures: u32,
    /// Decoded, but never shown: a newer frame was already waiting, or the window was still busy
    /// with the picture before.
    unshown: u32,
    errors: u32,
    /// Time frames waited between arriving and being decoded, decoding took, and turning the
    /// picture into an image took.
    waited_us: u64,
    decode_us: u64,
    convert_us: u64,
    slowest_decode_us: u64,
}

impl DecodeStats {
    fn log(&self, user: Id, secs: f64) {
        let per = |us: u64, n: u32| us as f64 / 1000.0 / f64::from(n.max(1));
        tracing::info!(
            "screen share of {user} (decoding): {:.1} fps in, {:.1} pictures/s out, {} not shown \
             (too late), {} errors, {:.1} ms waiting, {:.1} ms to decode (slowest {:.1} ms), \
             {:.1} ms to convert",
            f64::from(self.frames) / secs,
            f64::from(self.pictures) / secs,
            self.unshown,
            self.errors,
            per(self.waited_us, self.frames),
            per(self.decode_us, self.frames),
            self.slowest_decode_us as f64 / 1000.0,
            per(self.convert_us, self.pictures),
        );
    }
}

/// A watched share's numbers over the last second, for the stats overlay.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchLive {
    pub decoder: String,
    pub size: (u32, u32),
    pub frames_per_sec: f64,
    pub shown_per_sec: f64,
    pub kbit_per_sec: f64,
    /// Delay a frame picked up on the way, over the fastest frame seen (the sharer's clock is
    /// not known here, so this is the extra on top of the best case): typical and worst.
    pub delay_ms: (u32, u32),
    pub decode_ms: f64,
    /// Decoded but never shown, because a newer one was already there.
    pub unshown: u32,
    pub errors: u32,
    /// Keyframes asked for (after a lost or broken frame).
    pub keyframe_asks: u32,
}

/// Each watched share's last second, and when it was taken.
type WatchLives = HashMap<(InstanceId, Id), (std::time::Instant, WatchLive)>;
static WATCH_LIVE: Mutex<Option<WatchLives>> = Mutex::new(None);

/// A watched share's numbers (`None` when no frame came for a few seconds).
pub fn watch_live(key: &(InstanceId, Id)) -> Option<WatchLive> {
    let live = WATCH_LIVE.lock().ok()?;
    live.as_ref()?
        .get(key)
        .filter(|(at, _)| at.elapsed() < std::time::Duration::from_secs(3))
        .map(|(_, live)| live.clone())
}

/// One watched share's second, as it fills.
#[derive(Default)]
struct LiveWindow {
    frames: u32,
    shown: u32,
    unshown: u32,
    errors: u32,
    bytes: u64,
    decode_us: u64,
    delays_ms: Vec<u32>,
    keyframe_asks: u32,
    size: (u32, u32),
    /// Arrival minus the sharer's timestamp, at its smallest so far (the best case), and the
    /// last timestamp (one going back means the share started again).
    base: Option<(i64, u32)>,
}

impl LiveWindow {
    /// Notes a frame's arrival; `epoch` is any fixed point of this clock.
    fn arrived(&mut self, epoch: std::time::Instant, frame: &RemoteFrame) {
        self.frames += 1;
        self.bytes += frame.data.len() as u64;
        let arrived = i64::try_from(frame.received.saturating_duration_since(epoch).as_millis())
            .unwrap_or(i64::MAX);
        let offset = arrived - i64::from(frame.header.timestamp);
        let base = match self.base {
            Some((base, last)) if frame.header.timestamp >= last => base.min(offset),
            _ => offset,
        };
        self.base = Some((base, frame.header.timestamp));
        self.delays_ms
            .push(u32::try_from(offset - base).unwrap_or(u32::MAX));
    }

    /// The second's numbers; the window starts over (keeping the best case).
    fn take(&mut self, secs: f64, decoder: String) -> WatchLive {
        let mut delays = std::mem::take(&mut self.delays_ms);
        delays.sort_unstable();
        let live = WatchLive {
            decoder,
            size: self.size,
            frames_per_sec: f64::from(self.frames) / secs,
            shown_per_sec: f64::from(self.shown) / secs,
            kbit_per_sec: self.bytes as f64 * 8.0 / 1000.0 / secs,
            delay_ms: (
                delays.get(delays.len() / 2).copied().unwrap_or(0),
                delays.last().copied().unwrap_or(0),
            ),
            decode_ms: self.decode_us as f64 / 1000.0 / f64::from(self.frames.max(1)),
            unshown: self.unshown,
            errors: self.errors,
            keyframe_asks: self.keyframe_asks,
        };
        *self = LiveWindow {
            base: self.base,
            size: self.size,
            ..LiveWindow::default()
        };
        live
    }
}

/// Whose picture it is, and of what.
type PictureKey = ((InstanceId, Id), VideoSource);

/// The newest decoded picture of each share, waiting for the window. The decoder overwrites a
/// picture the window has not taken yet, so a busy window gets the newest one at its own pace
/// instead of a queue of old ones (one update of the window per batch, not per picture).
#[derive(Default)]
pub struct Latest {
    pictures: Mutex<HashMap<PictureKey, Arc<RenderImage>>>,
    ready: tokio::sync::Notify,
    /// The window's side ended: the decoder stops too.
    closed: AtomicBool,
    /// The largest width and height a share shows at now, in device pixels.
    show_width: AtomicU32,
    show_height: AtomicU32,
    /// The same for cameras.
    camera_width: AtomicU32,
    camera_height: AtomicU32,
    /// Shares whose full layer could not be decoded here (no decoder for its codec): they are
    /// watched on their low layer.
    undecodable: Mutex<std::collections::HashSet<(InstanceId, Id)>>,
}

impl Latest {
    /// Puts a picture in; `false` if it replaced one the window never took.
    fn put(&self, key: PictureKey, image: Arc<RenderImage>) -> bool {
        let replaced = self
            .pictures
            .lock()
            .expect("latest pictures")
            .insert(key, image)
            .is_some();
        self.ready.notify_one();
        !replaced
    }

    fn take(&self) -> Vec<(PictureKey, Arc<RenderImage>)> {
        self.pictures
            .lock()
            .expect("latest pictures")
            .drain()
            .collect()
    }

    fn cannot_decode(&self, key: (InstanceId, Id)) {
        self.undecodable.lock().expect("undecodable").insert(key);
    }

    /// The full layer of this share could not be decoded here.
    pub fn undecodable(&self, key: &(InstanceId, Id)) -> bool {
        self.undecodable.lock().expect("undecodable").contains(key)
    }

    /// The size shares show at now, in device pixels (0 x 0 before they are drawn).
    pub fn shown_size(&self) -> (u32, u32) {
        (
            self.show_width.load(Ordering::Relaxed),
            self.show_height.load(Ordering::Relaxed),
        )
    }

    fn camera_size(&self) -> (u32, u32) {
        (
            self.camera_width.load(Ordering::Relaxed),
            self.camera_height.load(Ordering::Relaxed),
        )
    }

    /// How large cameras show, as [`Latest::set_shown_size`].
    pub fn set_camera_size(&self, width: u32, height: u32) {
        self.camera_width.store(width, Ordering::Relaxed);
        self.camera_height.store(height, Ordering::Relaxed);
    }

    /// Tells the decoder how large shares show, so it does not convert pixels nobody sees.
    pub fn set_shown_size(&self, width: u32, height: u32) {
        self.show_width.store(width, Ordering::Relaxed);
        self.show_height.store(height, Ordering::Relaxed);
    }
}

/// How much to skip when converting: the largest whole step that still gives at least the shown
/// size (1 = every pixel).
fn skip_for(picture: (u32, u32), shown: (u32, u32)) -> u32 {
    if shown.0 == 0 || shown.1 == 0 {
        return 1;
    }
    (picture.0 / shown.0).min(picture.1 / shown.1).clamp(1, 4)
}

/// One limited-range BT.601 pixel, as OpenH264 encodes, in 16.16 fixed point: `y` is already scaled
/// and `(r, g, b)` are the chroma terms, which two neighbouring pixels share.
#[inline(always)]
fn put_pixel(px: &mut [u8], y: i32, (r, g, b): (i32, i32, i32)) {
    px[0] = ((y + b) >> 16).clamp(0, 255) as u8;
    px[1] = ((y + g) >> 16).clamp(0, 255) as u8;
    px[2] = ((y + r) >> 16).clamp(0, 255) as u8;
    px[3] = 255;
}

#[inline(always)]
fn luma(y: u8) -> i32 {
    (i32::from(y) - 16).max(0) * 76309
}

#[inline(always)]
fn chroma(u: u8, v: u8) -> (i32, i32, i32) {
    chroma_terms(i32::from(u), i32::from(v))
}

#[inline(always)]
fn chroma_terms(u: i32, v: i32) -> (i32, i32, i32) {
    let (u, v) = (u - 128, v - 128);
    (104597 * v, -25675 * u - 53279 * v, 132201 * u)
}

/// A picture to BGRA. `skip` shrinks it n times, averaging each n x n block.
fn to_bgra(p: &codec::Picture, skip: u32) -> (u32, u32, Vec<u8>) {
    if skip <= 1 {
        full_size_to_bgra(p)
    } else {
        skipping_to_bgra(p, skip)
    }
}

/// Threads that convert one picture together: a 1080p picture took about 10 ms on one, most of
/// the 16.7 ms a picture has at 60 fps, so pictures that came in a burst were dropped.
fn convert_threads(rows: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    cores
        .saturating_sub(1)
        .clamp(1, 4)
        .min(rows.div_ceil(64))
        .max(1)
}

/// Fills `out` (rows of `row_bytes`) in bands on several threads: `fill(first_row, band)`.
fn in_bands(out: &mut [u8], row_bytes: usize, fill: impl Fn(usize, &mut [u8]) + Sync) {
    let rows = out.len() / row_bytes.max(1);
    let threads = convert_threads(rows);
    if threads <= 1 {
        fill(0, out);
        return;
    }
    let band_rows = rows.div_ceil(threads);
    std::thread::scope(|scope| {
        let mut bands = out.chunks_mut(band_rows * row_bytes).enumerate();
        // The calling thread does the first band itself.
        let first = bands.next();
        for (n, band) in bands {
            let fill = &fill;
            scope.spawn(move || fill(n * band_rows, band));
        }
        if let Some((_, band)) = first {
            fill(0, band);
        }
    });
}

/// Every pixel, the case that has to be fast: a window-sized share at 60 fps, converted in bands
/// on several threads.
fn full_size_to_bgra(p: &codec::Picture) -> (u32, u32, Vec<u8>) {
    let (w, h) = (p.width as usize, p.height as usize);
    // Zeroed memory comes from the system as it is first written, by the threads in parallel;
    // filling it first took longer than converting. Every byte is written below.
    let mut out = vec![0u8; w * h * 4];
    in_bands(&mut out, w * 4, |first, band| {
        full_size_rows(p, first, band)
    });
    (p.width, p.height, out)
}

/// Rows `first..` of [`full_size_to_bgra`] into `band`. Colour comes at half the size (one
/// sample per 2x2 pixels) and is blended between neighbouring samples instead of repeated over
/// each 2x2 block, which drew coloured text and edges with blocky fringes. Each sample is taken
/// as the middle of its block (what averaging senders make), so a pixel takes 3/4 of its own
/// sample and 1/4 of the next one towards it, across and down.
fn full_size_rows(p: &codec::Picture, first: usize, band: &mut [u8]) {
    let w = p.width as usize;
    let (y_plane, u_plane, v_plane) = (p.y(), p.u(), p.v());
    let cw = ((p.width / 2) as usize).max(1);
    let last_c_row = ((p.height / 2) as usize).saturating_sub(1);
    let sample = |row: usize, i: usize| -> (i32, i32) {
        if p.nv12 {
            let at = row * cw * 2 + i * 2;
            (i32::from(u_plane[at]), i32::from(u_plane[at + 1]))
        } else {
            let at = row * cw + i;
            (i32::from(u_plane[at]), i32::from(v_plane[at]))
        }
    };
    // The colour terms of this row's samples, blended down from the two nearest sample rows.
    let mut terms = vec![(0, 0, 0); cw];
    for (row, line) in band
        .chunks_exact_mut(w * 4)
        .enumerate()
        .map(|(n, line)| (first + n, line))
    {
        let y_row = &y_plane[row * w..row * w + w];
        let near = (row / 2).min(last_c_row);
        let far = if row % 2 == 0 {
            near.saturating_sub(1)
        } else {
            (near + 1).min(last_c_row)
        };
        for (i, term) in terms.iter_mut().enumerate() {
            let ((u0, v0), (u1, v1)) = (sample(near, i), sample(far, i));
            *term = chroma_terms((3 * u0 + u1 + 2) >> 2, (3 * v0 + v1 + 2) >> 2);
        }
        for (x, (px, y)) in line
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(y_row)
            .enumerate()
        {
            let i = (x / 2).min(cw - 1);
            let other = if x % 2 == 0 {
                i.saturating_sub(1)
            } else {
                (i + 1).min(cw - 1)
            };
            let (a, b) = (terms[i], terms[other]);
            let term = (
                (3 * a.0 + b.0) >> 2,
                (3 * a.1 + b.1) >> 2,
                (3 * a.2 + b.2) >> 2,
            );
            put_pixel(px, luma(*y), term);
        }
    }
}

/// Each `skip` x `skip` block of the picture as one pixel (its average), for tiles much smaller
/// than the picture: taking one pixel of each block would make thin text shimmer as it moves.
fn skipping_to_bgra(p: &codec::Picture, skip: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = (p.width as usize, p.height as usize);
    let step = skip.max(1) as usize;
    let (out_w, out_h) = (w.div_ceil(step), h.div_ceil(step));
    let mut out = vec![0u8; out_w * out_h * 4];
    in_bands(&mut out, out_w * 4, |first, band| {
        averaged_rows(p, step, out_w, first, band);
    });
    (out_w as u32, out_h as u32, out)
}

/// Output rows `first..` of [`skipping_to_bgra`] into `band`.
fn averaged_rows(p: &codec::Picture, step: usize, out_w: usize, first: usize, band: &mut [u8]) {
    let (w, h) = (p.width as usize, p.height as usize);
    let (y_plane, u_plane, v_plane) = (p.y(), p.u(), p.v());
    let (cw, ch) = ((p.width / 2) as usize, (p.height / 2) as usize);
    let average = |sum: u32, n: usize| {
        let n = n.max(1) as u32;
        ((sum + n / 2) / n) as u8
    };
    for (row, line) in band
        .chunks_exact_mut(out_w * 4)
        .enumerate()
        .map(|(n, line)| (first + n, line))
    {
        let rows = row * step..((row + 1) * step).min(h);
        let c_rows = chroma_span(&rows, ch);
        for (col, px) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let cols = col * step..((col + 1) * step).min(w);
            let c_cols = chroma_span(&cols, cw);
            let y_sum: u32 = rows
                .clone()
                .flat_map(|y| &y_plane[y * w + cols.start..y * w + cols.end])
                .map(|&v| u32::from(v))
                .sum();
            let (mut u_sum, mut v_sum) = (0u32, 0u32);
            for cy in c_rows.clone() {
                for cx in c_cols.clone() {
                    let (u, v) = if p.nv12 {
                        let at = cy * cw * 2 + cx * 2;
                        (u_plane[at], u_plane[at + 1])
                    } else {
                        let at = cy * cw + cx;
                        (u_plane[at], v_plane[at])
                    };
                    u_sum += u32::from(u);
                    v_sum += u32::from(v);
                }
            }
            let c_n = c_rows.len() * c_cols.len();
            let terms = chroma(average(u_sum, c_n), average(v_sum, c_n));
            put_pixel(px, luma(average(y_sum, rows.len() * cols.len())), terms);
        }
    }
}

/// The chroma samples (one per two pixels, `len` of them) that cover `pixels`; an odd last pixel
/// takes the last sample.
fn chroma_span(pixels: &std::ops::Range<usize>, len: usize) -> std::ops::Range<usize> {
    let last = len.saturating_sub(1);
    let start = (pixels.start / 2).min(last);
    let end = (pixels.end.saturating_sub(1) / 2).min(last) + 1;
    start..end
}

/// The size a `picture` shows at inside `shown` (fitted, keeping its shape), if that is
/// clearly smaller than the picture; `None` when it shows at its size or larger, or the shown
/// size is not known yet. Within a few percent of its size a bilinear sample is as good.
fn fitted(picture: (u32, u32), shown: (u32, u32)) -> Option<(u32, u32)> {
    if shown.0 == 0 || shown.1 == 0 || picture.0 == 0 || picture.1 == 0 {
        return None;
    }
    let fit =
        (f64::from(shown.0) / f64::from(picture.0)).min(f64::from(shown.1) / f64::from(picture.1));
    if fit >= 0.97 {
        return None;
    }
    let to = (
        ((f64::from(picture.0) * fit).round() as u32).clamp(2, picture.0) & !1,
        ((f64::from(picture.1) * fit).round() as u32).clamp(2, picture.1) & !1,
    );
    Some(to)
}

/// A picture as BGRA at the size it shows at in `shown`: shrunk by whole steps first (cheap),
/// then the rest of the way by an area average. Drawing a picture between one and two times
/// its shown size lets the GPU take one bilinear sample per screen pixel, which turns fine
/// lines (a terminal's scanlines, thin text) into wide, clear stripes; averaging every pixel
/// keeps them as faint as they are. Windows' GPU decoder does this itself (`bgra` pictures).
fn to_shown_bgra(p: codec::Picture, shown: (u32, u32)) -> (u32, u32, Vec<u8>) {
    if p.bgra {
        return (p.width, p.height, p.planes);
    }
    let skip = skip_for((p.width, p.height), shown);
    let (width, height, pixels) = to_bgra(&p, skip);
    match fitted((p.width, p.height), shown).filter(|to| to.0 < width) {
        Some(to) => (to.0, to.1, scale::down(&pixels, width, height, to.0, to.1)),
        None => (width, height, pixels),
    }
}

fn to_image(p: codec::Picture, shown: (u32, u32)) -> Option<Arc<RenderImage>> {
    let (width, height, pixels) = to_shown_bgra(p, shown);
    let buffer = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

impl Shell {
    /// Starts the decoder thread, which lives as long as the window, and takes its pictures.
    pub fn start_screen_decoder(&mut self, cx: &mut Context<Self>) {
        let (sink, frames) = tokio::sync::mpsc::channel::<RemoteFrame>(DECODE_QUEUE);
        self.core.set_screen_sink(sink);
        let latest = Arc::new(Latest::default());
        self.screen_latest = Some(latest.clone());
        let decoder_core = self.core.clone();
        let decoder_latest = latest.clone();
        let spawned = std::thread::Builder::new()
            .name("hermes-screen-decode".into())
            .spawn(move || {
                background_priority();
                decode_loop(&decoder_core, frames, &decoder_latest);
            });
        if let Err(err) = spawned {
            tracing::warn!("screen share decoder: {err}");
            return;
        }
        let handle = self.window;
        cx.spawn(async move |this, cx| {
            loop {
                latest.ready.notified().await;
                let batch = latest.take();
                if batch.is_empty() {
                    continue;
                }
                let result = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |this, cx| this.take_pictures(batch, window, cx))
                });
                if !matches!(result, Ok(Ok(()))) {
                    latest.closed.store(true, Ordering::Relaxed);
                    return;
                }
            }
        })
        .detach();
    }

    /// New pictures: draws them, and frees the images they replace from the GPU.
    fn take_pictures(
        &mut self,
        batch: Vec<(PictureKey, Arc<RenderImage>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for ((key, source), image) in batch {
            if source == VideoSource::Camera {
                let mine = self.camera.is_some() && self.my_picture_key().as_ref() == Some(&key);
                let old = match mine || self.watched_cameras.contains(&key) {
                    true => self.cameras.insert(key, Share { image }).map(|c| c.image),
                    false => Some(image),
                };
                if let Some(old) = old {
                    let _ = window.drop_image(old);
                }
                continue;
            }
            // One decoded just before I stopped watching.
            if !self.watching_shares.contains(&key) {
                let _ = window.drop_image(image);
                continue;
            }
            if let Some(old) = self.screens.insert(key, Share { image }) {
                let _ = window.drop_image(old.image);
            }
        }
        cx.notify();
    }

    /// Watches the screen shares I chose in my voice room while its page shows, and nothing
    /// otherwise; ends my capture once my share has ended.
    pub fn sync_screens(&mut self, window: &mut Window) {
        // A share that ended (or a call I left) is no longer chosen.
        let sharers = self.core.screen_sharers();
        self.watching_shares.retain(|share| sharers.contains(share));
        // A share in its own window stays watched whatever this window shows.
        if self
            .popped_out
            .as_ref()
            .is_some_and(|(key, _)| !sharers.contains(key))
        {
            self.popped_out = None;
        }
        let popped = self.popped_out.as_ref().map(|(key, _)| key.clone());
        let call = self.core.voice_channel();
        let room_shows = call.as_ref().is_some_and(|(inst, channel)| {
            self.call_in_window(&(inst.clone(), *channel))
                || (self.window_visible
                    && self.page == crate::shell::Page::Voice(inst.clone(), *channel))
        });
        self.sync_cameras(room_shows, window);
        let mut watched: Vec<Id> = match call {
            Some((inst, _)) if room_shows => sharers
                .iter()
                .filter(|share| share.0 == inst && self.watching_shares.contains(share))
                .map(|(_, user)| *user)
                .collect(),
            _ => Vec::new(),
        };
        if let (Some((inst, user)), Some((call, _))) = (&popped, self.core.voice_channel())
            && *inst == call
            && !watched.contains(user)
        {
            watched.push(*user);
        }
        // Shown small (a tile among several), a share's low layer looks the same and costs both
        // ends far less; in its own window, or large, the full one. A band between the two
        // keeps a size near the edge from switching back and forth.
        if let Some(latest) = &self.screen_latest {
            let (_, height) = latest.shown_size();
            if height > 0 && height <= SMALL_SHARE_HEIGHT {
                self.shares_small = true;
            } else if height >= LARGE_SHARE_HEIGHT {
                self.shares_small = false;
            }
        }
        let layers: Vec<(Id, VideoLayer)> = watched
            .iter()
            .map(|user| {
                let alone = popped.as_ref().is_some_and(|(_, u)| u == user);
                let undecodable = self.screen_latest.as_ref().is_some_and(|latest| {
                    self.core
                        .voice_channel()
                        .is_some_and(|(inst, _)| latest.undecodable(&(inst, *user)))
                });
                let low = undecodable || (self.shares_small && !alone);
                (
                    *user,
                    if low {
                        VideoLayer::Low
                    } else {
                        VideoLayer::High
                    },
                )
            })
            .collect();
        // Told each time: the core compares, and forgets what was watched with every connection.
        self.core.watch_screens(&layers);
        let gone: Vec<(InstanceId, Id)> = self
            .screens
            .keys()
            .filter(|(_, user)| !watched.contains(user))
            .cloned()
            .collect();
        for key in gone {
            if let Some(share) = self.screens.remove(&key) {
                let _ = window.drop_image(share.image);
            }
        }
        if self
            .enlarged_share
            .as_ref()
            .is_some_and(|key| !watched.contains(&key.1) && !self.cameras.contains_key(key))
        {
            self.enlarged_share = None;
        }
        if self.capture.is_some() && !self.core.sharing_screen() {
            self.capture = None;
            self.share_sound = None;
        }
    }

    /// Whose pictures my own camera's are: me, in the call I am in.
    pub fn my_picture_key(&self) -> Option<(InstanceId, Id)> {
        let (inst, _) = self.core.voice_channel()?;
        let me = self.core.store().instance(&inst)?.me_id()?;
        Some((inst, me))
    }

    /// Watches everybody's camera while the call shows, and nobody's otherwise; turns mine off when
    /// it is neither on for the room nor being tried out.
    fn sync_cameras(&mut self, room_shows: bool, window: &mut Window) {
        let me = self.my_picture_key();
        let trying =
            self.camera_dialog.is_some() && !crate::modal::closing(crate::camera_dialog::DIALOG);
        if me.is_none() {
            self.camera_dialog = None;
        }
        if me.is_none() || !(trying || self.core.camera_on()) {
            self.camera = None;
        }
        if let Some(camera) = &self.camera {
            camera.show_preview(trying || room_shows);
        }
        let filming = match room_shows {
            true => {
                let mut all = self.core.cameras();
                all.retain(|key| !self.hidden_cameras.contains(key));
                all
            }
            false => Vec::new(),
        };
        if let Some(latest) = &self.screen_latest {
            let (_, height) = latest.camera_size();
            if height > 0 && height <= SMALL_SHARE_HEIGHT {
                self.cameras_small = true;
            } else if height >= LARGE_SHARE_HEIGHT {
                self.cameras_small = false;
            }
        }
        let layers: Vec<(Id, VideoLayer)> = (filming.iter())
            .map(|key| {
                // Beside a share it is only a small inset.
                let inset = self.screens.contains_key(key);
                let layer = match self.cameras_small || inset {
                    true => VideoLayer::Low,
                    false => VideoLayer::High,
                };
                (key.1, layer)
            })
            .collect();
        self.core.watch_cameras(&layers);
        self.watched_cameras = filming.into_iter().collect();
        let mine = me.filter(|_| self.camera.is_some());
        let gone: Vec<(InstanceId, Id)> = (self.cameras.keys())
            .filter(|key| !self.watched_cameras.contains(key) && mine.as_ref() != Some(key))
            .cloned()
            .collect();
        for key in gone {
            if let Some(old) = self.cameras.remove(&key) {
                let _ = window.drop_image(old.image);
            }
        }
    }

    pub fn watch_share(&mut self, share: (InstanceId, Id), watch: bool) {
        if watch {
            self.watching_shares.insert(share);
        } else {
            if self.enlarged_share.as_ref() == Some(&share) {
                self.enlarged_share = None;
            }
            self.watching_shares.remove(&share);
        }
    }

    /// Starts sharing with the chosen settings (`Err`: why not).
    pub fn start_share(&mut self, cx: &mut Context<Self>) {
        if self.capture.is_some() {
            return;
        }
        #[cfg(target_os = "linux")]
        if crate::desktop::wayland() {
            self.start_portal_share(cx);
            return;
        }
        if let Err(err) = self.core.start_screen_share(share_caps()) {
            self.error(err.to_string(), cx);
            return;
        }
        let v = &self.config.voice;
        let screen = v.share_screen.clone();
        let quality =
            capture::Quality::from_config(v.share_resolution, v.share_fps, v.share_max_mbps);
        let preference = capture::Preference::from_config(v.share_preference);
        match capture::Capture::start(self.core.clone(), &screen, quality, preference) {
            Ok(capture) => {
                self.capture = Some(capture);
                self.start_share_sound(cx);
            }
            Err(err) => {
                self.core.stop_screen_share();
                self.error(format!("Could not share the screen: {err}"), cx);
            }
        }
        cx.notify();
    }

    /// Wayland: the desktop's dialog picks what to share (or shares the last choice again,
    /// with its token), then the share starts as elsewhere.
    #[cfg(target_os = "linux")]
    fn start_portal_share(&mut self, cx: &mut Context<Self>) {
        if self.picking_share {
            return;
        }
        self.picking_share = true;
        let token = Some(self.config.voice.share_restore_token.clone()).filter(|t| !t.is_empty());
        self.run(cx, capture::portal::pick(token), |this, picked, _, cx| {
            this.picking_share = false;
            let picked = match picked {
                Ok(picked) => picked,
                Err(capture::portal::PickError::Cancelled) => return,
                Err(capture::portal::PickError::Failed(err)) => {
                    // A token the desktop no longer knows asks again next time.
                    this.set_config(|c| c.voice.share_restore_token.clear(), cx);
                    this.error(format!("Could not share the screen: {err}"), cx);
                    return;
                }
            };
            let token = picked.token.clone().unwrap_or_default();
            if token != this.config.voice.share_restore_token {
                this.set_config(|c| c.voice.share_restore_token = token, cx);
            }
            // Started another way while the dialog was open, or left the call.
            if this.capture.is_some() || this.core.voice_channel().is_none() {
                return;
            }
            if let Err(err) = this
                .core
                .start_screen_share(hermes_client_core::voice::ShareCaps::default())
            {
                this.error(err.to_string(), cx);
                return;
            }
            let v = &this.config.voice;
            let quality =
                capture::Quality::from_config(v.share_resolution, v.share_fps, v.share_max_mbps);
            let preference = capture::Preference::from_config(v.share_preference);
            match capture::Capture::start_portal(this.core.clone(), picked, quality, preference) {
                Ok(capture) => {
                    this.capture = Some(capture);
                    this.start_share_sound(cx);
                }
                Err(err) => {
                    this.core.stop_screen_share();
                    this.error(format!("Could not share the screen: {err}"), cx);
                }
            }
            cx.notify();
        });
    }

    /// Sends what the computer plays along with the share, when that is wanted and the voice
    /// server forwards it. Without it the share goes on silently.
    fn start_share_sound(&mut self, cx: &mut Context<Self>) {
        if !self.config.voice.share_sound || !self.core.share_audio_supported() {
            return;
        }
        let core = self.core.clone();
        let send: sound::Send = Box::new(move |opus, level| core.send_share_sound(opus, level));
        let v = &self.config.voice;
        // On Wayland nobody says what was picked: `share_screen` is from another session then.
        let source = match sound::knows_programs() {
            true => v.share_screen.as_str(),
            false => "",
        };
        let started = sound::of(source, v.share_only_window_sound)
            .and_then(|of| sound::ShareSound::start(of, send));
        match started {
            Ok(sound) => self.share_sound = Some(sound),
            Err(err) => self.info(format!("Sharing without sound: {err}"), cx),
        }
    }

    pub fn stop_share(&mut self, cx: &mut Context<Self>) {
        self.share_sound = None;
        if self.capture.take().is_some() {
            self.core.stop_screen_share();
        }
        cx.notify();
    }
}

/// Decodes cameras: on the CPU, as they are small and there can be many of them.
#[derive(Default)]
struct CameraDecoders {
    decoders: HashMap<(InstanceId, Id), (codec::Decoder, std::time::Instant, ())>,
    asked: HashMap<Id, std::time::Instant>,
    /// Whose pictures turned out larger than cameras may be: not decoded again.
    refused: std::collections::HashSet<Id>,
}

impl CameraDecoders {
    /// `busy`: more frames wait, so this one is only decoded, not shown.
    fn frame(&mut self, core: &Core, frame: RemoteFrame, latest: &Latest, busy: bool) {
        let key = (frame.inst, frame.user);
        // The server checks this too. What a frame says of its size can be a lie, so the picture is
        // looked at as well.
        let len = frame.data.len() + hermes_client_core::proto::voice::VIDEO_HEADER_LEN;
        if !frame.header.fits(len) || self.refused.contains(&frame.user) {
            return;
        }
        let now = std::time::Instant::now();
        if frame.header.keyframe && !self.decoders.contains_key(&key) {
            match codec::Decoder::software() {
                Ok(decoder) => {
                    self.decoders.insert(key.clone(), (decoder, now, ()));
                }
                Err(err) => tracing::warn!("camera decoder: {err}"),
            }
        }
        let decoded = match self.decoders.get_mut(&key) {
            Some((decoder, last, ())) => {
                *last = now;
                decoder.decode(&frame.data)
            }
            None => Err("no whole picture yet".into()),
        };
        match decoded {
            Ok(Some(p)) if p.width.max(p.height) > u32::from(MAX_CAMERA_DIMENSION) => {
                tracing::warn!(
                    "camera of {}: {}x{} is too large",
                    frame.user,
                    p.width,
                    p.height
                );
                self.decoders.remove(&key);
                self.refused.insert(frame.user);
            }
            Ok(Some(picture)) if !busy => {
                if let Some(image) = to_image(picture, latest.camera_size()) {
                    latest.put((key, VideoSource::Camera), image);
                }
            }
            Ok(_) => {}
            Err(err) => {
                tracing::debug!("camera of {}: {err}", frame.user);
                self.decoders.remove(&key);
                let asked = self.asked.get(&frame.user);
                if asked.is_none_or(|t| t.elapsed() >= KEYFRAME_REQUEST_GAP) {
                    self.asked.insert(frame.user, now);
                    core.request_keyframe(frame.user, VideoSource::Camera);
                }
            }
        }
    }
}

/// Decodes frames per sharer until the sink closes. A broken picture resets that sharer's
/// decoder and asks them for a keyframe; pictures the window has no time for are dropped.
fn decode_loop(core: &Core, mut frames: tokio::sync::mpsc::Receiver<RemoteFrame>, latest: &Latest) {
    let mut decoders: HashMap<(InstanceId, Id), (codec::Decoder, std::time::Instant, VideoCodec)> =
        HashMap::new();
    let mut cameras = CameraDecoders::default();
    let mut stats: HashMap<Id, DecodeStats> = HashMap::new();
    let mut requested: HashMap<Id, std::time::Instant> = HashMap::new();
    let mut want_keyframe = |user: Id| {
        let due = requested
            .get(&user)
            .is_none_or(|t| t.elapsed() >= KEYFRAME_REQUEST_GAP);
        if due {
            requested.insert(user, std::time::Instant::now());
            core.request_keyframe(user, VideoSource::Screen);
        }
    };
    let mut stats_since = std::time::Instant::now();
    let epoch = std::time::Instant::now();
    let mut live: HashMap<(InstanceId, Id), LiveWindow> = HashMap::new();
    let mut live_since = std::time::Instant::now();
    while let Some(frame) = frames.blocking_recv() {
        if latest.closed.load(Ordering::Relaxed) {
            return;
        }
        if live_since.elapsed() >= LIVE_EVERY {
            let secs = live_since.elapsed().as_secs_f64();
            let now = std::time::Instant::now();
            let taken: HashMap<_, _> = live
                .iter_mut()
                .map(|(key, w)| {
                    let decoder = decoders
                        .get(key)
                        .map(|(d, _, c)| format!("{}, {}", c.label(), d.kind()))
                        .unwrap_or_default();
                    (key.clone(), (now, w.take(secs, decoder)))
                })
                .collect();
            if let Ok(mut slot) = WATCH_LIVE.lock() {
                *slot = Some(taken);
            }
            live.retain(|key, _| decoders.contains_key(key));
            live_since = now;
        }
        if stats_since.elapsed() >= STATS_EVERY {
            let secs = stats_since.elapsed().as_secs_f64();
            for (user, s) in stats.drain() {
                s.log(user, secs);
            }
            stats_since = std::time::Instant::now();
            drop_idle(&mut decoders, stats_since);
            drop_idle(&mut cameras.decoders, stats_since);
        }
        if frame.header.source == VideoSource::Camera {
            cameras.frame(core, frame, latest, frames.len() >= 2);
            continue;
        }
        let begin = std::time::Instant::now();
        let s = stats.entry(frame.user).or_default();
        s.frames += 1;
        s.waited_us += micros(begin.duration_since(frame.received));
        let key = (frame.inst.clone(), frame.user);
        let window = live.entry(key.clone()).or_default();
        window.arrived(epoch, &frame);
        // Another codec (the sharer switched, or the layer changed): a decoder for it, from
        // its first keyframe.
        let codec = frame.header.codec;
        if decoders.get(&key).is_some_and(|(_, _, c)| *c != codec) {
            decoders.remove(&key);
        }
        if !decoders.contains_key(&key) {
            // A fresh decoder can only start at a keyframe.
            if !frame.header.keyframe {
                window.keyframe_asks += 1;
                want_keyframe(frame.user);
                continue;
            }
            match codec::Decoder::new(codec) {
                Ok(decoder) => {
                    tracing::info!(
                        "screen share of {}: decoding {} with {}",
                        frame.user,
                        codec.label(),
                        decoder.kind()
                    );
                    decoders.insert(key.clone(), (decoder, begin, codec));
                }
                Err(err) => {
                    // This share's full layer can then only be watched from its low one.
                    tracing::warn!("screen share decoder: {err}");
                    latest.cannot_decode(key);
                    continue;
                }
            }
        }
        let Some((decoder, last_frame, _)) = decoders.get_mut(&key) else {
            continue;
        };
        *last_frame = begin;
        let shown = (
            latest.show_width.load(Ordering::Relaxed),
            latest.show_height.load(Ordering::Relaxed),
        );
        // Only a picture that will show is scaled and coloured (on the GPU where it can be).
        decoder.set_shown(if frames.len() >= 2 { (0, 0) } else { shown });
        let decoded = decoder.decode(&frame.data);
        let sent_size = (
            u32::from(frame.header.width),
            u32::from(frame.header.height),
        );
        let took = micros(begin.elapsed());
        let s = stats.entry(frame.user).or_default();
        s.decode_us += took;
        s.slowest_decode_us = s.slowest_decode_us.max(took);
        let window = live.entry(key.clone()).or_default();
        window.decode_us += took;
        match decoded {
            // Every frame is decoded, for the frames after it, but colours are worked out only
            // for the newest: falling behind then costs pictures, never frames. One frame
            // waiting is normal (frames arrive in bursts) and is not falling behind.
            Ok(Some(picture)) if frames.len() >= 2 => {
                s.pictures += 1;
                s.unshown += 1;
                window.unshown += 1;
                window.size = (picture.width, picture.height);
            }
            Ok(Some(picture)) => {
                s.pictures += 1;
                window.size = if picture.bgra {
                    sent_size
                } else {
                    (picture.width, picture.height)
                };
                let convert = std::time::Instant::now();
                if let Some(image) = to_image(picture, shown) {
                    s.convert_us += micros(convert.elapsed());
                    if latest.put((key, VideoSource::Screen), image) {
                        window.shown += 1;
                    } else {
                        s.unshown += 1;
                        window.unshown += 1;
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                s.errors += 1;
                window.errors += 1;
                window.keyframe_asks += 1;
                tracing::debug!("screen share of {}: {err}", frame.user);
                decoders.remove(&key);
                want_keyframe(frame.user);
            }
        }
    }
}

/// Runs the calling thread below normal priority: a share's capture, encoding and decoding
/// give way to a game on the same computer when the processor is busy (#104). Windows only;
/// elsewhere the thread keeps its priority.
pub fn background_priority() {
    #[cfg(windows)]
    #[allow(unsafe_code)]
    // SAFETY: `GetCurrentThread` is the pseudo handle of this very thread, valid while it runs;
    // nothing else is passed.
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        if let Err(err) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) {
            tracing::debug!("could not lower the thread's priority: {err}");
        }
    }
}

/// Drops the decoders that got no frame for [`DECODER_IDLE`].
fn drop_idle<K, D, C>(
    decoders: &mut HashMap<K, (D, std::time::Instant, C)>,
    now: std::time::Instant,
) {
    decoders.retain(|_, (_, last_frame, _)| now.duration_since(*last_frame) < DECODER_IDLE);
}

fn micros(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

/// The hardware H.264 encoders screen sharing can use; empty means it encodes in software.
pub fn hardware_encoders() -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        mf_encode::hardware_encoder_names(VideoCodec::H264)
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

/// What a share from this computer can send: a low layer and HEVC need a hardware encoder
/// (the software one has no time for a second stream). Looked up once.
pub fn share_caps() -> hermes_client_core::voice::ShareCaps {
    static CAPS: std::sync::OnceLock<hermes_client_core::voice::ShareCaps> =
        std::sync::OnceLock::new();
    CAPS.get_or_init(|| {
        #[cfg(windows)]
        {
            let has = |codec| {
                mf_encode::hardware_encoder_names(codec).is_ok_and(|names| !names.is_empty())
            };
            hermes_client_core::voice::ShareCaps {
                low_layer: has(VideoCodec::H264),
                encodes: [VideoCodec::Hevc].into_iter().filter(|c| has(*c)).collect(),
            }
        }
        #[cfg(not(windows))]
        {
            hermes_client_core::voice::ShareCaps::default()
        }
    })
    .clone()
}

/// The share codecs besides H.264 this computer decodes on its GPU. Looked up once.
pub fn video_decoders() -> Vec<VideoCodec> {
    static CODECS: std::sync::OnceLock<Vec<VideoCodec>> = std::sync::OnceLock::new();
    CODECS
        .get_or_init(|| {
            #[cfg(windows)]
            {
                mf_decode::hardware_decoders()
            }
            #[cfg(not(windows))]
            {
                Vec::new()
            }
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lists this machine's hardware H.264 encoders, as Diagnostics does.
    #[test]
    #[ignore = "needs a GPU with an H.264 encoder"]
    fn hardware_encoders_are_listed() {
        let names = hardware_encoders().expect("the search runs");
        eprintln!("hardware encoders: {names:?}");
        assert!(!names.is_empty());
    }

    fn picture(y: u8, u: u8, v: u8, nv12: bool) -> codec::Picture {
        let (w, h) = (4u32, 4u32);
        let mut planes = vec![y; (w * h) as usize];
        if nv12 {
            for _ in 0..(w / 2 * h / 2) {
                planes.push(u);
                planes.push(v);
            }
        } else {
            planes.extend(std::iter::repeat_n(u, (w / 2 * h / 2) as usize));
            planes.extend(std::iter::repeat_n(v, (w / 2 * h / 2) as usize));
        }
        codec::Picture {
            width: w,
            height: h,
            nv12,
            bgra: false,
            planes,
        }
    }

    #[test]
    fn colors_convert_the_same_from_both_layouts() {
        // Limited-range white, black and a red.
        for (y, u, v, bgr) in [
            (235, 128, 128, [255, 255, 255]),
            (16, 128, 128, [0, 0, 0]),
            (81, 90, 240, [0, 0, 255]),
        ] {
            for nv12 in [false, true] {
                let (w, h, out) = to_bgra(&picture(y, u, v, nv12), 1);
                assert_eq!((w, h), (4, 4));
                for (got, want) in out[..3].iter().zip(bgr) {
                    assert!(
                        (i32::from(*got) - want).abs() <= 2,
                        "{y} {u} {v}: {:?} is not {bgr:?}",
                        &out[..3]
                    );
                }
                assert_eq!(out[3], 255, "opaque");
            }
        }
    }

    /// A picture with every sample different, in either layout.
    fn gradient(w: u32, h: u32, nv12: bool) -> codec::Picture {
        let mut planes: Vec<u8> = (0..w * h).map(|i| (i % 251) as u8).collect();
        let chroma = (w / 2 * h / 2) as usize;
        planes.extend((0..chroma * 2).map(|i| (i * 7 % 253) as u8));
        codec::Picture {
            width: w,
            height: h,
            nv12,
            bgra: false,
            planes,
        }
    }

    #[test]
    fn the_fast_path_draws_what_the_plain_one_does() {
        // With even colour the blending changes nothing: the same pixels as the plain path,
        // for sizes that fit a sample per two pixels exactly and an odd one that does not.
        for (w, h) in [(8, 6), (16, 2), (7, 5)] {
            for nv12 in [false, true] {
                let mut picture = gradient(w, h, nv12);
                let luma = (w * h) as usize;
                let (cw, ch) = picture.chroma_size();
                let samples = (cw * ch) as usize;
                for (n, c) in picture.planes[luma..].iter_mut().enumerate() {
                    let is_v = if nv12 { n % 2 == 1 } else { n >= samples };
                    *c = if is_v { 90 } else { 170 };
                }
                // The skipping path visits every pixel with a step of one.
                let plain = skipping_to_bgra(&picture, 1);
                assert_eq!(full_size_to_bgra(&picture), plain, "{w}x{h} nv12={nv12}");
            }
        }
    }

    #[test]
    fn colour_is_blended_between_samples() {
        // Grey luma; colour samples alternate red-ish and blue-ish across.
        let (w, h) = (8u32, 4u32);
        let mut planes = vec![128u8; (w * h) as usize];
        for _ in 0..h / 2 {
            for i in 0..w / 2 {
                let (u, v) = if i % 2 == 0 { (100, 200) } else { (200, 100) };
                planes.extend([u, v]);
            }
        }
        let picture = codec::Picture {
            width: w,
            height: h,
            nv12: true,
            bgra: false,
            planes,
        };
        let (_, _, out) = full_size_to_bgra(&picture);
        let red = |x: usize| i32::from(out[x * 4 + 2]);
        // Pixel 0 has no sample to its left: its own. Pixels 1 and 2 lie between the first two
        // samples, each a quarter of the way towards the other.
        let (r0, r1, r2) = (red(0), red(1), red(2));
        assert!(r0 > r1 && r1 > r2, "{r0} {r1} {r2}");
        assert!(((r0 - r1) * 2 - (r1 - r2)).abs() <= 2, "{r0} {r1} {r2}");
    }

    #[test]
    fn pictures_converted_in_bands_match_one_pass() {
        // Tall enough for several bands (where the machine has the cores), with an odd height.
        for nv12 in [false, true] {
            let picture = gradient(64, 302, nv12);
            let mut whole = vec![255u8; 64 * 302 * 4];
            full_size_rows(&picture, 0, &mut whole);
            assert_eq!(full_size_to_bgra(&picture).2, whole, "nv12={nv12}");

            let (out_w, out_h) = (32usize, 151usize);
            let mut averaged = vec![255u8; out_w * out_h * 4];
            averaged_rows(&picture, 2, out_w, 0, &mut averaged);
            assert_eq!(skipping_to_bgra(&picture, 2).2, averaged, "nv12={nv12}");
        }
    }

    /// How long a 1080p picture takes in one pass and in bands (run with `--release`).
    #[test]
    #[ignore = "a timing, not a check"]
    fn conversion_timing() {
        let picture = gradient(1920, 1080, true);
        let time = |f: &dyn Fn()| {
            let start = std::time::Instant::now();
            for _ in 0..50 {
                f();
            }
            start.elapsed().as_secs_f64() * 1000.0 / 50.0
        };
        let one = time(&|| {
            let mut out = vec![255u8; 1920 * 1080 * 4];
            full_size_rows(&picture, 0, &mut out);
            std::hint::black_box(out);
        });
        let banded = time(&|| {
            std::hint::black_box(full_size_to_bgra(&picture));
        });
        let alloc = time(&|| {
            std::hint::black_box(vec![0u8; 1920 * 1080 * 4]);
        });
        let mut reused = vec![255u8; 1920 * 1080 * 4];
        let start = std::time::Instant::now();
        for _ in 0..50 {
            in_bands(&mut reused, 1920 * 4, |first, band| {
                full_size_rows(&picture, first, band);
            });
        }
        let warm = start.elapsed().as_secs_f64() * 1000.0 / 50.0;
        eprintln!("1080p: {one:.2} ms in one pass, {banded:.2} ms in bands");
        eprintln!("allocating {alloc:.2} ms, bands into a reused buffer {warm:.2} ms");
    }

    #[test]
    fn small_tiles_average_each_block() {
        // One-pixel stripes of black and white, like thin text, at any skip become an even grey
        // instead of whichever stripe the skip lands on.
        for nv12 in [false, true] {
            let (w, h) = (8u32, 4u32);
            let mut planes: Vec<u8> = (0..w * h)
                .map(|i| if i % 2 == 0 { 16 } else { 235 })
                .collect();
            planes.extend(std::iter::repeat_n(128, (w / 2 * h / 2 * 2) as usize));
            let picture = codec::Picture {
                width: w,
                height: h,
                nv12,
                bgra: false,
                planes,
            };
            let (out_w, out_h, out) = skipping_to_bgra(&picture, 2);
            assert_eq!((out_w, out_h), (4, 2));
            for px in out.as_chunks::<4>().0 {
                assert!(px[..3].iter().all(|c| (120..=136).contains(c)), "{px:?}");
            }
        }
        // Sizes that do not divide by the skip keep their partial last blocks.
        for (w, h, skip) in [(7, 5, 3), (8, 6, 4), (16, 2, 5)] {
            let (out_w, out_h, out) = skipping_to_bgra(&gradient(w, h, true), skip);
            assert_eq!((out_w, out_h), (w.div_ceil(skip), h.div_ceil(skip)));
            assert_eq!(out.len(), (out_w * out_h * 4) as usize);
        }
    }

    #[test]
    fn idle_decoders_are_dropped() {
        let start = std::time::Instant::now();
        let mut decoders = HashMap::from([("gone", ((), start, ())), ("live", ((), start, ()))]);
        drop_idle(&mut decoders, start + DECODER_IDLE / 2);
        assert_eq!(decoders.len(), 2, "nothing is idle yet");
        decoders.get_mut("live").unwrap().1 = start + DECODER_IDLE / 2;
        drop_idle(&mut decoders, start + DECODER_IDLE);
        assert_eq!(decoders.keys().collect::<Vec<_>>(), [&"live"]);
    }

    #[test]
    fn skipping_halves_the_size() {
        let (w, h, out) = to_bgra(&picture(100, 128, 128, false), 2);
        assert_eq!((w, h), (2, 2));
        assert_eq!(out.len(), 16);
    }

    #[test]
    fn small_tiles_skip_pixels_but_never_show_less_than_they_need() {
        assert_eq!(skip_for((1920, 1080), (0, 0)), 1, "not measured yet");
        assert_eq!(skip_for((1920, 1080), (1920, 1080)), 1);
        assert_eq!(skip_for((1920, 1080), (1000, 600)), 1);
        assert_eq!(skip_for((1920, 1080), (900, 500)), 2);
        assert_eq!(
            skip_for((3840, 2160), (100, 100)),
            4,
            "at most every fourth"
        );
    }
}
