//! My camera: opened with a preview first (`camera_dialog`), sent to the room only once I turn it
//! on. One thread reads it, shows me a small mirrored picture, and encodes what is watched: 720p at
//! 30 frames a second for a large view, 360p at 15 for tiles. It gives way before a screen share
//! does (`Core::camera_should_wait`), and the light on the camera goes out when this is dropped.

mod pixels;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod device;
#[cfg(windows)]
#[path = "windows.rs"]
mod device;
#[cfg(not(any(windows, target_os = "linux")))]
mod device {
    use super::{CameraInfo, StopSlot};
    use crate::screen::codec::Frame;
    use std::sync::atomic::AtomicBool;

    pub type StopHandle = ();
    pub fn shut_down(_: ()) {}
    pub fn list() -> Vec<CameraInfo> {
        Vec::new()
    }
    pub fn run(
        _: &str,
        _: &AtomicBool,
        _: &StopSlot,
        _: &mut dyn FnMut(Frame),
    ) -> Result<(), String> {
        Err("Cameras need Windows or Linux".into())
    }
}

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hermes_client_core::Core;
use hermes_client_core::proto::voice::VideoSource;
use hermes_client_core::voice::ScreenFrame;

use super::capture::Adapt;
use super::codec::{Encoder, Frame};
use super::{Latest, scale};
use crate::shell::ChannelKey;

/// The largest picture sent, and that of the low layer (also my own preview).
const LARGE: (u32, u32) = (1280, 720);
const SMALL: (u32, u32) = (640, 360);
/// Pictures arriving faster than this are left out (30 a second, with room for uneven ones).
const EVERY: Duration = Duration::from_millis(28);
const SMALL_EVERY: Duration = Duration::from_millis(60);
const LARGE_BITS: u32 = 1_800_000;
const SMALL_BITS: u32 = 350_000;
/// How long a camera that stopped answering gets before it is shut down from outside.
const STOP_PATIENCE: Duration = Duration::from_millis(500);

/// A camera to choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraInfo {
    /// The system's lasting name for it (`voice.camera`).
    pub id: String,
    pub name: String,
}

/// Where a device puts what ends a read that never returns.
pub type StopSlot = Mutex<Option<device::StopHandle>>;

/// Debug builds with `HERMES_FAKE_CAMERA` set: a moving picture instead of real cameras.
const FAKE: &str = "fake";

fn faked() -> bool {
    cfg!(debug_assertions) && std::env::var_os("HERMES_FAKE_CAMERA").is_some()
}

/// The cameras of this computer (call it off the UI thread). None of them is turned on.
pub fn list() -> Vec<CameraInfo> {
    if faked() {
        return vec![CameraInfo {
            id: FAKE.into(),
            name: "Test picture".into(),
        }];
    }
    device::list()
}

/// The camera to open: the one chosen last while it is there, else the first.
pub fn pick<'a>(list: &'a [CameraInfo], chosen: &str) -> Option<&'a CameraInfo> {
    list.iter()
        .find(|c| c.id == chosen)
        .or_else(|| list.first())
}

/// What the window tells the camera's thread.
#[derive(Default)]
struct Asks {
    stop: AtomicBool,
    /// My own picture shows somewhere.
    preview: AtomicBool,
    keyframe: AtomicBool,
    small_keyframe: AtomicBool,
}

/// An open camera; dropping it turns it off.
pub struct Camera {
    pub id: String,
    asks: Arc<Asks>,
    slot: Arc<StopSlot>,
}

impl std::fmt::Debug for Camera {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Camera").finish_non_exhaustive()
    }
}

impl Camera {
    /// Opens camera `id`; my own picture goes to `latest` as `me`. The receiver gets why it ended,
    /// when that was not this being dropped.
    pub fn start(
        core: Core,
        id: String,
        latest: Arc<Latest>,
        me: ChannelKey,
    ) -> Result<(Camera, tokio::sync::oneshot::Receiver<String>), String> {
        let asks = Arc::new(Asks::default());
        asks.preview.store(true, Ordering::Relaxed);
        let slot = Arc::new(StopSlot::default());
        let (ended, why) = tokio::sync::oneshot::channel();
        let (thread_asks, thread_slot, thread_id) = (asks.clone(), slot.clone(), id.clone());
        std::thread::Builder::new()
            .name("hermes-camera".into())
            .spawn(move || {
                super::background_priority();
                let asks = thread_asks;
                let mut sender = Sender::new(core, latest, me, asks.clone());
                let mut each = |frame| {
                    if !asks.stop.load(Ordering::Relaxed) {
                        sender.frame(frame, Instant::now());
                    }
                };
                let result = if thread_id == FAKE && faked() {
                    fake(&asks.stop, &mut each);
                    Ok(())
                } else {
                    device::run(&thread_id, &asks.stop, &thread_slot, &mut each)
                };
                if let Some(handle) = lock(&thread_slot).take() {
                    device::shut_down(handle);
                }
                if !asks.stop.load(Ordering::Relaxed) {
                    let err = result.err().unwrap_or_else(|| "The camera stopped".into());
                    tracing::warn!("camera: {err}");
                    let _ = ended.send(err);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok((Camera { id, asks, slot }, why))
    }

    pub fn request_keyframe(&self, low: bool) {
        let ask = match low {
            true => &self.asks.small_keyframe,
            false => &self.asks.keyframe,
        };
        ask.store(true, Ordering::Relaxed);
    }

    /// Whether my own picture shows anywhere.
    pub fn show_preview(&self, show: bool) {
        self.asks.preview.store(show, Ordering::Relaxed);
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.asks.stop.store(true, Ordering::Relaxed);
        // The thread ends by itself with the next picture. One that waits for a picture that never
        // comes would leave the camera on.
        let slot = self.slot.clone();
        let _ = std::thread::Builder::new()
            .name("hermes-camera-stop".into())
            .spawn(move || {
                std::thread::sleep(STOP_PATIENCE);
                if let Some(handle) = lock(&slot).take() {
                    device::shut_down(handle);
                }
            });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `size` made to fit `most`, never larger than it was, with even sides (H.264 needs them).
fn fit(size: (u32, u32), most: (u32, u32)) -> (u32, u32) {
    let by = (f64::from(most.0) / f64::from(size.0))
        .min(f64::from(most.1) / f64::from(size.1))
        .min(1.);
    let side = |n: u32| (((f64::from(n) * by).round() as u32) & !1).max(2);
    (side(size.0), side(size.1))
}

fn shrink(frame: Frame, most: (u32, u32)) -> Frame {
    let to = fit((frame.width, frame.height), most);
    if to == (frame.width, frame.height) {
        return frame;
    }
    Frame {
        pixels: scale::down(&frame.pixels, frame.width, frame.height, to.0, to.1),
        width: to.0,
        height: to.1,
        bgra: frame.bgra,
    }
}

/// One of the two sizes sent.
struct Layer {
    encoder: Option<Encoder>,
    bits: u32,
    fps: f32,
    /// The next picture has to stand on its own.
    fresh: bool,
    /// The [`Adapt`] level the encoder follows.
    level: usize,
}

/// How much of a layer's bitrate each level keeps.
const LEVEL_BITS: [f64; 4] = [1.0, 0.6, 0.35, 0.2];

impl Layer {
    fn new(bits: u32, fps: f32) -> Layer {
        Layer {
            encoder: None,
            bits,
            fps,
            fresh: true,
            level: 0,
        }
    }

    fn encode(
        &mut self,
        frame: &Frame,
        keyframe: bool,
        level: usize,
    ) -> Result<Option<(Vec<u8>, bool)>, String> {
        let encoder = match &mut self.encoder {
            Some(encoder) => encoder,
            none => {
                self.level = 0;
                let (w, h) = (frame.width, frame.height);
                none.insert(Encoder::camera(w, h, self.fps, self.bits)?)
            }
        };
        let out = encoder.encode(frame, keyframe || self.fresh)?;
        if self.level != level {
            self.level = level;
            let bits = f64::from(self.bits) * LEVEL_BITS[level.min(LEVEL_BITS.len() - 1)];
            encoder.set_pace(bits as u32, self.fps);
        }
        self.fresh &= out.is_none();
        Ok(out)
    }
}

/// The camera's pictures on their way: to my own tile, and encoded to who watches.
struct Sender {
    core: Core,
    latest: Arc<Latest>,
    me: ChannelKey,
    asks: Arc<Asks>,
    started: Instant,
    last: Option<Instant>,
    last_small: Option<Instant>,
    large: Layer,
    small: Layer,
    adapt: Adapt,
    count: u64,
}

impl Sender {
    fn new(core: Core, latest: Arc<Latest>, me: ChannelKey, asks: Arc<Asks>) -> Sender {
        let now = Instant::now();
        Sender {
            core,
            latest,
            me,
            asks,
            started: now,
            last: None,
            last_small: None,
            large: Layer::new(LARGE_BITS, 30.),
            small: Layer::new(SMALL_BITS, 15.),
            adapt: Adapt::new(now),
            count: 0,
        }
    }

    fn frame(&mut self, frame: Frame, now: Instant) {
        if self.last.is_some_and(|t| now.duration_since(t) < EVERY) {
            return;
        }
        self.last = Some(now);
        self.count += 1;
        let demand = self.core.camera_demand();
        let on = self.core.camera_on() && demand.watchers.is_some();
        let (mut large, mut low) = (on && demand.wants_high(), on && demand.wants_low());
        if large || low {
            if self.core.camera_should_wait(EVERY) {
                self.adapt.behind(now);
                (large, low) = (false, false);
            } else {
                self.adapt.keeping_up(now);
            }
        }
        // Not wanted now: whoever watches next starts at a whole picture.
        self.large.fresh |= !(on && demand.wants_high());
        self.small.fresh |= !(on && demand.wants_low());
        let small_due = self
            .last_small
            .is_none_or(|t| now.duration_since(t) >= SMALL_EVERY);
        let preview = small_due && self.asks.preview.load(Ordering::Relaxed);
        low &= small_due;
        // A link this slow gets half the pictures as well.
        large &= self.adapt.level() < 2 || self.count.is_multiple_of(2);
        if !(large || low || preview) {
            return;
        }
        let frame = shrink(frame, LARGE);
        if large {
            self.send(&frame, false);
        }
        if low || preview {
            self.last_small = Some(now);
            let frame = shrink(frame, SMALL);
            if low {
                self.send(&frame, true);
            }
            if preview && let Some(image) = mirrored(&frame) {
                self.latest
                    .put((self.me.clone(), VideoSource::Camera), image);
            }
        }
    }

    fn send(&mut self, frame: &Frame, low: bool) {
        let (layer, ask) = match low {
            true => (&mut self.small, &self.asks.small_keyframe),
            false => (&mut self.large, &self.asks.keyframe),
        };
        let asked = ask.swap(false, Ordering::Relaxed);
        match layer.encode(frame, asked, self.adapt.level()) {
            Ok(Some((data, keyframe))) => {
                let sent = self.core.send_screen_frame(ScreenFrame {
                    source: VideoSource::Camera,
                    keyframe,
                    low,
                    width: u16::try_from(frame.width).unwrap_or(u16::MAX),
                    height: u16::try_from(frame.height).unwrap_or(u16::MAX),
                    timestamp: u32::try_from(self.started.elapsed().as_millis())
                        .unwrap_or(u32::MAX),
                    data,
                    ..ScreenFrame::default()
                });
                // The pictures after a lost one build on it.
                layer.fresh |= !sent;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!("camera: encoding: {err}");
                layer.encoder = None;
                layer.fresh = true;
            }
        }
    }
}

/// My own picture, the way a mirror shows it.
fn mirrored(frame: &Frame) -> Option<Arc<gpui_kit::RenderImage>> {
    let mut pixels = Vec::with_capacity(frame.pixels.len());
    for row in frame.pixels.chunks_exact(frame.width as usize * 4) {
        for p in row.as_chunks::<4>().0.iter().rev() {
            // Cameras leave the fourth byte at anything.
            pixels.extend_from_slice(&match frame.bgra {
                true => [p[0], p[1], p[2], 255],
                false => [p[2], p[1], p[0], 255],
            });
        }
    }
    let buffer = image::RgbaImage::from_raw(frame.width, frame.height, pixels)?;
    Some(Arc::new(gpui_kit::RenderImage::new(vec![
        image::Frame::new(buffer),
    ])))
}

/// A picture that moves, 30 times a second.
fn fake(stop: &AtomicBool, each: &mut dyn FnMut(Frame)) {
    let (width, height) = LARGE;
    let mut n = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        let bar = n * 8 % width;
        for y in 0..height {
            for x in 0..width {
                let lit = x.abs_diff(bar) < 40;
                let shade = (x * 255 / width) as u8;
                pixels.extend_from_slice(&match lit {
                    true => [60, 170, 255, 255],
                    false => [shade, (y * 200 / height) as u8, 90, 255],
                });
            }
        }
        each(Frame {
            width,
            height,
            bgra: true,
            pixels,
        });
        n = n.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(33));
    }
}

/// How well a camera's own format (width, height, frames a second) suits: the largest up to 720p
/// that is smooth, else the smallest above it.
#[cfg_attr(not(windows), allow(dead_code))]
fn score((width, height, fps): (u32, u32, f64)) -> i64 {
    let area = i64::from(width) * i64::from(height);
    let largest = i64::from(LARGE.0) * i64::from(LARGE.1);
    // Up to 720p more pixels are better; past it each one only costs.
    let size = if area <= largest {
        area
    } else {
        largest - (area - largest) / 4
    };
    // Below 24 frames a second a face jerks; past 30 nothing is gained.
    let smooth = (fps.min(30.) / 24.).min(1.);
    (size as f64 * smooth * smooth) as i64 - (fps - 30.).max(0.) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_format_is_smooth_and_about_720p() {
        let best = |list: &[(u32, u32, f64)]| {
            list.iter()
                .copied()
                .max_by_key(|f| score(*f))
                .map(|f| (f.0, f.1, f.2 as u32))
        };
        let common = [
            (640, 480, 30.),
            (1280, 720, 10.),
            (1280, 720, 30.),
            (1280, 720, 60.),
            (1920, 1080, 30.),
            (3840, 2160, 30.),
        ];
        assert_eq!(best(&common), Some((1280, 720, 30)));
        // 720p only as a slide show: smaller, but moving.
        assert_eq!(best(&common[..2]), Some((640, 480, 30)));
        assert_eq!(
            best(&[(320, 240, 30.), (1920, 1080, 30.)]),
            Some((1920, 1080, 30))
        );
    }

    #[test]
    fn pictures_fit_with_even_sides_and_never_grow() {
        assert_eq!(fit((1920, 1080), LARGE), (1280, 720));
        assert_eq!(fit((640, 480), LARGE), (640, 480));
        assert_eq!(fit((640, 480), SMALL), (480, 360));
        assert_eq!(fit((641, 481), LARGE), (640, 480));
        assert_eq!(fit((720, 1280), LARGE), (404, 720));
        assert_eq!(fit((1, 1), SMALL), (2, 2));
    }

    #[test]
    fn the_chosen_camera_or_the_first() {
        let camera = |id: &str| CameraInfo {
            id: id.into(),
            name: id.into(),
        };
        let list = [camera("a"), camera("b")];
        assert_eq!(pick(&list, "b").unwrap().id, "b");
        assert_eq!(pick(&list, "unplugged").unwrap().id, "a");
        assert_eq!(pick(&[], "b"), None);
    }

    #[test]
    fn a_layer_starts_whole_and_again_when_asked() {
        let frame = Frame {
            width: 64,
            height: 48,
            bgra: true,
            pixels: vec![90; 64 * 48 * 4],
        };
        let mut layer = Layer::new(SMALL_BITS, 15.);
        let mut key = |asked, level| {
            let out = layer.encode(&frame, asked, level).unwrap();
            out.is_some_and(|(_, key)| key)
        };
        assert!(key(false, 0));
        assert!(!key(false, 0));
        assert!(!key(false, 3), "a slower link needs no new start");
        assert!(key(true, 3));
    }

    #[test]
    fn my_own_picture_is_mirrored_and_solid() {
        let frame = Frame {
            width: 2,
            height: 1,
            bgra: true,
            pixels: vec![1, 2, 3, 0, 4, 5, 6, 0],
        };
        let image = mirrored(&frame).unwrap();
        assert_eq!(image.as_bytes(0).unwrap(), [4, 5, 6, 255, 1, 2, 3, 255]);
    }
}
