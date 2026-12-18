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
                core.stop_screen_share();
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
    /// What the stats call it, before "GPU, <encoder>".
    fn kind(&self) -> &'static str;
}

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
    use crate::screen::mf_encode::MfEncoder;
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
                std::thread::sleep(Duration::from_millis(200));
                source.reopen()?;
                convert = None;
                encoder = None;
                last = None;
                keyframe.store(true, Ordering::Relaxed);
                continue;
            }
            // Closed: the share ends.
            Err(ShotError::Closed) => {
                tracing::info!("window share: the window is gone");
                core.stop_screen_share();
                return Ok(());
            }
            Err(ShotError::Other(err)) => return Err(err),
        };
        let picture = match shot {
            Some(shot) => {
                let input = (shot.width, shot.height);
                input_size = Some(input);
                let want = target(quality, preference, adapt.level(), input);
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
                if encoder.is_none() || !current.is_some_and(same) {
                    // What the link carried so far still holds for the new size. The estimate
                    // may go up to what the full size needs, so it can tell when a step back
                    // up fits; the encoder gets no more than this size needs.
                    let top = target(quality, preference, 0, input).bitrate;
                    let estimate = estimate
                        .get_or_insert_with(|| Estimate::new(want.bitrate, ESTIMATE_FLOOR, top));
                    estimate.set_ceiling(top);
                    let start = estimate.bitrate().min(want.bitrate);
                    let created =
                        MfEncoder::new(source.device(), source.luid(), want.size, want.fps, start)?;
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
                    encoder.set_bitrate(estimate.bitrate().min(want.bitrate));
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
            // is due (someone started watching, the periodic one, or after a refused frame).
            None if keyframe.load(Ordering::Relaxed)
                || last_sent.elapsed() >= KEYFRAME_EVERY
                || (resync && last_keyframe.is_none_or(|t| t.elapsed() >= RESYNC_GAP)) =>
            {
                last.clone()
            }
            None => None,
        };
        let mut behind = false;
        // My frames still wait on the link: another one would only queue behind them. Not
        // encoding it keeps the picture decodable; a keyframe that is due waits too.
        let net = core.share_send_stats();
        let link_behind = net.as_ref().is_some_and(|n| n.behind(interval));
        if let Some(picture) = picture
            && let Some(encoder) = encoder.as_mut()
        {
            let requested = keyframe.load(Ordering::Relaxed);
            let periodic = last_keyframe.is_none_or(|t| t.elapsed() >= KEYFRAME_EVERY);
            let resync_due = resync && last_keyframe.is_none_or(|t| t.elapsed() >= RESYNC_GAP);
            let key = requested || periodic || resync_due;
            if link_behind {
                stats.held.fetch_add(1, Ordering::Relaxed);
            } else if resync && !key {
                stats.dropped.fetch_add(1, Ordering::Relaxed);
            } else {
                keyframe.store(false, Ordering::Relaxed);
                let encode_begin = Instant::now();
                let encoded = encoder.encode(&picture, key)?;
                let took = encode_begin.elapsed();
                stats.encode_us.fetch_add(micros(took), Ordering::Relaxed);
                // The GPU cannot keep up with this frame rate and size.
                slow_frames = if took > interval { slow_frames + 1 } else { 0 };
                if slow_frames >= SLOW_FRAMES {
                    slow_frames = 0;
                    behind = true;
                }
                last_sent = Instant::now();
                for (data, is_key) in encoded {
                    stats.sent.fetch_add(1, Ordering::Relaxed);
                    stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                    if is_key {
                        stats.keyframes.fetch_add(1, Ordering::Relaxed);
                        last_keyframe = Some(Instant::now());
                        resync = false;
                    }
                    let sent = core.send_screen_frame(ScreenFrame {
                        keyframe: is_key,
                        width: u16::try_from(picture.width).unwrap_or(u16::MAX),
                        height: u16::try_from(picture.height).unwrap_or(u16::MAX),
                        timestamp: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
                        data,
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
        // Watchers losing frames: the server asks for keyframes again and again.
        let now = Instant::now();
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
            behind = true;
        }
        // The bitrate follows what the link carries; far below what this size and frame rate
        // need, the share steps down the preference's way instead of blurring.
        let mut roomy = true;
        if let (Some(estimate), Some(net)) = (estimate.as_mut(), net.as_ref()) {
            if let Verdict::Down(bitrate) | Verdict::Up(bitrate) =
                estimate.update(now, net, link_behind)
                && let Some(encoder) = &encoder
            {
                encoder.set_bitrate(current.map_or(bitrate, |t| bitrate.min(t.bitrate)));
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
                    format!("{}GPU, {}", source.kind(), e.name)
                });
            let fps = current.map_or(quality.fps, |t| t.fps);
            log_stats(&stats, stats_since.elapsed(), size, fps, &what);
            stats_since = Instant::now();
        }
    }
    Ok(())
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
                        std::thread::sleep(Duration::from_millis(200));
                        match crate::screen::dxgi::Duplicator::open(&name) {
                            Ok(fresh) => *duplicator = fresh,
                            Err(err) => {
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
            // is wanted (someone started watching, or it is time for the periodic one).
            None if keyframe.load(Ordering::Relaxed) || last_sent.elapsed() >= KEYFRAME_EVERY => {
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
    use hermes_client_core::voice::ScreenFrame;

    let started = Instant::now();
    let mut encoder: Option<crate::screen::codec::Encoder> = None;
    let mut last_keyframe: Option<Instant> = None;
    // A frame was refused: nothing the watchers could decode goes out until a keyframe.
    let mut resync = false;
    while let Ok(frame) = frames.recv() {
        let begin = Instant::now();
        let requested = keyframe.swap(false, Ordering::Relaxed);
        let periodic = last_keyframe.is_none_or(|t| t.elapsed() >= KEYFRAME_EVERY);
        let resync_due = resync && last_keyframe.is_none_or(|t| t.elapsed() >= RESYNC_GAP);
        let key = requested || periodic || resync_due;
        if resync && !key {
            stats.dropped.fetch_add(1, Ordering::Relaxed);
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
                Ok(e) => encoder = Some(e),
                Err(err) => {
                    tracing::warn!("screen share encoder: {err}");
                    core.stop_screen_share();
                    return;
                }
            }
        }
        match encoder.as_mut().map(|e| e.encode(&frame, key)) {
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
