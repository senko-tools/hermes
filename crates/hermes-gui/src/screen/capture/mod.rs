//! Capturing and encoding my screen while I share it, on two threads that work in parallel
//! (capturing and scaling; encoding and sending). Windows (Desktop Duplication, GDI, xcap for
//! windows) and Linux (`linux`: X11 directly, Wayland through the ScreenCast portal); elsewhere
//! [`Capture::start`] fails with a message (watching works everywhere).

// Capturing is Windows and Linux only, and the hardware path (adapting steps) Windows only; the
// sizing rules are tested everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

mod estimate;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub mod portal;
mod run;
mod sources;

use run::*;
pub use sources::*;

use std::sync::Arc;
#[cfg(any(windows, target_os = "linux"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use hermes_client_core::Core;
use hermes_client_core::proto::voice::{MAX_VIDEO_DIMENSION, MAX_VIDEO_FPS};

#[cfg(any(windows, target_os = "linux"))]
use super::codec::Frame;

/// How large and how often a share is sent (`voice.share_resolution`, `voice.share_fps`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    /// Pictures are scaled down to fit this (keeping the aspect ratio).
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    /// The most a share sends (bits per second), whatever the size and preference.
    pub max_bitrate: Option<u32>,
}

/// The resolutions offered.
pub use hermes_client_core::config::ShareResolution;
/// The frame rates offered.
pub const FRAME_RATES: [u32; 3] = [15, 30, 60];
/// The upload limits offered, in Mbit/s (0: automatic, following the size and frame rate).
pub const UPLOAD_LIMITS: [u32; 4] = [0, 4, 8, 16];

impl Quality {
    /// `max_mbps` 0 is no limit.
    pub fn from_config(resolution: ShareResolution, fps: u32, max_mbps: u32) -> Quality {
        let max = u32::from(MAX_VIDEO_DIMENSION);
        let (max_width, max_height) = match resolution {
            ShareResolution::P720 => (1280, 720),
            ShareResolution::P1080 => (1920, 1080),
            ShareResolution::P1440 => (2560, 1440),
            ShareResolution::P2160 => (3840, 2160),
            ShareResolution::Native => (max, max),
        };
        Quality {
            max_width,
            max_height,
            fps: fps.clamp(1, MAX_VIDEO_FPS),
            max_bitrate: (max_mbps > 0).then(|| max_mbps.saturating_mul(1_000_000)),
        }
    }
}

/// What a share keeps when the machine or the connection cannot keep up, and what it gives
/// way on first (`voice.share_preference`). Clarity also spends more bits on every picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preference {
    /// Keep the frame rate; lower the bitrate, then the size.
    Smoothness,
    /// Lower the bitrate a little, then the frame rate, then the size.
    Mixed,
    /// Keep the size and sharp pictures; lower the frame rate.
    Clarity,
}

/// The preferences offered, in order.
pub const PREFERENCES: [Preference; 3] = [
    Preference::Smoothness,
    Preference::Mixed,
    Preference::Clarity,
];

/// One step down from the full quality: factors for the frame rate, the size and the bitrate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub fps: f64,
    pub size: f64,
    pub bits: f64,
}

const fn step(fps: f64, size: f64, bits: f64) -> Step {
    Step { fps, size, bits }
}

impl Preference {
    pub fn from_config(value: hermes_client_core::config::SharePreference) -> Preference {
        use hermes_client_core::config::SharePreference as P;
        match value {
            P::Smoothness => Preference::Smoothness,
            P::Mixed => Preference::Mixed,
            P::Clarity => Preference::Clarity,
        }
    }

    pub fn config_value(self) -> hermes_client_core::config::SharePreference {
        use hermes_client_core::config::SharePreference as P;
        match self {
            Preference::Smoothness => P::Smoothness,
            Preference::Mixed => P::Mixed,
            Preference::Clarity => P::Clarity,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Preference::Smoothness => "Smoothness",
            Preference::Mixed => "Mixed",
            Preference::Clarity => "Clarity",
        }
    }

    /// Bits for each picture against [`hardware_bitrate`]: clearer pictures cost more.
    fn bits(self) -> f64 {
        match self {
            Preference::Smoothness => 1.0,
            Preference::Mixed => 1.4,
            Preference::Clarity => 2.0,
        }
    }

    /// Full quality, then each step down while the share falls behind.
    pub fn steps(self) -> [Step; 4] {
        match self {
            Preference::Smoothness => [
                step(1.0, 1.0, 1.0),
                step(1.0, 1.0, 0.6),
                step(1.0, 0.75, 0.6),
                step(1.0, 0.5, 0.6),
            ],
            Preference::Mixed => [
                step(1.0, 1.0, 1.0),
                step(1.0, 1.0, 0.7),
                step(0.5, 1.0, 0.7),
                step(0.5, 0.75, 0.7),
            ],
            Preference::Clarity => [
                step(1.0, 1.0, 1.0),
                step(0.5, 1.0, 1.0),
                step(0.25, 1.0, 1.0),
                step(0.25, 0.75, 1.0),
            ],
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Preference::Smoothness => 0,
            Preference::Mixed => 1,
            Preference::Clarity => 2,
        }
    }

    fn from_u8(value: u8) -> Preference {
        match value {
            1 => Preference::Mixed,
            2 => Preference::Clarity,
            _ => Preference::Smoothness,
        }
    }
}

/// What the encoder is set to at a moment of a share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub fps: u32,
    pub size: (u32, u32),
    pub bitrate: u32,
}

/// The target for a `screen`-sized picture at `quality` with `preference`, `level` steps
/// down. The bitrate follows the configured frame rate, so fewer frames get more bits each.
/// The upload limit caps the full-quality bitrate, so each step down still sends less.
pub fn target(
    quality: Quality,
    preference: Preference,
    level: usize,
    screen: (u32, u32),
) -> Target {
    let steps = preference.steps();
    let step = steps[level.min(steps.len() - 1)];
    let (w, h) = fit(screen.0, screen.1, quality);
    let even = |n: f64| ((n as u32) & !1).max(2);
    let size = (
        even(f64::from(w) * step.size),
        even(f64::from(h) * step.size),
    );
    let fps = ((f64::from(quality.fps) * step.fps).round() as u32).clamp(1, quality.fps);
    let full = f64::from(hardware_bitrate(size.0, size.1, quality.fps)) * preference.bits();
    let full = quality
        .max_bitrate
        .map_or(full, |max| full.min(f64::from(max)));
    let bits = full * step.bits;
    Target {
        fps,
        size,
        bitrate: bits.clamp(1_000_000.0, 50_000_000.0) as u32,
    }
}

/// A share falling behind steps down one [`Step`] at a time (at most every
/// [`Adapt::DOWN_GAP`]); keeping up for [`Adapt::UP_AFTER`] steps it back up.
#[derive(Debug)]
pub struct Adapt {
    level: usize,
    changed: Instant,
    calm_since: Instant,
}

impl Adapt {
    const DOWN_GAP: Duration = Duration::from_secs(2);
    const UP_AFTER: Duration = Duration::from_secs(8);
    const LEVELS: usize = 4;

    pub fn new(now: Instant) -> Adapt {
        Adapt {
            level: 0,
            changed: now,
            calm_since: now,
        }
    }

    pub fn level(&self) -> usize {
        self.level
    }

    /// How long ago the level last changed.
    pub fn since_change(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.changed)
    }

    /// The share fell behind; `true` if this steps it down.
    pub fn behind(&mut self, now: Instant) -> bool {
        self.calm_since = now;
        if self.level + 1 < Self::LEVELS && now.duration_since(self.changed) >= Self::DOWN_GAP {
            self.level += 1;
            self.changed = now;
            return true;
        }
        false
    }

    /// Nothing went wrong this frame; `true` if this steps it back up.
    pub fn keeping_up(&mut self, now: Instant) -> bool {
        if self.level > 0
            && now.duration_since(self.calm_since) >= Self::UP_AFTER
            && now.duration_since(self.changed) >= Self::UP_AFTER
        {
            self.level -= 1;
            self.changed = now;
            self.calm_since = now;
            return true;
        }
        false
    }
}

/// Settings a running share follows as they change.
#[derive(Debug, Default)]
struct Tuning {
    preference: AtomicU8,
    /// Keyframes of the full layer the server asked for (watchers lost frames, or started
    /// watching).
    requests: AtomicU32,
    /// A recovery frame of the full layer is wanted (a keyframe where the encoder has no
    /// long-term reference).
    recovery: AtomicBool,
    /// The same for the low layer.
    low_keyframe: AtomicBool,
    low_recovery: AtomicBool,
}

/// A still screen sends its last picture again this often (as an ordinary frame, a few bytes),
/// so watchers can tell a still share from a stopped one. Keyframes are never sent on a timer:
/// each one is a big burst that looks coarse at the share's bitrate (a visible "pulse"), so
/// they only go out when the share starts, when the server asks for one (someone started
/// watching, lost frames or could not decode) and after a refused frame.
#[cfg(any(windows, target_os = "linux"))]
const REPEAT_EVERY: Duration = Duration::from_secs(5);

/// How often the share's numbers are taken (for the stats overlay); they are logged every
/// [`LOG_EVERY`].
#[cfg(any(windows, target_os = "linux"))]
const STATS_EVERY: Duration = Duration::from_secs(1);
/// How often the share's numbers are logged.
#[cfg(any(windows, target_os = "linux"))]
const LOG_EVERY: Duration = Duration::from_secs(10);

/// My running share's numbers over the last second, for the stats overlay.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SendLive {
    /// Capture source and encoder, e.g. "GPU, NVIDIA H.264 Encoder MFT".
    pub what: String,
    pub size: (u32, u32),
    pub target_fps: u32,
    pub captured_fps: f64,
    pub sent_fps: f64,
    pub encode_ms: f64,
    pub kbit_per_sec: f64,
    pub keyframes: u32,
    /// Captured while the encoder was still busy.
    pub dropped: u32,
    /// Encoded, but the connection's queue was full.
    pub refused: u32,
    /// Not encoded while my frames still waited on the link.
    pub held: u32,
}

/// The last second's numbers and when they were taken.
static SEND_LIVE: std::sync::Mutex<Option<(std::time::Instant, SendLive)>> =
    std::sync::Mutex::new(None);

/// My share's numbers, while it runs (`None` when none came for a few seconds).
pub fn send_live() -> Option<SendLive> {
    let live = SEND_LIVE.lock().ok()?;
    live.as_ref()
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(3))
        .map(|(_, live)| live.clone())
}

#[cfg(any(windows, target_os = "linux"))]
fn publish_send_live(live: SendLive) {
    if let Ok(mut slot) = SEND_LIVE.lock() {
        *slot = Some((std::time::Instant::now(), live));
    }
}

/// After the connection refused a frame, the watchers wait for a keyframe; one is made at most
/// this often, so a congested connection does not get a keyframe (the largest frames) after
/// every refused frame.
#[cfg(any(windows, target_os = "linux"))]
const RESYNC_GAP: Duration = Duration::from_millis(500);

/// While nobody watches, how often the capture thread looks whether someone started to.
#[cfg(any(windows, target_os = "linux"))]
const IDLE_POLL: Duration = Duration::from_millis(100);

/// A running capture; dropping it stops the threads.
pub struct Capture {
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    tuning: Arc<Tuning>,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Capture")
    }
}

impl Capture {
    /// Starts capturing `screen` (its system name; empty or unknown = the primary screen) and
    /// sending it through `core`, which must already share ([`Core::start_screen_share`]).
    pub fn start(
        core: Core,
        screen: &str,
        quality: Quality,
        preference: Preference,
    ) -> Result<Capture, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(true));
        let tuning = Arc::new(Tuning::default());
        tuning
            .preference
            .store(preference.to_u8(), Ordering::Relaxed);
        start_thread(
            core,
            screen,
            quality,
            stop.clone(),
            keyframe.clone(),
            tuning.clone(),
        )?;
        Ok(Capture {
            stop,
            keyframe,
            tuning,
        })
    }

    /// Linux (Wayland): streams what the desktop's dialog picked ([`portal::pick`]).
    #[cfg(target_os = "linux")]
    pub fn start_portal(
        core: Core,
        picked: portal::Picked,
        quality: Quality,
        preference: Preference,
    ) -> Result<Capture, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(true));
        let tuning = Arc::new(Tuning::default());
        tuning
            .preference
            .store(preference.to_u8(), Ordering::Relaxed);
        portal::start(picked, core, quality, stop.clone(), keyframe.clone())?;
        Ok(Capture {
            stop,
            keyframe,
            tuning,
        })
    }

    /// The server asked for a keyframe of a layer, or a recovery frame (everyone who lost
    /// frames still has the long-term reference): the next frame of that layer is one.
    pub fn request_keyframe(&self, low: bool, recovery: bool) {
        match (low, recovery) {
            (true, true) => self.tuning.low_recovery.store(true, Ordering::Relaxed),
            (true, false) => self.tuning.low_keyframe.store(true, Ordering::Relaxed),
            (false, recovery) => {
                self.tuning.requests.fetch_add(1, Ordering::Relaxed);
                if recovery {
                    self.tuning.recovery.store(true, Ordering::Relaxed);
                } else {
                    self.keyframe.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    /// Changes the preference of the running share (from its next frame).
    pub fn set_preference(&self, preference: Preference) {
        self.tuning
            .preference
            .store(preference.to_u8(), Ordering::Relaxed);
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The largest even size within the quality's maximum with the aspect ratio of
/// `width`×`height` (never larger than it).
pub fn fit(width: u32, height: u32, quality: Quality) -> (u32, u32) {
    let scale = (f64::from(quality.max_width) / f64::from(width.max(1)))
        .min(f64::from(quality.max_height) / f64::from(height.max(1)))
        .min(1.0);
    let even = |n: f64| ((n as u32) & !1).max(2);
    (
        even(f64::from(width) * scale),
        even(f64::from(height) * scale),
    )
}

#[cfg(target_os = "linux")]
use linux::start_thread;

/// Bitrate of a hardware-encoded share (bits per second): about 0.1 bit per pixel per frame,
/// 2 to 40 Mbit/s (1440p at 60 fps: 22 Mbit/s; 4K at 60 fps: the 40 Mbit/s cap). Less than
/// this smears text while scrolling.
pub fn hardware_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let bits = f64::from(width) * f64::from(height) * f64::from(fps) * 0.1;
    bits.clamp(2_000_000.0, 40_000_000.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn a_slow_link_gets_fewer_frames_without_flicker() {
        let full = 1_000_000;
        assert_eq!(run::pace(800_000, full, 1), 1);
        assert_eq!(run::pace(400_000, full, 1), 2);
        assert_eq!(run::pace(100_000, full, 1), 4);
        assert_eq!(run::pace(500_000, full, 2), 2, "not up again right away");
        assert_eq!(run::pace(700_000, full, 2), 1);
        assert_eq!(run::pace(350_000, full, 4), 2);
    }

    /// Needs a desktop: `cargo test -p hermes-gui windows_are_listed -- --ignored`.
    #[test]
    #[ignore = "needs a desktop"]
    #[cfg(windows)]
    fn windows_are_listed_and_captured() {
        let list = sources(true);
        let window = list
            .iter()
            .find(|s| s.window && !s.minimized)
            .expect("no windows");
        let picture = window.picture.as_ref().expect("no picture");
        eprintln!("{}: {}x{}", window.title, picture.width(), picture.height());
        assert!(picture.width() <= THUMB_WIDTH);
        assert!(
            list.iter().any(|s| !s.window && s.value.is_empty()),
            "no primary screen"
        );
    }

    #[test]
    fn shares_fit_their_resolution_and_stay_even() {
        let hd = Quality::from_config(ShareResolution::P720, 10, 0);
        assert_eq!(fit(2560, 1440, hd), (1280, 720));
        assert_eq!(fit(1920, 1080, hd), (1280, 720));
        assert_eq!(fit(1280, 720, hd), (1280, 720));
        assert_eq!(fit(1024, 768, hd), (960, 720));
        assert_eq!(fit(3440, 1440, hd), (1280, 534));
        assert_eq!(fit(801, 601, hd), (800, 600));
        assert_eq!(fit(1, 1, hd), (2, 2));
        let full = Quality::from_config(ShareResolution::P1080, 30, 0);
        assert_eq!(fit(2560, 1440, full), (1920, 1080));
        assert_eq!(fit(1280, 720, full), (1280, 720), "never scaled up");
        let native = Quality::from_config(ShareResolution::Native, 60, 0);
        assert_eq!(
            fit(5120, 1440, native),
            (3840, 1080),
            "within the protocol's limit"
        );
        assert_eq!(native.fps, 60);
        assert_eq!(
            Quality::from_config(ShareResolution::Native, 120, 0).fps,
            60,
            "the protocol's limit"
        );
    }

    #[test]
    fn preferences_give_way_differently() {
        let q = Quality::from_config(ShareResolution::P1440, 60, 0);
        let screen = (2560, 1440);
        let full = |p| target(q, p, 0, screen);
        // At full quality all keep size and frame rate; clearer pictures cost more bits.
        for p in PREFERENCES {
            assert_eq!((full(p).size, full(p).fps), ((2560, 1440), 60));
        }
        assert!(full(Preference::Smoothness).bitrate < full(Preference::Mixed).bitrate);
        assert!(full(Preference::Mixed).bitrate < full(Preference::Clarity).bitrate);
        assert_eq!(
            full(Preference::Smoothness).bitrate,
            hardware_bitrate(2560, 1440, 60)
        );

        // Falling behind all the way: smoothness keeps 60 fps, clarity keeps the size.
        let worst = |p| target(q, p, 3, screen);
        assert_eq!(worst(Preference::Smoothness).fps, 60);
        assert_eq!(worst(Preference::Smoothness).size, (1280, 720));
        assert_eq!(worst(Preference::Mixed).fps, 30);
        assert_eq!(worst(Preference::Clarity).fps, 15);
        assert_eq!(target(q, Preference::Clarity, 2, screen).size, (2560, 1440));
        // Clarity's fewer frames keep the bits per second: more bits each.
        assert_eq!(
            target(q, Preference::Clarity, 1, screen).bitrate,
            full(Preference::Clarity).bitrate
        );
        // The upload limit caps every preference at every step, and smoothness stepping down
        // still sends less (clarity keeps its bits for fewer frames).
        let capped = Quality::from_config(ShareResolution::P1440, 60, 8);
        for p in PREFERENCES {
            for level in 0..4 {
                assert!(target(capped, p, level, screen).bitrate <= 8_000_000);
            }
            assert_eq!(target(capped, p, 0, screen).bitrate, 8_000_000);
        }
        assert!(target(capped, Preference::Smoothness, 3, screen).bitrate < 8_000_000);
        // Levels past the last count as the last.
        assert_eq!(
            target(q, Preference::Mixed, 9, screen),
            worst(Preference::Mixed)
        );

        for p in PREFERENCES {
            assert_eq!(Preference::from_config(p.config_value()), p);
            assert_eq!(Preference::from_u8(p.to_u8()), p);
        }
        assert_eq!(
            Quality::from_config(ShareResolution::P2160, 60, 0).max_height,
            2160
        );
    }

    #[test]
    fn falling_behind_steps_down_and_keeping_up_steps_back() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut adapt = Adapt::new(start);
        // Not more often than every two seconds.
        assert!(!adapt.behind(at(100)));
        assert!(adapt.behind(at(2_000)));
        assert!(!adapt.behind(at(3_000)));
        assert!(adapt.behind(at(4_000)));
        assert!(adapt.behind(at(6_000)));
        assert_eq!(adapt.level(), 3);
        assert!(!adapt.behind(at(9_000)), "no lower than the last step");
        // Back up only after eight calm seconds, one step at a time.
        assert!(!adapt.keeping_up(at(12_000)));
        assert!(adapt.keeping_up(at(17_000)));
        assert_eq!(adapt.level(), 2);
        assert!(!adapt.keeping_up(at(20_000)));
        assert!(adapt.keeping_up(at(25_000)));
        // Trouble restarts the calm (and steps down no sooner than two seconds after a change).
        assert!(!adapt.behind(at(26_000)));
        assert!(adapt.behind(at(27_000)));
        assert!(!adapt.keeping_up(at(34_000)));
        assert!(adapt.keeping_up(at(35_000)));
    }

    /// Captures this machine's primary screen both ways, then scales, encodes and decodes it,
    /// printing how long each step takes. Needs a desktop:
    /// `cargo test -p hermes-gui real_screen -- --ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a real screen"]
    fn real_screen_is_captured_and_encoded() {
        let monitor = pick_monitor("").unwrap();
        let name = monitor.name().unwrap();
        let quality = Quality::from_config(ShareResolution::P1080, 30, 0);
        let mut duplicator = super::super::dxgi::Duplicator::open(&name).unwrap();
        // The first call returns the current desktop; later ones only on change.
        let begin = Instant::now();
        let shot = (0..20)
            .find_map(|_| duplicator.next(100).unwrap())
            .expect("a picture within two seconds");
        println!(
            "dxgi {}x{} in {:?}",
            shot.width,
            shot.height,
            begin.elapsed()
        );
        let begin = Instant::now();
        let gdi = monitor.capture_image().unwrap();
        println!(
            "gdi {}x{} in {:?}",
            gdi.width(),
            gdi.height(),
            begin.elapsed()
        );
        assert_eq!((shot.width, shot.height), gdi.dimensions());

        let begin = Instant::now();
        let frame = scale(shot, quality);
        println!(
            "dxgi scaled to {}x{} in {:?}",
            frame.width,
            frame.height,
            begin.elapsed()
        );
        let begin = Instant::now();
        let mut yuv =
            openh264::formats::YUVBuffer::new(frame.width as usize, frame.height as usize);
        yuv.read_bgra8(openh264::formats::BgraSliceU8::new(
            &frame.pixels,
            (frame.width as usize, frame.height as usize),
        ));
        println!("dxgi to YUV in {:?}", begin.elapsed());
        let mut encoder =
            super::super::codec::Encoder::new(frame.width, frame.height, 30.0, None).unwrap();
        let begin = Instant::now();
        let (key, _) = encoder.encode(&frame, true).unwrap().unwrap();
        println!("dxgi keyframe {} bytes in {:?}", key.len(), begin.elapsed());
        let begin = Instant::now();
        let (delta, _) = encoder.encode(&frame, false).unwrap().unwrap();
        println!(
            "dxgi delta frame {} bytes in {:?}",
            delta.len(),
            begin.elapsed()
        );
        let mut decoder =
            super::super::codec::Decoder::new(hermes_client_core::proto::voice::VideoCodec::H264)
                .unwrap();
        let begin = Instant::now();
        let picture = decoder.decode(&key).unwrap().unwrap();
        println!("dxgi decoded in {:?}", begin.elapsed());
        assert_eq!((picture.width, picture.height), (frame.width, frame.height));
    }

    /// Whether the GPU's encoder spends the bitrate it is given and how close the pictures come
    /// out: moving, detailed pictures at 1440p and 60 fps. Needs a screen (for its GPU), not
    /// its content. The picture is noisy on purpose, so the PSNR is low and only comparable with
    /// other runs of this test:
    /// `cargo test -p hermes-gui encoder_spends -- --ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a GPU with an H.264 encoder"]
    #[allow(unsafe_code)]
    fn encoder_spends_its_bitrate() {
        use super::super::gpu_convert::GpuConvert;
        use super::super::mf_encode::MfEncoder;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        const FRAMES: usize = 300;
        const SCROLL: usize = 11;
        let (w, h) = (2560usize, 1440usize);
        let monitor = pick_monitor("").unwrap();
        let duplicator = super::super::dxgi::Duplicator::open(&monitor.name().unwrap()).unwrap();
        let device = duplicator.device().clone();
        let context = unsafe { device.GetImmediateContext().unwrap() };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w as u32,
            Height: h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.unwrap();
        let texture = texture.unwrap();

        // A wide, detailed picture that scrolls under the frame, like a game panning; a band of
        // it changes completely every frame.
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut source = vec![255u8; 2 * w * h * 4];
        for y in 0..h {
            for x in 0..2 * w {
                let shade = ((x as f32 * 0.021).sin() * (y as f32 * 0.017).cos() * 70.
                    + (x as f32 * 0.13 + y as f32 * 0.07).sin() * 25.
                    + 128.) as i32
                    + (random() % 33) as i32
                    - 16;
                let at = (y * 2 * w + x) * 4;
                source[at] = shade.clamp(0, 255) as u8;
                source[at + 1] = (shade + 18).clamp(0, 255) as u8;
                source[at + 2] = (255 - shade).clamp(0, 255) as u8;
            }
        }

        let bitrate = hardware_bitrate(w as u32, h as u32, 60);
        let mut convert =
            GpuConvert::new(&device, (w as u32, h as u32), (w as u32, h as u32), 60).unwrap();
        let mut encoder = MfEncoder::new(
            &device,
            duplicator.luid(),
            (w as u32, h as u32),
            60,
            bitrate,
            hermes_client_core::proto::voice::VideoCodec::H264,
        )
        .unwrap();
        let mut sizes = Vec::new();
        let mut times = Vec::new();
        let mut stream = Vec::new();
        let mut references = std::collections::HashMap::new();
        for n in 0..FRAMES {
            let offset = (n * SCROLL) % w;
            // The band is inside the part shown this frame.
            for y in h / 2..h / 2 + h / 8 {
                let row = (y * 2 * w + offset) * 4;
                for chunk in source[row..row + w * 4].as_chunks_mut::<8>().0 {
                    chunk.copy_from_slice(&(random() | 0xFF00_0000_FF00_0000).to_le_bytes());
                }
            }
            let start = offset * 4;
            unsafe {
                context.UpdateSubresource(
                    &texture,
                    0,
                    None,
                    source[start..].as_ptr().cast(),
                    (2 * w * 4) as u32,
                    0,
                );
            }
            // What the picture should look like, for the frames compared afterwards.
            if (200..215).contains(&n) {
                let mut luma = vec![0u8; w * h];
                for (y, line) in luma.chunks_exact_mut(w).enumerate() {
                    let row = (y * 2 * w + offset) * 4;
                    for (out, px) in line.iter_mut().zip(source[row..].as_chunks::<4>().0) {
                        let (b, g, r) = (f32::from(px[0]), f32::from(px[1]), f32::from(px[2]));
                        *out = (16.5 + 0.257 * r + 0.504 * g + 0.098 * b) as u8;
                    }
                }
                references.insert(n, luma);
            }
            let nv12 = convert.convert(&texture).unwrap();
            let begin = Instant::now();
            for (data, is_key) in encoder.encode_plain(&nv12, n == 0).unwrap() {
                if !is_key {
                    sizes.push(data.len());
                }
                stream.push(data);
            }
            times.push(begin.elapsed());
        }
        times.sort();
        // How close the picture came out, without the band that changes completely.
        let mut decoder = super::super::codec::Decoder::software().unwrap();
        let mut decoded = 0;
        let (mut error, mut samples) = (0f64, 0f64);
        for data in &stream {
            let Some(picture) = decoder.decode(data).unwrap() else {
                continue;
            };
            if let Some(reference) = references.get(&decoded) {
                for (y, (got, want)) in picture
                    .y()
                    .chunks_exact(w)
                    .zip(reference.chunks_exact(w))
                    .enumerate()
                {
                    if (h / 2..h / 2 + h / 8).contains(&y) {
                        continue;
                    }
                    for (a, b) in got.iter().zip(want) {
                        let d = f64::from(*a) - f64::from(*b);
                        error += d * d;
                    }
                    samples += w as f64;
                }
            }
            decoded += 1;
        }
        let psnr = 10. * (255f64 * 255. / (error / samples.max(1.))).log10();
        let worst = times[times.len() * 99 / 100];
        println!("PSNR {psnr:.2} dB, encode p99 {worst:?}");
        let total: usize = sizes.iter().sum();
        let delivered = total as f64 * 8. * 60. / sizes.len().max(1) as f64 / 1000.;
        println!(
            "asked {} kbit/s, delivered {delivered:.0} kbit/s ({:.0} %), {} frames, \
                 largest {} kB, encode median {:?}\n    {}",
            bitrate / 1000,
            delivered / f64::from(bitrate / 1000) * 100.,
            sizes.len(),
            sizes.iter().max().copied().unwrap_or(0) / 1000,
            times[times.len() / 2],
            encoder.settings(),
        );
    }

    /// The hardware path on this machine's primary screen: capture on the GPU, convert to NV12
    /// there, encode with the GPU's encoder, at the screen's size, 1080p and 4K (scaled up),
    /// printing how long each step takes, then decodes the result with OpenH264 (what older
    /// watchers use). `cargo test -p hermes-gui --release real_screen_hardware -- --ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a real screen and a GPU with an H.264 encoder"]
    fn real_screen_hardware_is_captured_and_encoded() {
        use super::super::{gpu_convert::GpuConvert, mf_encode::MfEncoder};

        let monitor = pick_monitor("").unwrap();
        let mut duplicator =
            super::super::dxgi::Duplicator::open(&monitor.name().unwrap()).unwrap();
        assert!(duplicator.video(), "the device has video support");
        let shot = (0..20)
            .find_map(|_| duplicator.next_gpu(100).unwrap())
            .expect("a picture within two seconds");
        println!("gpu capture {}x{}", shot.width, shot.height);
        for output in [
            (shot.width & !1, shot.height & !1),
            (1920, 1080),
            (3840, 2160),
        ] {
            let mut convert =
                GpuConvert::new(duplicator.device(), (shot.width, shot.height), output, 60)
                    .unwrap();
            let mut encoder = MfEncoder::new(
                duplicator.device(),
                duplicator.luid(),
                output,
                60,
                hardware_bitrate(output.0, output.1, 60),
                hermes_client_core::proto::voice::VideoCodec::H264,
            )
            .unwrap();
            let mut frames = Vec::new();
            let mut times = Vec::new();
            for n in 0..60 {
                let begin = Instant::now();
                let nv12 = convert.convert(&shot.texture).unwrap();
                frames.extend(encoder.encode_plain(&nv12, n == 0).unwrap());
                times.push(begin.elapsed());
            }
            times.sort();
            let (key, is_key) = frames.first().cloned().expect("encoded frames");
            assert!(is_key, "the first frame is a keyframe");
            let delta: usize = frames[1..].iter().map(|(d, _)| d.len()).sum::<usize>()
                / frames.len().saturating_sub(1).max(1);
            println!(
                "{}x{} with {}: {} frames out of 60, convert+encode median {:?}, max {:?}; \
                 keyframe {} bytes, deltas {} bytes on average",
                output.0,
                output.1,
                encoder.name,
                frames.len(),
                times[times.len() / 2],
                times[times.len() - 1],
                key.len(),
                delta,
            );
            let mut decoder = super::super::codec::Decoder::new(
                hermes_client_core::proto::voice::VideoCodec::H264,
            )
            .unwrap();
            let begin = Instant::now();
            let picture = decoder.decode(&key).unwrap().expect("a decoded picture");
            println!("  OpenH264 decoded its keyframe in {:?}", begin.elapsed());
            assert_eq!((picture.width, picture.height), output);
            for (data, _) in &frames[1..] {
                decoder.decode(data).unwrap();
            }
            let mut best = super::super::codec::Decoder::new(
                hermes_client_core::proto::voice::VideoCodec::H264,
            )
            .unwrap();
            let mut times = Vec::new();
            for (data, _) in &frames {
                let begin = Instant::now();
                let _ = best.decode(data).unwrap();
                times.push(begin.elapsed());
            }
            times.sort();
            println!(
                "  {}: decode median {:?}, max {:?}",
                best.kind(),
                times[times.len() / 2],
                times[times.len() - 1]
            );
            let mut sw = super::super::codec::Decoder::software().unwrap();
            let mut times = Vec::new();
            for (data, _) in &frames {
                let begin = Instant::now();
                let _ = sw.decode(data).unwrap();
                times.push(begin.elapsed());
            }
            times.sort();
            println!(
                "  OpenH264: decode median {:?}, max {:?}",
                times[times.len() / 2],
                times[times.len() - 1]
            );
        }
    }
}
