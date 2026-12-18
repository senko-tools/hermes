//! What can be shared: the screens (in a stable order) and the windows, with small pictures
//! for the share picker.

/// What `voice.share_screen` names when it is one window: `window:<id>`.
pub const WINDOW_PREFIX: &str = "window:";

/// Something the share picker offers: a screen or a window.
pub struct Shareable {
    /// Its `voice.share_screen` value: `""` for the primary screen, another screen's name, or
    /// `window:<id>`.
    pub value: String,
    /// "Screen 2", or the window's title.
    pub title: String,
    /// "Primary" or the screen's device name, or the window's app.
    pub detail: String,
    pub window: bool,
    /// A minimized window cannot be captured: it has no picture.
    pub minimized: bool,
    /// A small picture, BGRA, at most [`THUMB_WIDTH`] wide; `None` when it could not be taken.
    pub picture: Option<image::RgbaImage>,
}

/// How wide the share picker's pictures are made.
pub const THUMB_WIDTH: u32 = 240;

/// The screens (the primary one first) and the windows (largest first, minimized ones last)
/// that can be shared, with a small picture of each when `pictures`. Hermes' own windows and
/// untitled or tiny ones are left out. Slow (a few ms per picture): call it off the UI thread.
pub fn sources(pictures: bool) -> Vec<Shareable> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        for (info, monitor) in ordered_monitors() {
            out.push(Shareable {
                title: info.title(),
                detail: info.detail(),
                value: info.value,
                window: false,
                minimized: false,
                picture: pictures
                    .then(|| monitor.capture_image().ok().map(thumbnail))
                    .flatten(),
            });
        }
        let Ok(all) = xcap::Window::all() else {
            return out;
        };
        let me = std::process::id();
        let mut windows: Vec<(bool, u64, Shareable, xcap::Window)> = all
            .into_iter()
            .filter(|w| w.pid().is_ok_and(|pid| pid != me))
            .filter_map(|w| {
                let title = w.title().ok().filter(|t| !t.trim().is_empty())?;
                let minimized = w.is_minimized().unwrap_or(false);
                let area = u64::from(w.width().ok()?) * u64::from(w.height().ok()?);
                if !minimized && area < 64 * 64 {
                    return None;
                }
                let source = Shareable {
                    value: format!("{WINDOW_PREFIX}{}", w.id().ok()?),
                    title,
                    detail: w.app_name().unwrap_or_default(),
                    window: true,
                    minimized,
                    picture: None,
                };
                Some((minimized, area, source, w))
            })
            .collect();
        windows.sort_by_key(|w| (w.0, std::cmp::Reverse(w.1)));
        for (minimized, _, mut source, window) in windows {
            if pictures && !minimized {
                source.picture = window.capture_image().ok().map(thumbnail);
            }
            out.push(source);
        }
        out
    }
    #[cfg(target_os = "linux")]
    {
        super::linux::sources(pictures)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = pictures;
        Vec::new()
    }
}

/// `picture` made at most [`THUMB_WIDTH`] wide (and as tall as a 4:3 picture would be), in BGRA.
/// Each pixel averages a 4x4 grid of samples from its patch of the original: far cheaper than
/// filtering every pixel of a 4K screen, and smooth enough for a picture this small.
#[cfg(windows)]
pub(super) fn thumbnail(picture: image::RgbaImage) -> image::RgbaImage {
    let (w, h) = picture.dimensions();
    thumbnail_of(picture.as_raw(), w, h, false)
}

/// [`thumbnail`] of RGBA or BGRA(X) pixels; the result is opaque BGRA either way.
#[cfg(any(windows, target_os = "linux"))]
pub(super) fn thumbnail_of(src: &[u8], w: u32, h: u32, bgra: bool) -> image::RgbaImage {
    const SAMPLES: u32 = 4;
    let scale = (THUMB_WIDTH as f32 / w.max(1) as f32)
        .min(THUMB_WIDTH as f32 * 0.75 / h.max(1) as f32)
        .min(1.);
    let (tw, th) = (
        ((w as f32 * scale).round() as u32).max(1),
        ((h as f32 * scale).round() as u32).max(1),
    );
    let mut out = image::RgbaImage::new(tw, th);
    for (x, y, pixel) in out.enumerate_pixels_mut() {
        let mut sum = [0u32; 4];
        for sy in 0..SAMPLES {
            let py = ((u64::from(y) * u64::from(SAMPLES) + u64::from(sy)) * u64::from(h)
                / (u64::from(th) * u64::from(SAMPLES))) as usize;
            for sx in 0..SAMPLES {
                let px = ((u64::from(x) * u64::from(SAMPLES) + u64::from(sx)) * u64::from(w)
                    / (u64::from(tw) * u64::from(SAMPLES))) as usize;
                let i = (py * w as usize + px) * 4;
                for (c, total) in sum.iter_mut().enumerate() {
                    *total += u32::from(src[i + c]);
                }
            }
        }
        let n = SAMPLES * SAMPLES;
        let avg = |c: usize| (sum[c] / n) as u8;
        // BGRA for gpui. X11's fourth byte is undefined: such pictures are opaque.
        *pixel = if bgra {
            image::Rgba([avg(0), avg(1), avg(2), 255])
        } else {
            image::Rgba([avg(2), avg(1), avg(0), avg(3)])
        };
    }
    out
}

/// A screen as people see it in settings and in the share picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenInfo {
    /// The `voice.share_screen` value: empty for the primary screen, else the system name.
    pub value: String,
    /// Its place in the list, from 1 (the primary screen).
    pub number: usize,
    pub primary: bool,
    pub width: u32,
    pub height: u32,
}

impl ScreenInfo {
    /// "Screen 1", "Screen 2"…
    pub fn title(&self) -> String {
        format!("Screen {}", self.number)
    }

    /// "Screen 1 (primary)", for chips.
    pub fn label(&self) -> String {
        if self.primary {
            format!("{} (primary)", self.title())
        } else {
            self.title()
        }
    }

    /// "2560×1440 · Primary", under the title in the picker.
    pub fn detail(&self) -> String {
        let size = format!("{}\u{d7}{}", self.width, self.height);
        if self.primary {
            format!("{size} \u{b7} Primary")
        } else {
            size
        }
    }
}

/// The screens in a stable order: the primary one first, then left to right, top to bottom.
#[cfg(windows)]
pub(super) fn ordered_monitors() -> Vec<(ScreenInfo, xcap::Monitor)> {
    let Ok(monitors) = xcap::Monitor::all() else {
        return Vec::new();
    };
    let mut keyed: Vec<_> = monitors
        .into_iter()
        .filter_map(|m| {
            let name = m.name().ok()?;
            let primary = m.is_primary().unwrap_or(false);
            let key = (
                !primary,
                m.x().unwrap_or(0),
                m.y().unwrap_or(0),
                name.clone(),
            );
            Some((key, name, m))
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed
        .into_iter()
        .enumerate()
        .map(|(n, ((secondary, ..), name, m))| {
            let info = ScreenInfo {
                value: if secondary { name } else { String::new() },
                number: n + 1,
                primary: !secondary,
                width: m.width().unwrap_or(0),
                height: m.height().unwrap_or(0),
            };
            (info, m)
        })
        .collect()
}

/// The screens, the primary one first (empty where capture is unavailable).
pub fn screens() -> Vec<ScreenInfo> {
    #[cfg(windows)]
    {
        ordered_monitors()
            .into_iter()
            .map(|(info, _)| info)
            .collect()
    }
    #[cfg(target_os = "linux")]
    {
        super::linux::screens()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    Vec::new()
}
