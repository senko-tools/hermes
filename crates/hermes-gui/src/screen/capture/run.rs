//! The capture threads: Desktop Duplication on the GPU path, GDI and xcap on the CPU path,
//! one window on its own; and the encoder thread they hand pictures to (shared with Linux).

use super::*;

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn start_thread(
    _core: Core,
    _screen: &str,
    _quality: Quality,
    _stop: Arc<AtomicBool>,
    _keyframe: Arc<AtomicBool>,
    _tuning: Arc<Tuning>,
) -> Result<(), String> {
    Err("screen sharing is only available on Windows for now".into())
}

#[cfg(windows)]
pub(super) fn start_thread(
    core: Core,
    screen: &str,
    quality: Quality,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    tuning: Arc<Tuning>,
) -> Result<(), String> {
    if let Some(id) = screen.strip_prefix(WINDOW_PREFIX) {
        let id: u32 = id.parse().map_err(|_| "no such window".to_owned())?;
        return start_window_thread(core, id, quality, stop, keyframe, tuning);
    }
    // A monitor cannot move between threads: the capture thread finds it and reports back.
    let screen = screen.to_owned();
    let (found, result) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("hermes-screen-capture".into())
        .spawn(move || match pick_monitor(&screen) {
            Ok(monitor) => {
                let _ = found.send(Ok(()));
                run(&core, &monitor, quality, &stop, &keyframe, &tuning);
            }
            Err(err) => {
                let _ = found.send(Err(err));
            }
        })
        .map_err(|e| e.to_string())?;
    result
        .recv()
        .map_err(|_| "the capture thread stopped".to_owned())?
}

/// Shares one window, captured on its own (covered parts too): through Windows Graphics Capture
/// on the GPU path, like a screen; else (no WGC, no video support or no hardware encoder) with
/// xcap on the CPU path. A resized window restarts the encoder at its new size.
#[cfg(windows)]
pub(super) fn start_window_thread(
    core: Core,
    id: u32,
    quality: Quality,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    tuning: Arc<Tuning>,
) -> Result<(), String> {
    let (found, result) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("hermes-window-capture".into())
        .spawn(move || {
            crate::screen::background_priority();
            let window = xcap::Window::all()
                .ok()
                .and_then(|all| all.into_iter().find(|w| w.id().ok() == Some(id)));
            let Some(window) = window else {
                let _ = found.send(Err("that window is gone".to_owned()));
                return;
            };
            let _ = found.send(Ok(()));
            // xcap's id is the window handle, cut to 32 bits; handles fit in them, sign-extended.
            let hwnd = id as i32 as isize;
            let fallback = "using xcap and the software encoder";
            match crate::screen::wgc::WindowCapture::open(hwnd, quality.fps) {
                Ok(capture) if capture.video() => {
                    match run_hardware(&core, capture, quality, &stop, &keyframe, &tuning) {
                        Ok(()) => return,
                        Err(err) => {
                            tracing::warn!("window share: hardware path failed ({err}); {fallback}")
                        }
                    }
                }
                Ok(_) => tracing::warn!("window share: the GPU has no video support; {fallback}"),
                Err(err) => tracing::warn!(
                    "window share: Windows Graphics Capture unavailable ({err}); {fallback}"
                ),
            }
            run_window(&core, &window, quality, &stop, &keyframe);
        })
        .map_err(|e| e.to_string())?;
    result
        .recv()
        .map_err(|_| "the capture thread stopped".to_owned())?
}

/// The CPU path for one window: xcap (GDI) takes a picture each frame, OpenH264 encodes it.
#[cfg(windows)]
pub(super) fn run_window(
    core: &Core,
    window: &xcap::Window,
    quality: Quality,
    stop: &AtomicBool,
    keyframe: &Arc<AtomicBool>,
) {
    let stats = Arc::new(Stats::default());
    let (frames, encoder_frames) = std::sync::mpsc::sync_channel::<Arc<Frame>>(1);
    let spawned = {
        let core = core.clone();
        let keyframe = keyframe.clone();
        let stats = stats.clone();
        std::thread::Builder::new()
            .name("hermes-screen-encode".into())
            .spawn(move || encode_loop(&core, quality, &encoder_frames, &keyframe, &stats))
    };
    if let Err(err) = spawned {
        tracing::warn!("window share encoder thread: {err}");
        core.stop_screen_share();
        return;
    }
    let interval = Duration::from_millis(1000 / u64::from(quality.fps));
    let mut stats_since = Instant::now();
    while !stop.load(Ordering::Relaxed) && core.sharing_screen() {
        if core.share_watchers() == Some(0) {
            std::thread::sleep(IDLE_POLL);
            keyframe.store(true, Ordering::Relaxed);
            continue;
        }
        let begin = Instant::now();
        // Minimized, it has nothing to show: the last picture stays on the watchers' screens.
        if window.is_minimized().unwrap_or(false) {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        match window.capture_image() {
            Ok(image) => {
                let frame = scale(
                    Frame {
                        width: image.width(),
                        height: image.height(),
                        bgra: false,
                        pixels: image.into_raw(),
                    },
                    quality,
                );
                let size = (frame.width, frame.height);
                if stats_since.elapsed() >= STATS_EVERY {
                    let over = stats_since.elapsed();
                    log_stats(&stats, over, size, quality.fps, "window, OpenH264");
                    stats_since = Instant::now();
                }
                stats.captured.fetch_add(1, Ordering::Relaxed);
                stats
                    .capture_us
                    .fetch_add(micros(begin.elapsed()), Ordering::Relaxed);
                match frames.try_send(Arc::new(frame)) {
                    Ok(()) => {}
                    Err(std::sync::mpsc::TrySendError::Full(_)) => {
                        stats.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return,
                }
            }
            // Closed: the share ends.
            Err(err) => {
                tracing::info!("window share: the window is gone ({err})");
                core.end_screen_share(WINDOW_GONE);
                return;
            }
        }
        std::thread::sleep(interval.saturating_sub(begin.elapsed()));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn start_window_thread(
    _core: Core,
    _id: u32,
    _quality: Quality,
    _stop: Arc<AtomicBool>,
    _keyframe: Arc<AtomicBool>,
) -> Result<(), String> {
    Err("window sharing is only available on Windows for now".into())
}

/// The screen named `screen`, else the primary one, else the first.
#[cfg(windows)]
pub(super) fn pick_monitor(screen: &str) -> Result<xcap::Monitor, String> {
    let monitors = xcap::Monitor::all().map_err(|e| e.to_string())?;
    let named = monitors
        .iter()
        .position(|m| !screen.is_empty() && m.name().ok().as_deref() == Some(screen));
    let primary = monitors
        .iter()
        .position(|m| m.is_primary().unwrap_or(false));
    let index = named
        .or(primary)
        .or((!monitors.is_empty()).then_some(0))
        .ok_or("no screen found")?;
    monitors
        .into_iter()
        .nth(index)
        .ok_or_else(|| "no screen found".to_owned())
}

/// What the last [`STATS_EVERY`] of a share looked like (logged, to see where time goes).
#[cfg(any(windows, target_os = "linux"))]
#[derive(Default)]
pub(super) struct Stats {
    pub(super) captured: AtomicU32,
    /// Captured, but the encoder was still busy with the one before.
    pub(super) dropped: AtomicU32,
    pub(super) capture_us: AtomicU64,
    pub(super) sent: AtomicU32,
    pub(super) encode_us: AtomicU64,
    pub(super) bytes: AtomicU64,
    pub(super) keyframes: AtomicU32,
    /// Encoded, but the connection's queue was full (each one forces a keyframe).
    pub(super) refused: AtomicU32,
    /// Not encoded because my frames were still waiting on the link (no keyframe needed).
    pub(super) held: AtomicU32,
}

/// Where pictures come from: Desktop Duplication, or GDI if that is unavailable.
#[cfg(windows)]
#[allow(clippy::large_enum_variant)]
pub(super) enum Source {
    Dxgi(crate::screen::dxgi::Duplicator),
    Gdi,
}

/// The capture thread: the GPU path (capture, conversion and the GPU's own H.264 encoder) if
/// this machine has one, else (or if it fails) the CPU path.
#[cfg(windows)]
pub(super) fn run(
    core: &Core,
    monitor: &xcap::Monitor,
    quality: Quality,
    stop: &AtomicBool,
    keyframe: &Arc<AtomicBool>,
    tuning: &Tuning,
) {
    crate::screen::background_priority();
    let name = monitor.name().unwrap_or_default();
    let source = match crate::screen::dxgi::Duplicator::open(&name) {
        Ok(duplicator) if duplicator.video() => {
            let source = ScreenSource {
                duplicator,
                name: name.clone(),
            };
            match run_hardware(core, source, quality, stop, keyframe, tuning) {
                Ok(()) => return,
                Err(err) => {
                    tracing::warn!(
                        "screen share: hardware encoding unavailable ({err}); using the \
                         software encoder"
                    );
                    match crate::screen::dxgi::Duplicator::open(&name) {
                        Ok(duplicator) => Source::Dxgi(duplicator),
                        Err(_) => Source::Gdi,
                    }
                }
            }
        }
        Ok(duplicator) => Source::Dxgi(duplicator),
        Err(err) => {
            tracing::warn!("screen share: desktop duplication unavailable ({err}); using GDI");
            Source::Gdi
        }
    };
    run_software(core, monitor, quality, stop, keyframe, source);
}

/// Why a [`GpuSource`] has no picture.
#[cfg(windows)]
pub(super) enum ShotError {
    /// The capture stopped (a mode change, a lost device): open it again.
    Lost,
    /// What was shared is gone (a closed window): the share ends.
    Closed,
    Other(String),
}

/// Where the GPU path ([`run_hardware`]) gets its pictures: a screen through Desktop
/// Duplication, or one window through Windows Graphics Capture.
#[cfg(windows)]
pub(super) trait GpuSource {
    /// The device the pictures are on (converted and encoded there too).
    fn device(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11Device;
    /// The GPU the device is on.
    fn luid(&self) -> windows::Win32::Foundation::LUID;
    /// The next new picture, waiting at most `timeout_ms` for one; `None` if nothing changed.
    fn next_gpu(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<crate::screen::dxgi::GpuShot>, ShotError>;
    /// Opens the capture again after [`ShotError::Lost`].
    fn reopen(&mut self) -> Result<(), String>;
    /// The system name of the screen it takes; `None` for a window.
    fn screen(&self) -> Option<String>;
    /// What the stats call it, before "GPU, <encoder>".
    fn kind(&self) -> &'static str;
}

/// How long a capture that was lost may fail to open before the share takes another way.
#[cfg(windows)]
const REOPEN_FOR: Duration = Duration::from_secs(10);
/// How long a shared screen may be missing: a dock or a mode change takes it away for a moment.
#[cfg(windows)]
const SCREEN_GONE_AFTER: Duration = Duration::from_secs(5);

/// What became of a lost capture.
#[cfg(windows)]
#[derive(Debug, PartialEq)]
pub(super) enum Reopened {
    Yes,
    /// The share is over: stopped, or its screen is gone.
    Ended,
    /// It does not come back this way.
    Failed(String),
}

/// What the wait in [`open_again`] can see and do; tests make it up.
#[cfg(windows)]
pub(super) trait Surroundings {
    /// The share still runs.
    fn sharing(&self) -> bool;
    /// The screen is still connected.
    fn screen_there(&self) -> bool;
    /// Windows shows its own desktop: an admin prompt, the lock screen. Nothing can be captured.
    fn secure(&self) -> bool;
    /// Waits a moment, and says how long.
    fn wait(&self) -> Duration;
}

/// Opens a lost capture again: at once if possible, after an admin prompt or a locked screen for as
/// long as those last. `Ended` once the screen is gone.
#[cfg(windows)]
pub(super) fn open_again(
    around: &impl Surroundings,
    mut open: impl FnMut() -> Result<(), String>,
) -> Reopened {
    let (mut failing, mut missing) = (Duration::ZERO, Duration::ZERO);
    loop {
        let waited = around.wait();
        if !around.sharing() {
            return Reopened::Ended;
        }
        let err = match open() {
            Ok(()) => return Reopened::Yes,
            Err(err) => err,
        };
        if around.screen_there() {
            missing = Duration::ZERO;
        } else {
            missing += waited;
            if missing >= SCREEN_GONE_AFTER {
                return Reopened::Ended;
            }
            continue;
        }
        if around.secure() {
            failing = Duration::ZERO;
        } else {
            failing += waited;
            if failing >= REOPEN_FOR {
                return Reopened::Failed(err);
            }
        }
    }
}

/// The real surroundings of a share of the screen with this name (or of a window).
#[cfg(windows)]
struct Desktop<'a> {
    core: &'a Core,
    stop: &'a AtomicBool,
    screen: Option<String>,
}

#[cfg(windows)]
impl Surroundings for Desktop<'_> {
    fn sharing(&self) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.core.sharing_screen()
    }

    fn screen_there(&self) -> bool {
        self.screen.as_deref().is_none_or(screen_connected)
    }

    #[allow(unsafe_code)]
    fn secure(&self) -> bool {
        use windows::Win32::System::StationsAndDesktops::{
            CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, OpenInputDesktop,
        };
        // SAFETY: plain calls; the handle is closed. It can't be opened while Windows' own
        // desktop takes the input.
        unsafe {
            match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
                Ok(desktop) => {
                    let _ = CloseDesktop(desktop);
                    false
                }
                Err(_) => true,
            }
        }
    }

    fn wait(&self) -> Duration {
        let wait = Duration::from_millis(250);
        std::thread::sleep(wait);
        wait
    }
}

/// Whether the screen with this name is connected. One without a name is taken to be.
#[cfg(windows)]
fn screen_connected(name: &str) -> bool {
    name.is_empty()
        || xcap::Monitor::all()
            .is_ok_and(|all| all.iter().any(|m| m.name().ok().as_deref() == Some(name)))
}

/// What the sharer is told when the shared screen is gone.
#[cfg(windows)]
const SCREEN_GONE: &str = "The screen you shared was disconnected, so the share ended";
#[cfg(windows)]
const WINDOW_GONE: &str = "The window you shared was closed, so the share ended";

/// A screen through Desktop Duplication.
#[cfg(windows)]
pub(super) struct ScreenSource {
    duplicator: crate::screen::dxgi::Duplicator,
    /// The screen's system name, to duplicate it again.
    name: String,
}

#[cfg(windows)]
impl GpuSource for ScreenSource {
    fn device(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11Device {
        self.duplicator.device()
    }

    fn luid(&self) -> windows::Win32::Foundation::LUID {
        self.duplicator.luid()
    }

    fn next_gpu(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<crate::screen::dxgi::GpuShot>, ShotError> {
        use crate::screen::dxgi::Error;
        self.duplicator
            .next_gpu(timeout_ms)
            .map_err(|err| match err {
                Error::Lost => ShotError::Lost,
                Error::Other(err) => ShotError::Other(err),
            })
    }

    fn reopen(&mut self) -> Result<(), String> {
        self.duplicator = crate::screen::dxgi::Duplicator::open(&self.name)?;
        Ok(())
    }

    fn screen(&self) -> Option<String> {
        Some(self.name.clone())
    }

    fn kind(&self) -> &'static str {
        ""
    }
}

#[cfg(windows)]
impl GpuSource for crate::screen::wgc::WindowCapture {
    fn device(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11Device {
        crate::screen::wgc::WindowCapture::device(self)
    }

    fn luid(&self) -> windows::Win32::Foundation::LUID {
        crate::screen::wgc::WindowCapture::luid(self)
    }

    fn next_gpu(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<crate::screen::dxgi::GpuShot>, ShotError> {
        use crate::screen::wgc::Error;
        crate::screen::wgc::WindowCapture::next_gpu(self, timeout_ms).map_err(|err| match err {
            Error::Lost => ShotError::Lost,
            Error::Closed => ShotError::Closed,
            Error::Other(err) => ShotError::Other(err),
        })
    }

    fn reopen(&mut self) -> Result<(), String> {
        *self = self.open_again()?;
        Ok(())
    }

    fn screen(&self) -> Option<String> {
        None
    }

    fn kind(&self) -> &'static str {
        "window, "
    }
}

/// The GPU path: Desktop Duplication hands over a picture at most at the target frame rate
/// (only when the screen changed, or the last one again when a keyframe is due), the video
/// processor scales and converts it to NV12, and the GPU's encoder encodes it; the picture
/// never leaves the GPU. One thread suffices: the CPU only coordinates.
///
/// The frame rate, size and bitrate follow the preference ([`target`]); falling behind (frames
/// the connection refuses, watchers losing frames, encoding slower than the frame rate) steps
/// them down the preference's way ([`Adapt`]), keeping up steps them back up.
///
/// The same for one window: Windows Graphics Capture in place of Desktop Duplication.
///
/// `Err` when the encoder cannot be set up or fails; the caller then uses the CPU path.
#[cfg(windows)]
pub(super) fn run_hardware(
    core: &Core,
    mut source: impl GpuSource,
    quality: Quality,
    stop: &AtomicBool,
    keyframe: &AtomicBool,
    tuning: &Tuning,
) -> Result<(), String> {
    use super::estimate::{ESTIMATE_FLOOR, ESTIMATE_LOW_FOR, ESTIMATE_SETTLE, Estimate, Verdict};
    use crate::screen::gpu_convert::{GpuConvert, Nv12};
    use crate::screen::mf_encode::{FrameKind, MfEncoder};
    use hermes_client_core::proto::voice::{VideoCodec, VideoSource};
    use hermes_client_core::voice::ScreenFrame;

    /// Keyframe requests within this window beyond the first mean watchers are losing frames.
    const REQUESTS_WINDOW: Duration = Duration::from_secs(3);
    /// Frames in a row encoded slower than the frame rate before the share steps down.
    const SLOW_FRAMES: u32 = 15;

    let stats = Stats::default();
    let started = Instant::now();
    let mut preference = Preference::from_u8(tuning.preference.load(Ordering::Relaxed));
    let mut adapt = Adapt::new(started);
    let mut current: Option<Target> = None;
    let mut convert: Option<GpuConvert> = None;
    let mut encoder: Option<MfEncoder> = None;
    let mut last: Option<Nv12> = None;
    let mut last_sent = Instant::now();
    let mut last_keyframe: Option<Instant> = None;
    // A frame was refused: nothing the watchers could decode goes out until a keyframe.
    let mut resync = false;
    let mut idle = false;
    let mut next = Instant::now();
    let mut stats_since = Instant::now();
    let mut seen_requests = tuning.requests.load(Ordering::Relaxed);
    let mut requests: std::collections::VecDeque<Instant> = std::collections::VecDeque::new();
    let mut slow_frames = 0u32;
    let mut estimate: Option<Estimate> = None;
    // The captured picture's size, for what the next level up would need.
    let mut input_size: Option<(u32, u32)> = None;
    // Since when the estimate has been too low for this size (a dip alone does not count).
    let mut low_since: Option<Instant> = None;
    // What this share said it can send; HEVC is dropped if its encoder fails.
    let mut caps = crate::screen::share_caps();
    // When the full layer's encoder last marked a long-term reference frame.
    let mut reference_at: Option<Instant> = None;
    let mut low = LowLayer::new();
    // The newest captured picture (the source's own copy, kept up to date by it), its size and
    // the full layer's size: a low layer that starts on a still screen begins from it.
    let mut last_shot: Option<LastShot> = None;
    while !stop.load(Ordering::Relaxed) && core.sharing_screen() {
        if core.share_watchers() == Some(0) {
            if !idle {
                tracing::info!("screen share: nobody is watching, capture paused");
                idle = true;
            }
            std::thread::sleep(IDLE_POLL);
            continue;
        }
        if idle {
            tracing::info!("screen share: someone is watching, capture resumed");
            idle = false;
            keyframe.store(true, Ordering::Relaxed);
            stats_since = Instant::now();
        }
        let chosen = Preference::from_u8(tuning.preference.load(Ordering::Relaxed));
        if chosen != preference {
            tracing::info!("screen share: preferring {}", chosen.label());
            preference = chosen;
            adapt = Adapt::new(Instant::now());
        }

        // At most the target's frames a second: wait for this one's turn, then take the newest
        // picture (Desktop Duplication keeps only the latest).
        let interval = Duration::from_secs(1) / current.map_or(quality.fps, |t| t.fps).max(1);
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
        next += interval;
        if next < Instant::now() {
            next = Instant::now();
        }

        let begin = Instant::now();
        let wait_ms = u32::try_from(interval.as_millis()).unwrap_or(100).max(1);
        let shot = match source.next_gpu(wait_ms) {
            Ok(shot) => shot,
            Err(ShotError::Lost) => {
                // A mode change, the secure desktop or a lost device: start over (the size may
                // have changed; a new device needs a new encoder).
                let around = Desktop {
                    core,
                    stop,
                    screen: source.screen(),
                };
                match open_again(&around, || source.reopen()) {
                    Reopened::Yes => {}
                    Reopened::Ended => {
                        core.end_screen_share(SCREEN_GONE);
                        return Ok(());
                    }
                    Reopened::Failed(err) => return Err(err),
                }
                convert = None;
                encoder = None;
                last = None;
                last_shot = None;
                low = LowLayer::new();
                keyframe.store(true, Ordering::Relaxed);
                continue;
            }
            // Closed: the share ends.
            Err(ShotError::Closed) => {
                tracing::info!("window share: the window is gone");
                core.end_screen_share(WINDOW_GONE);
                return Ok(());
            }
            Err(ShotError::Other(err)) => return Err(err),
        };
        let demand = core.share_demand();
        // The codec the server wants the full layer in, if this computer can make it.
        let codec = if caps.encodes.contains(&demand.codec) {
            demand.codec
        } else {
            VideoCodec::H264
        };
        let low_due = caps.low_layer && demand.wants_low() && low.due(Instant::now());
        let picture = match shot {
            Some(shot) => {
                let input = (shot.width, shot.height);
                input_size = Some(input);
                let want = target(quality, preference, adapt.level(), input);
                last_shot = Some((shot.texture.clone(), input, want.size));
                if low_due && let Err(err) = low.picture(&source, &shot.texture, input, want.size) {
                    // The full layer goes on alone.
                    tracing::warn!("screen share: no low layer ({err})");
                    low = LowLayer::new();
                    caps.low_layer = false;
                    core.set_share_caps(caps.clone());
                }
                if convert
                    .as_ref()
                    .is_none_or(|c| (c.input_size(), c.output_size()) != (input, want.size))
                {
                    convert = Some(GpuConvert::new(
                        source.device(),
                        input,
                        want.size,
                        want.fps,
                    )?);
                }
                let same = |t: Target| (t.fps, t.size) == (want.fps, want.size);
                let other_codec = encoder.as_ref().is_some_and(|e| e.codec != codec);
                if encoder.is_none() || !current.is_some_and(same) || other_codec {
                    // What the link carried so far still holds for the new size. The estimate
                    // may go up to what the full size needs, so it can tell when a step back
                    // up fits; the encoder gets no more than this size needs.
                    let top = target(quality, preference, 0, input).bitrate;
                    let estimate = estimate
                        .get_or_insert_with(|| Estimate::new(want.bitrate, ESTIMATE_FLOOR, top));
                    estimate.set_ceiling(top);
                    let start = low.leave(estimate.bitrate()).min(want.bitrate);
                    let created = match MfEncoder::new(
                        source.device(),
                        source.luid(),
                        want.size,
                        want.fps,
                        start,
                        codec,
                    ) {
                        Ok(created) => created,
                        Err(err) if !codec.is_h264() => {
                            // The server is told: the full layer goes on in H.264.
                            tracing::warn!("screen share: no {} encoder ({err})", codec.label());
                            caps.encodes.clear();
                            core.set_share_caps(caps.clone());
                            MfEncoder::new(
                                source.device(),
                                source.luid(),
                                want.size,
                                want.fps,
                                start,
                                VideoCodec::H264,
                            )?
                        }
                        Err(err) => return Err(err),
                    };
                    reference_at = None;
                    tracing::info!(
                        "screen share: {}x{} at {} fps, {} kbit/s (up to {}), with {}",
                        want.size.0,
                        want.size.1,
                        want.fps,
                        start / 1000,
                        want.bitrate / 1000,
                        created.name
                    );
                    tracing::info!("screen share encoder: {}", created.settings());
                    encoder = Some(created);
                    keyframe.store(true, Ordering::Relaxed);
                } else if current.is_some_and(|t| t.bitrate != want.bitrate)
                    && let Some(encoder) = &encoder
                    && let Some(estimate) = estimate.as_mut()
                {
                    estimate.set_ceiling(target(quality, preference, 0, input).bitrate);
                    encoder.set_bitrate(low.leave(estimate.bitrate()).min(want.bitrate));
                }
                current = Some(want);
                let Some(convert) = convert.as_mut() else {
                    continue;
                };
                let nv12 = convert.convert(&shot.texture)?;
                stats.captured.fetch_add(1, Ordering::Relaxed);
                stats
                    .capture_us
                    .fetch_add(micros(begin.elapsed()), Ordering::Relaxed);
                last = Some(nv12.clone());
                Some(nv12)
            }
            // An unchanged screen sends nothing, except the last picture again when a keyframe
            // is due (someone started watching, or after a refused frame) or now and then.
            None if keyframe.load(Ordering::Relaxed)
                || tuning.recovery.load(Ordering::Relaxed)
                || last_sent.elapsed() >= REPEAT_EVERY
                || (resync && last_keyframe.is_none_or(|t| t.elapsed() >= RESYNC_GAP)) =>
            {
                last.clone()
            }
            None => None,
        };
        // Nobody watches the full layer (everyone is on the low one): it is not encoded.
        let picture = picture.filter(|_| demand.wants_high());
        let mut behind = false;
        // My frames still wait on the link: another one would only queue behind them. Not
        // encoding it keeps the picture decodable; a keyframe that is due waits too.
        let net = core.share_send_stats();
        let link_behind = net.as_ref().is_some_and(|n| n.behind(interval));
        if let Some(picture) = picture
            && let Some(encoder) = encoder.as_mut()
        {
            let requested = keyframe.load(Ordering::Relaxed);
            let recovery_wanted = tuning.recovery.load(Ordering::Relaxed);
            let first = last_keyframe.is_none();
            let resync_due = resync && last_keyframe.is_none_or(|t| t.elapsed() >= RESYNC_GAP);
            // A recovery frame needs a long-term reference to refer to.
            let can_recover = encoder.long_term && reference_at.is_some();
            let key = requested || first || resync_due || (recovery_wanted && !can_recover);
            if link_behind {
                stats.held.fetch_add(1, Ordering::Relaxed);
            } else if resync && !key {
                stats.dropped.fetch_add(1, Ordering::Relaxed);
            } else {
                keyframe.store(false, Ordering::Relaxed);
                tuning.recovery.store(false, Ordering::Relaxed);
                let recovery = recovery_wanted && !key;
                let kind = FrameKind {
                    keyframe: key,
                    recovery,
                    reference: key
                        || (!recovery
                            && reference_at.is_none_or(|t| t.elapsed() >= REFERENCE_EVERY)),
                };
                let encode_begin = Instant::now();
                let encoded = encoder.encode(&picture, kind)?;
                let took = encode_begin.elapsed();
                stats.encode_us.fetch_add(micros(took), Ordering::Relaxed);
                // The GPU cannot keep up with this frame rate and size.
                slow_frames = if took > interval { slow_frames + 1 } else { 0 };
                if slow_frames >= SLOW_FRAMES {
                    slow_frames = 0;
                    behind = true;
                }
                last_sent = Instant::now();
                for out in encoded {
                    stats.sent.fetch_add(1, Ordering::Relaxed);
                    stats
                        .bytes
                        .fetch_add(out.data.len() as u64, Ordering::Relaxed);
                    if out.keyframe {
                        stats.keyframes.fetch_add(1, Ordering::Relaxed);
                        last_keyframe = Some(Instant::now());
                        resync = false;
                    }
                    if out.reference {
                        reference_at = Some(Instant::now());
                    } else if out.keyframe {
                        reference_at = None;
                    }
                    let sent = core.send_screen_frame(ScreenFrame {
                        source: VideoSource::Screen,
                        keyframe: out.keyframe,
                        reference: out.reference,
                        recovery: out.recovery,
                        low: false,
                        codec: encoder.codec,
                        width: u16::try_from(picture.width).unwrap_or(u16::MAX),
                        height: u16::try_from(picture.height).unwrap_or(u16::MAX),
                        timestamp: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
                        data: out.data,
                    });
                    if !sent {
                        // My connection is behind.
                        stats.refused.fetch_add(1, Ordering::Relaxed);
                        resync = true;
                        behind = true;
                    }
                }
            }
        }
        // The low layer, at its own pace (only while someone watches it).
        if caps.low_layer {
            if demand.wants_low() {
                if low_due
                    && !low.has_picture()
                    && let Some((texture, input, full)) = &last_shot
                    && let Err(err) = low.picture(&source, texture, *input, *full)
                {
                    tracing::warn!("screen share: no low layer ({err})");
                }
                if !link_behind && let Err(err) = low.encode(core, tuning, started, low_due, &stats)
                {
                    tracing::warn!("screen share: no low layer ({err})");
                    low = LowLayer::new();
                    caps.low_layer = false;
                    core.set_share_caps(caps.clone());
                }
            } else {
                low.unwanted(Instant::now());
            }
        }
        // Watchers losing frames: the server asks for keyframes again and again. A server that
        // knows layers moves such watchers to the low layer instead; then only this share's
        // own link (the estimate) steps it down.
        let now = Instant::now();
        let layered_server = demand.low.is_some();
        let total = tuning.requests.load(Ordering::Relaxed);
        for _ in seen_requests..total {
            requests.push_back(now);
        }
        seen_requests = total;
        while requests
            .front()
            .is_some_and(|t| now.duration_since(*t) > REQUESTS_WINDOW)
        {
            requests.pop_front();
        }
        if requests.len() > 2 {
            requests.clear();
            behind |= !layered_server;
        }
        // The bitrate follows what the link carries; far below what this size and frame rate
        // need, the share steps down the preference's way instead of blurring.
        let mut roomy = true;
        if let (Some(estimate), Some(net)) = (estimate.as_mut(), net.as_ref()) {
            if let Verdict::Down(bitrate) | Verdict::Up(bitrate) =
                estimate.update(now, net, link_behind)
            {
                low.set_link(bitrate);
                if let Some(encoder) = &encoder {
                    let bitrate = low.leave(bitrate);
                    encoder.set_bitrate(current.map_or(bitrate, |t| bitrate.min(t.bitrate)));
                }
            }
            // After a step the estimate gets time to climb to the new size's bitrate.
            if let Some(target) = current
                && adapt.since_change(now) >= ESTIMATE_SETTLE
            {
                if u64::from(estimate.bitrate()) * 100 < u64::from(target.bitrate) * 45 {
                    let since = *low_since.get_or_insert(now);
                    behind |= now.saturating_duration_since(since) >= ESTIMATE_LOW_FOR;
                } else {
                    low_since = None;
                }
            }
            if let Some(target) = current {
                // Up a level only with most of that level's bitrate in hand already, or it
                // would fall straight back.
                let up = match (adapt.level(), input_size) {
                    (level @ 1.., Some(input)) => {
                        super::target(quality, preference, level - 1, input).bitrate
                    }
                    _ => target.bitrate,
                };
                roomy = u64::from(estimate.bitrate()) * 10 >= u64::from(target.bitrate) * 9
                    && u64::from(estimate.bitrate()) * 10 >= u64::from(up) * 6;
            }
        }
        let changed = if behind {
            adapt.behind(now)
        } else if roomy {
            adapt.keeping_up(now)
        } else {
            false
        };
        if changed {
            tracing::info!(
                "screen share: {} (level {} of {}, preferring {})",
                if behind {
                    "falling behind, stepping down"
                } else {
                    "keeping up, stepping back up"
                },
                adapt.level(),
                Adapt::LEVELS - 1,
                preference.label()
            );
        }
        if stats_since.elapsed() >= STATS_EVERY {
            let size = last.as_ref().map_or((0, 0), |p| (p.width, p.height));
            let what = encoder
                .as_ref()
                .map_or(format!("{}hardware", source.kind()), |e| {
                    format!("{}GPU, {}{}", source.kind(), e.name, low.describe())
                });
            let fps = current.map_or(quality.fps, |t| t.fps);
            log_stats(&stats, stats_since.elapsed(), size, fps, &what);
            stats_since = Instant::now();
        }
    }
    Ok(())
}

/// The newest captured picture, its size and the full layer's size.
#[cfg(windows)]
type LastShot = (
    windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    (u32, u32),
    (u32, u32),
);

/// A frame of the full layer becomes the encoder's new long-term reference this often (and
/// every keyframe does): recovery frames refer to it, so a newer one keeps them small; a
/// watcher that missed the newest needs a keyframe instead.
#[cfg(windows)]
const REFERENCE_EVERY: Duration = Duration::from_secs(2);

/// The low layer's frame rate, largest size and bits per pixel per frame (less than the full
/// layer's 0.1: it shows small, and goes to the links that could not take the full one).
#[cfg(windows)]
const LOW_FPS: u32 = 30;
#[cfg(windows)]
const LOW_SIZE: (u32, u32) = (1280, 720);
#[cfg(windows)]
const LOW_SMALLER: (u32, u32) = (854, 480);
#[cfg(windows)]
const LOW_BITS_PER_PIXEL: f64 = 0.05;
/// Unwatched this long, the low layer's encoder is closed.
#[cfg(windows)]
const LOW_IDLE: Duration = Duration::from_secs(10);

/// The share's low layer: a second, small H.264 stream from the same captured pictures, for
/// small tiles and watchers whose link cannot take the full one. Made only while someone
/// watches it.
#[cfg(windows)]
struct LowLayer {
    convert: Option<crate::screen::gpu_convert::GpuConvert>,
    encoder: Option<crate::screen::mf_encode::MfEncoder>,
    last: Option<crate::screen::gpu_convert::Nv12>,
    /// A new picture waits to be encoded.
    fresh: bool,
    next: Instant,
    last_sent: Instant,
    last_keyframe: Option<Instant>,
    reference_at: Option<Instant>,
    /// A frame was refused: the next one must be a keyframe.
    resync: bool,
    unwanted_since: Option<Instant>,
    /// Its bitrate, and what the link carries (the estimate).
    bitrate: u32,
    link: Option<u32>,
}

#[cfg(windows)]
impl LowLayer {
    fn new() -> Self {
        LowLayer {
            convert: None,
            encoder: None,
            last: None,
            fresh: false,
            next: Instant::now(),
            last_sent: Instant::now(),
            last_keyframe: None,
            reference_at: None,
            resync: false,
            unwanted_since: None,
            bitrate: 0,
            link: None,
        }
    }

    /// It has a picture to encode (else it waits for one).
    fn has_picture(&self) -> bool {
        self.last.is_some()
    }

    /// A low layer frame is due.
    fn due(&self, now: Instant) -> bool {
        now >= self.next
    }

    /// What the link carries now (the estimate): the low layer takes at most a third of it.
    fn set_link(&mut self, bitrate: u32) {
        self.link = Some(bitrate);
        let target = self.target_bitrate();
        if let Some(encoder) = &self.encoder
            && target != self.bitrate
        {
            encoder.set_bitrate(target);
            self.bitrate = target;
        }
    }

    fn target_bitrate(&self) -> u32 {
        let size = self.last.as_ref().map_or(LOW_SIZE, |p| (p.width, p.height));
        let full = (f64::from(size.0) * f64::from(size.1) * f64::from(LOW_FPS) * LOW_BITS_PER_PIXEL)
            .clamp(300_000.0, 3_000_000.0) as u32;
        self.link
            .map_or(full, |link| full.min(link / 3).max(200_000))
    }

    /// What is left of `link` for the full layer while this one runs.
    fn leave(&self, link: u32) -> u32 {
        if self.encoder.is_some() {
            link.saturating_sub(self.bitrate).max(link / 2)
        } else {
            link
        }
    }

    /// The low layer's size for a captured `input` whose full layer is `full`.
    fn size(input: (u32, u32), full: (u32, u32)) -> (u32, u32) {
        let bound = if full.1 <= LOW_SIZE.1 {
            LOW_SMALLER
        } else {
            LOW_SIZE
        };
        let scale = (f64::from(bound.0) / f64::from(input.0.max(1)))
            .min(f64::from(bound.1) / f64::from(input.1.max(1)))
            .min(1.0);
        let even = |n: f64| ((n as u32) & !1).max(2);
        (
            even(f64::from(input.0) * scale),
            even(f64::from(input.1) * scale),
        )
    }

    /// Scales a newly captured picture for the low layer (and sets up its encoder).
    fn picture(
        &mut self,
        source: &impl GpuSource,
        texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        input: (u32, u32),
        full: (u32, u32),
    ) -> Result<(), String> {
        use crate::screen::gpu_convert::GpuConvert;
        use crate::screen::mf_encode::MfEncoder;
        use hermes_client_core::proto::voice::VideoCodec;
        let size = Self::size(input, full);
        if self
            .convert
            .as_ref()
            .is_none_or(|c| (c.input_size(), c.output_size()) != (input, size))
        {
            self.convert = Some(GpuConvert::new(source.device(), input, size, LOW_FPS)?);
        }
        let encoder_size = self.last.as_ref().map(|p| (p.width, p.height));
        let convert = self.convert.as_mut().ok_or("no converter")?;
        let nv12 = convert.convert(texture)?;
        if self.encoder.is_none() || encoder_size != Some(size) {
            self.last = Some(nv12.clone());
            self.bitrate = self.target_bitrate();
            let encoder = MfEncoder::new(
                source.device(),
                source.luid(),
                size,
                LOW_FPS,
                self.bitrate,
                VideoCodec::H264,
            )?;
            tracing::info!(
                "screen share low layer: {}x{} at {LOW_FPS} fps, {} kbit/s, with {}",
                size.0,
                size.1,
                self.bitrate / 1000,
                encoder.name
            );
            self.encoder = Some(encoder);
            self.last_keyframe = None;
            self.reference_at = None;
        }
        self.last = Some(nv12);
        self.fresh = true;
        Ok(())
    }

    /// Encodes and sends the low layer's next frame if one is due: a new picture, or the last
    /// one again for a keyframe or recovery frame the server asked for, or now and then on a
    /// still screen.
    fn encode(
        &mut self,
        core: &Core,
        tuning: &Tuning,
        started: Instant,
        due: bool,
        stats: &Stats,
    ) -> Result<(), String> {
        use crate::screen::mf_encode::FrameKind;
        use hermes_client_core::proto::voice::{VideoCodec, VideoSource};
        use hermes_client_core::voice::ScreenFrame;
        self.unwanted_since = None;
        let now = Instant::now();
        let requested = tuning.low_keyframe.load(Ordering::Relaxed);
        let recovery_wanted = tuning.low_recovery.load(Ordering::Relaxed);
        let (Some(encoder), Some(picture)) = (self.encoder.as_mut(), self.last.as_ref()) else {
            return Ok(());
        };
        let repeat = self.last_sent.elapsed() >= REPEAT_EVERY;
        if !(due && (self.fresh || requested || recovery_wanted || repeat)) {
            return Ok(());
        }
        self.next = now + Duration::from_secs(1) / LOW_FPS;
        let first = self.last_keyframe.is_none();
        let resync_due =
            self.resync && self.last_keyframe.is_none_or(|t| t.elapsed() >= RESYNC_GAP);
        let can_recover = encoder.long_term && self.reference_at.is_some();
        let key = requested || first || resync_due || (recovery_wanted && !can_recover);
        if self.resync && !key {
            return Ok(());
        }
        tuning.low_keyframe.store(false, Ordering::Relaxed);
        tuning.low_recovery.store(false, Ordering::Relaxed);
        self.fresh = false;
        let recovery = recovery_wanted && !key;
        let kind = FrameKind {
            keyframe: key,
            recovery,
            reference: key
                || (!recovery
                    && self
                        .reference_at
                        .is_none_or(|t| t.elapsed() >= REFERENCE_EVERY)),
        };
        self.last_sent = now;
        for out in encoder.encode(picture, kind)? {
            stats
                .bytes
                .fetch_add(out.data.len() as u64, Ordering::Relaxed);
            if out.keyframe {
                self.last_keyframe = Some(Instant::now());
                self.resync = false;
            }
            if out.reference {
                self.reference_at = Some(Instant::now());
            } else if out.keyframe {
                self.reference_at = None;
            }
            let sent = core.send_screen_frame(ScreenFrame {
                source: VideoSource::Screen,
                keyframe: out.keyframe,
                reference: out.reference,
                recovery: out.recovery,
                low: true,
                codec: VideoCodec::H264,
                width: u16::try_from(picture.width).unwrap_or(u16::MAX),
                height: u16::try_from(picture.height).unwrap_or(u16::MAX),
                timestamp: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
                data: out.data,
            });
            if !sent {
                stats.refused.fetch_add(1, Ordering::Relaxed);
                self.resync = true;
            }
        }
        Ok(())
    }

    /// Nobody watches the low layer: its encoder closes after a while.
    fn unwanted(&mut self, now: Instant) {
        let since = *self.unwanted_since.get_or_insert(now);
        if self.encoder.is_some() && now.duration_since(since) >= LOW_IDLE {
            tracing::info!("screen share low layer: nobody watches it, stopped");
            *self = LowLayer::new();
        }
    }

    /// For the log line: the low layer's size, if it runs.
    fn describe(&self) -> String {
        match (&self.encoder, &self.last) {
            (Some(_), Some(p)) => format!(", low layer {}x{}", p.width, p.height),
            _ => String::new(),
        }
    }
}

/// The CPU path: takes a picture `quality.fps` times a second (only when the screen changed,
/// or the last one again when a keyframe is due), scales it and hands it to the encoder
/// thread, which works in parallel. A picture the encoder has no time for is dropped.
#[cfg(windows)]
pub(super) fn run_software(
    core: &Core,
    monitor: &xcap::Monitor,
    quality: Quality,
    stop: &AtomicBool,
    keyframe: &Arc<AtomicBool>,
    mut source: Source,
) {
    let name = monitor.name().unwrap_or_default();
    let stats = Arc::new(Stats::default());
    let (frames, encoder_frames) = std::sync::mpsc::sync_channel::<Arc<Frame>>(1);
    let spawned = {
        let core = core.clone();
        let keyframe = keyframe.clone();
        let stats = stats.clone();
        std::thread::Builder::new()
            .name("hermes-screen-encode".into())
            .spawn(move || encode_loop(&core, quality, &encoder_frames, &keyframe, &stats))
    };
    if let Err(err) = spawned {
        tracing::warn!("screen share encoder thread: {err}");
        core.stop_screen_share();
        return;
    }

    let interval = Duration::from_millis(1000 / u64::from(quality.fps));
    let mut last: Option<Arc<Frame>> = None;
    let mut last_sent = Instant::now();
    let mut stats_since = Instant::now();
    let mut idle = false;
    let mut gone_since: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) && core.sharing_screen() {
        // Nobody watches: frames would go nowhere, so nothing is captured or encoded. The
        // duplication stays open, so the first watcher gets a picture (a keyframe) at once.
        if core.share_watchers() == Some(0) {
            if !idle {
                tracing::info!("screen share: nobody is watching, capture paused");
                idle = true;
            }
            std::thread::sleep(IDLE_POLL);
            continue;
        }
        if idle {
            tracing::info!("screen share: someone is watching, capture resumed");
            idle = false;
            keyframe.store(true, Ordering::Relaxed);
            stats_since = Instant::now();
            // `last` stays: if the screen did not change meanwhile, Desktop Duplication has no
            // new picture, and the keyframe repeats the last one.
        }
        let begin = Instant::now();
        let shot = match &mut source {
            Source::Dxgi(duplicator) => {
                // Waits until the next frame is due for the screen to change.
                let wait = u32::try_from(interval.as_millis()).unwrap_or(100);
                match duplicator.next(wait) {
                    Ok(shot) => shot,
                    Err(crate::screen::dxgi::Error::Lost) => {
                        // A mode change or the secure desktop: start over.
                        let around = Desktop {
                            core,
                            stop,
                            screen: Some(name.clone()),
                        };
                        let opened = open_again(&around, || {
                            *duplicator = crate::screen::dxgi::Duplicator::open(&name)?;
                            Ok(())
                        });
                        match opened {
                            Reopened::Yes => {}
                            Reopened::Ended => {
                                core.end_screen_share(SCREEN_GONE);
                                return;
                            }
                            Reopened::Failed(err) => {
                                tracing::warn!("screen share: duplication lost ({err}); using GDI");
                                source = Source::Gdi;
                            }
                        }
                        continue;
                    }
                    Err(crate::screen::dxgi::Error::Other(err)) => {
                        tracing::warn!("screen share: duplication failed ({err}); using GDI");
                        source = Source::Gdi;
                        continue;
                    }
                }
            }
            Source::Gdi => match monitor.capture_image() {
                Ok(image) => Some(Frame {
                    width: image.width(),
                    height: image.height(),
                    bgra: false,
                    pixels: image.into_raw(),
                }),
                Err(err) => {
                    tracing::warn!("screen capture: {err}");
                    std::thread::sleep(Duration::from_millis(500));
                    if screen_connected(&name) {
                        gone_since = None;
                    } else if gone_since.get_or_insert_with(Instant::now).elapsed()
                        >= SCREEN_GONE_AFTER
                    {
                        core.end_screen_share(SCREEN_GONE);
                        return;
                    }
                    None
                }
            },
        };
        let frame = match shot {
            Some(shot) => {
                let frame = Arc::new(scale(shot, quality));
                stats.captured.fetch_add(1, Ordering::Relaxed);
                stats
                    .capture_us
                    .fetch_add(micros(begin.elapsed()), Ordering::Relaxed);
                last = Some(frame.clone());
                Some(frame)
            }
            // An unchanged screen sends nothing, except the last picture again when a keyframe
            // is wanted (someone started watching) or now and then.
            None if keyframe.load(Ordering::Relaxed) || last_sent.elapsed() >= REPEAT_EVERY => {
                last.clone()
            }
            None => None,
        };
        if let Some(frame) = frame {
            match frames.try_send(frame) {
                Ok(()) => last_sent = Instant::now(),
                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                    stats.dropped.fetch_add(1, Ordering::Relaxed);
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return,
            }
        }
        if stats_since.elapsed() >= STATS_EVERY {
            let what = if matches!(source, Source::Dxgi(_)) {
                "desktop duplication, OpenH264"
            } else {
                "GDI, OpenH264"
            };
            let size = last.as_deref().map_or((0, 0), |f| (f.width, f.height));
            log_stats(&stats, stats_since.elapsed(), size, quality.fps, what);
            stats_since = Instant::now();
        }
        std::thread::sleep(interval.saturating_sub(begin.elapsed()));
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

/// Scales a picture down to the quality's size (BGRA or RGBA alike).
#[cfg(any(windows, target_os = "linux"))]
pub(super) fn scale(frame: Frame, quality: Quality) -> Frame {
    let (w, h) = fit(frame.width, frame.height, quality);
    if (frame.width, frame.height) == (w, h) {
        return frame;
    }
    Frame {
        width: w,
        height: h,
        bgra: frame.bgra,
        pixels: crate::screen::scale::down(&frame.pixels, frame.width, frame.height, w, h),
    }
}

/// Every how many frames one is sent, for a link that carries `bits` of the `full` bitrate: with
/// too little for each frame fewer but clear ones are better than a blur. Going back up takes
/// more than going down, so that it does not flicker between the two.
#[cfg(any(windows, target_os = "linux"))]
pub(super) fn pace(bits: u32, full: u32, now: u32) -> u32 {
    let share = u64::from(bits) * 100 / u64::from(full.max(1));
    match now {
        1 if share < 20 => 4,
        1 if share < 45 => 2,
        2 if share < 20 => 4,
        2 if share >= 65 => 1,
        4 if share >= 65 => 1,
        4 if share >= 30 => 2,
        _ => now,
    }
}

/// The encoder thread: encodes and sends what the capture thread hands over, until it stops.
#[cfg(any(windows, target_os = "linux"))]
pub(super) fn encode_loop(
    core: &Core,
    quality: Quality,
    frames: &std::sync::mpsc::Receiver<Arc<Frame>>,
    keyframe: &AtomicBool,
    stats: &Stats,
) {
    crate::screen::background_priority();
    use super::estimate::{ESTIMATE_FLOOR, Estimate, Verdict};
    use hermes_client_core::voice::{ScreenFrame, ShareCaps};

    // The software encoder makes the full layer only, in H.264.
    if crate::screen::share_caps() != ShareCaps::default() {
        core.set_share_caps(ShareCaps::default());
    }
    let started = Instant::now();
    let mut encoder: Option<crate::screen::codec::Encoder> = None;
    let mut last_keyframe: Option<Instant> = None;
    // A frame was refused: nothing the watchers could decode goes out until a keyframe.
    let mut resync = false;
    // What the link carries, and every how many frames one is sent for it.
    let mut estimate: Option<Estimate> = None;
    let mut every = 1;
    // A new encoder has not been told yet.
    let mut fresh = false;
    let interval = Duration::from_secs(1) / quality.fps.max(1);
    let mut last_encoded: Option<Instant> = None;
    // The newest picture that was held back: it goes out later if no other comes.
    let mut held: Option<Arc<Frame>> = None;
    loop {
        let frame = if held.is_some() {
            match frames.recv_timeout(interval) {
                Ok(frame) => frame,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => match held.take() {
                    Some(frame) => frame,
                    None => continue,
                },
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match frames.recv() {
                Ok(frame) => frame,
                Err(_) => return,
            }
        };
        held = None;
        let begin = Instant::now();
        // A link that is full gets less, instead of a queue that ends in a frozen picture.
        let net = core.share_send_stats();
        let behind = net.as_ref().is_some_and(|n| n.behind(interval * every));
        if let (Some(net), Some(encoder)) = (&net, encoder.as_mut()) {
            let full = encoder.full_bitrate();
            let estimate =
                estimate.get_or_insert_with(|| Estimate::new(full, ESTIMATE_FLOOR.min(full), full));
            estimate.set_ceiling(full);
            if let Verdict::Down(bits) | Verdict::Up(bits) = estimate.update(begin, net, behind) {
                let before = every;
                every = pace(bits, full, every);
                encoder.set_pace(bits, quality.fps as f32 / every as f32);
                if every != before {
                    tracing::info!(
                        "screen share: {} fps at {} kbit/s for this link",
                        quality.fps / every,
                        bits / 1000
                    );
                }
            }
        }
        // Half a frame early is on time: frames come a little irregularly.
        let wait = (interval * every).saturating_sub(interval / 2);
        let early = every > 1 && last_encoded.is_some_and(|t| t.elapsed() < wait);
        if (early || behind) && !keyframe.load(Ordering::Relaxed) && last_keyframe.is_some() {
            stats.held.fetch_add(1, Ordering::Relaxed);
            held = Some(frame);
            continue;
        }
        last_encoded = Some(begin);
        let requested = keyframe.swap(false, Ordering::Relaxed);
        let first = last_keyframe.is_none();
        let resync_due = resync && last_keyframe.is_none_or(|t| t.elapsed() >= RESYNC_GAP);
        let key = requested || first || resync_due;
        if resync && !key {
            stats.dropped.fetch_add(1, Ordering::Relaxed);
            held = Some(frame);
            continue;
        }
        // A shared window changed size: a new encoder at the new size, from a keyframe.
        let resized = encoder
            .as_ref()
            .is_some_and(|e| e.size() != (frame.width, frame.height));
        if resized {
            encoder = None;
        }
        let key = key || resized;
        if encoder.is_none() {
            let created = crate::screen::codec::Encoder::new(
                frame.width,
                frame.height,
                quality.fps as f32,
                quality.max_bitrate,
            );
            match created {
                Ok(e) => {
                    encoder = Some(e);
                    fresh = true;
                }
                Err(err) => {
                    tracing::warn!("screen share encoder: {err}");
                    core.stop_screen_share();
                    return;
                }
            }
        }
        let encoded = encoder.as_mut().map(|e| e.encode(&frame, key));
        if std::mem::take(&mut fresh)
            && let (Some(encoder), Some(estimate)) = (encoder.as_mut(), &estimate)
        {
            encoder.set_pace(estimate.bitrate(), quality.fps as f32 / every as f32);
        }
        match encoded {
            Some(Ok(Some((data, is_key)))) => {
                if is_key {
                    resync = false;
                    last_keyframe = Some(Instant::now());
                    stats.keyframes.fetch_add(1, Ordering::Relaxed);
                }
                stats.sent.fetch_add(1, Ordering::Relaxed);
                stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                stats
                    .encode_us
                    .fetch_add(micros(begin.elapsed()), Ordering::Relaxed);
                let sent = core.send_screen_frame(ScreenFrame {
                    keyframe: is_key,
                    width: u16::try_from(frame.width).unwrap_or(u16::MAX),
                    height: u16::try_from(frame.height).unwrap_or(u16::MAX),
                    timestamp: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
                    data,
                    ..ScreenFrame::default()
                });
                if !sent {
                    // Dropped (the connection is behind): resynchronize watchers.
                    stats.refused.fetch_add(1, Ordering::Relaxed);
                    resync = true;
                }
            }
            Some(Ok(None)) | None => {}
            Some(Err(err)) => tracing::warn!("screen share encoding: {err}"),
        }
    }
}

/// Sums of the seconds since the last log line.
#[cfg(any(windows, target_os = "linux"))]
#[derive(Default)]
struct LogSums {
    since: Option<Instant>,
    secs: f64,
    captured: u32,
    dropped: u32,
    capture_us: u64,
    sent: u32,
    encode_us: u64,
    bytes: u64,
    keyframes: u32,
    refused: u32,
    held: u32,
}

#[cfg(any(windows, target_os = "linux"))]
static LOG_SUMS: std::sync::Mutex<Option<LogSums>> = std::sync::Mutex::new(None);

/// Takes the last [`STATS_EVERY`] of numbers: they go to the stats overlay at once and into the
/// log every [`LOG_EVERY`].
#[cfg(any(windows, target_os = "linux"))]
pub(super) fn log_stats(stats: &Stats, over: Duration, (w, h): (u32, u32), fps: u32, what: &str) {
    let captured = stats.captured.swap(0, Ordering::Relaxed);
    let dropped = stats.dropped.swap(0, Ordering::Relaxed);
    let capture_us = stats.capture_us.swap(0, Ordering::Relaxed);
    let sent = stats.sent.swap(0, Ordering::Relaxed);
    let encode_us = stats.encode_us.swap(0, Ordering::Relaxed);
    let bytes = stats.bytes.swap(0, Ordering::Relaxed);
    let keyframes = stats.keyframes.swap(0, Ordering::Relaxed);
    let refused = stats.refused.swap(0, Ordering::Relaxed);
    let held = stats.held.swap(0, Ordering::Relaxed);
    let secs = over.as_secs_f64().max(0.001);
    let per = |us: u64, n: u32| us as f64 / 1000.0 / f64::from(n.max(1));
    publish_send_live(SendLive {
        what: what.to_owned(),
        size: (w, h),
        target_fps: fps,
        captured_fps: f64::from(captured) / secs,
        sent_fps: f64::from(sent) / secs,
        encode_ms: per(encode_us, sent),
        kbit_per_sec: bytes as f64 * 8.0 / 1000.0 / secs,
        keyframes,
        dropped,
        refused,
        held,
    });
    let Ok(mut sums) = LOG_SUMS.lock() else {
        return;
    };
    let sums = sums.get_or_insert_with(LogSums::default);
    let since = *sums.since.get_or_insert_with(Instant::now);
    sums.secs += secs;
    sums.captured += captured;
    sums.dropped += dropped;
    sums.capture_us += capture_us;
    sums.sent += sent;
    sums.encode_us += encode_us;
    sums.bytes += bytes;
    sums.keyframes += keyframes;
    sums.refused += refused;
    sums.held += held;
    if since.elapsed() < LOG_EVERY {
        return;
    }
    let s = std::mem::take(sums);
    tracing::info!(
        "screen share ({}, {w}x{h}, target {} fps): captured {:.1} fps ({:.1} ms each), sent \
         {:.1} fps ({:.1} ms to encode, {} keyframes), {} dropped by a busy \
         encoder, {} refused by a full connection queue, {} held back while the link was \
         behind, {:.0} kbit/s",
        what,
        fps,
        f64::from(s.captured) / s.secs,
        per(s.capture_us, s.captured),
        f64::from(s.sent) / s.secs,
        per(s.encode_us, s.sent),
        s.keyframes,
        s.dropped,
        s.refused,
        s.held,
        s.bytes as f64 * 8.0 / 1000.0 / s.secs,
    );
}

#[cfg(all(test, windows))]
mod reopen_tests {
    use super::*;
    use std::cell::Cell;

    /// Each wait counts a second; what is there depends on how many went by.
    struct Story<'a> {
        now: Cell<u64>,
        screen: &'a dyn Fn(u64) -> bool,
        secure: &'a dyn Fn(u64) -> bool,
        sharing: &'a dyn Fn(u64) -> bool,
    }

    impl Surroundings for Story<'_> {
        fn sharing(&self) -> bool {
            (self.sharing)(self.now.get())
        }
        fn screen_there(&self) -> bool {
            (self.screen)(self.now.get())
        }
        fn secure(&self) -> bool {
            (self.secure)(self.now.get())
        }
        fn wait(&self) -> Duration {
            self.now.set(self.now.get() + 1);
            Duration::from_secs(1)
        }
    }

    fn told(
        screen: &dyn Fn(u64) -> bool,
        secure: &dyn Fn(u64) -> bool,
        sharing: &dyn Fn(u64) -> bool,
        opens: &dyn Fn(u64) -> bool,
    ) -> (Reopened, u64) {
        let story = Story {
            now: Cell::new(0),
            screen,
            secure,
            sharing,
        };
        let end = open_again(&story, || {
            opens(story.now.get()).then_some(()).ok_or("no".to_owned())
        });
        (end, story.now.get())
    }

    #[test]
    fn a_lost_capture_comes_back_or_says_why_not() {
        let (yes, no) = (|_: u64| true, |_: u64| false);
        // An hour behind the lock screen.
        let locked = told(&yes, &|t| t < 3600, &yes, &|t| t >= 3600);
        assert_eq!(locked, (Reopened::Yes, 3600));
        // A dock that takes the screen away for a moment.
        let docked = told(&|t| t > 3, &no, &yes, &|t| t > 3);
        assert_eq!(docked, (Reopened::Yes, 4));
        // Unplugged for good.
        assert_eq!(told(&no, &no, &yes, &no).0, Reopened::Ended);
        // Stopped meanwhile.
        assert_eq!(told(&yes, &yes, &|t| t < 9, &no), (Reopened::Ended, 9));
        // The screen is there, but not this way any more.
        assert!(matches!(
            told(&yes, &no, &yes, &no),
            (Reopened::Failed(_), 10)
        ));
    }
}
