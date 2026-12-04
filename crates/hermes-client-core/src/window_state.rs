//! Where the windows were (#90): position, size and whether maximized, per window, kept in
//! `window.toml` in the config folder; and [`fit`], which keeps a saved place on a screen that
//! still exists (a monitor unplugged, a smaller resolution, the taskbar moved).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const FILE: &str = "window.toml";

/// A rectangle in logical pixels, of a window or of a screen's usable area (without taskbar).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    fn overlap(&self, other: &Rect) -> f32 {
        let w = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let h = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        w.max(0.) * h.max(0.)
    }
}

/// A window's place: its bounds while not maximized, and whether it is maximized.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    #[serde(flatten)]
    pub bounds: Rect,
    #[serde(default)]
    pub maximized: bool,
}

/// How much of a window's top must be on a screen for it to stay where it was: enough to grab
/// its title bar.
const GRAB_W: f32 = 120.;
const GRAB_H: f32 = 32.;

/// `state` as it can be shown on `screens` (their usable areas): no larger than the screen it
/// is mostly on and at least `min`; moved to the middle of that screen (or the first one) when
/// its title bar would not be reachable. `None` without screens: the window opens as usual.
pub fn fit(state: WindowState, screens: &[Rect], min: (f32, f32)) -> Option<WindowState> {
    let r = state.bounds;
    let screen = screens
        .iter()
        .max_by(|a, b| r.overlap(a).total_cmp(&r.overlap(b)))
        .filter(|s| r.overlap(s) > 0.)
        .or_else(|| screens.first())?;
    let width = r.width.max(min.0).min(screen.width);
    let height = r.height.max(min.1).min(screen.height);
    let mut bounds = Rect {
        x: r.x,
        y: r.y,
        width,
        height,
    };
    let title_bar = Rect {
        x: bounds.x,
        y: bounds.y,
        width: bounds.width,
        height: GRAB_H,
    };
    let grabbable = screens.iter().any(|s| {
        let w = (title_bar.x + title_bar.width).min(s.x + s.width) - title_bar.x.max(s.x);
        let top_inside = title_bar.y >= s.y && title_bar.y + GRAB_H <= s.y + s.height;
        w >= GRAB_W.min(bounds.width) && top_inside
    });
    if !grabbable {
        bounds.x = screen.x + (screen.width - width) / 2.;
        bounds.y = screen.y + (screen.height - height) / 2.;
    }
    Some(WindowState {
        bounds,
        maximized: state.maximized,
    })
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(flatten)]
    windows: BTreeMap<String, WindowState>,
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

fn read(dir: &Path) -> Saved {
    std::fs::read_to_string(path(dir))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

/// The saved place of the window called `name` (`main`, `popout`).
pub fn load(dir: &Path, name: &str) -> Option<WindowState> {
    read(dir).windows.remove(name)
}

/// Saves the place of the window called `name`, keeping the others'.
pub fn save(dir: &Path, name: &str, state: WindowState) {
    let mut saved = read(dir);
    if saved.windows.get(name) == Some(&state) {
        return;
    }
    saved.windows.insert(name.to_owned(), state);
    let written = toml::to_string(&saved)
        .map_err(|e| e.to_string())
        .and_then(|text| {
            crate::config::write_atomic(&path(dir), text.as_bytes()).map_err(|e| e.to_string())
        });
    if let Err(err) = written {
        tracing::warn!("could not save where the window is: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: (f32, f32) = (640., 480.);

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn state(bounds: Rect) -> WindowState {
        WindowState {
            bounds,
            maximized: false,
        }
    }

    #[test]
    fn a_window_that_fits_stays_where_it_was() {
        let screens = [rect(0., 0., 1920., 1040.)];
        let s = state(rect(100., 80., 1280., 800.));
        assert_eq!(fit(s, &screens, MIN), Some(s));
        assert_eq!(fit(s, &[], MIN), None);
    }

    #[test]
    fn an_unplugged_monitor_brings_the_window_back() {
        // It was on a second screen to the right, which is gone.
        let screens = [rect(0., 0., 1920., 1040.)];
        let fitted = fit(state(rect(2200., 100., 1280., 800.)), &screens, MIN).unwrap();
        assert_eq!(fitted.bounds, rect(320., 120., 1280., 800.));
    }

    #[test]
    fn negative_coordinates_are_a_screen_on_the_left() {
        let screens = [rect(0., 0., 1920., 1040.), rect(-1280., 0., 1280., 1024.)];
        let s = state(rect(-1200., 50., 1000., 700.));
        assert_eq!(fit(s, &screens, MIN), Some(s));
    }

    #[test]
    fn a_smaller_resolution_shrinks_the_window() {
        let screens = [rect(0., 0., 1366., 728.)];
        let fitted = fit(state(rect(0., 0., 1920., 1040.)), &screens, MIN).unwrap();
        assert_eq!(fitted.bounds, rect(0., 0., 1366., 728.));
        // Never below the smallest size the window allows.
        let tiny = fit(state(rect(10., 10., 100., 100.)), &screens, MIN).unwrap();
        assert_eq!((tiny.bounds.width, tiny.bounds.height), MIN);
    }

    #[test]
    fn a_title_bar_under_a_left_taskbar_is_moved_out() {
        // The taskbar takes the left 60 pixels; the window's top is above the screen.
        let screens = [rect(60., 0., 1860., 1080.)];
        let fitted = fit(state(rect(300., -200., 1000., 700.)), &screens, MIN).unwrap();
        assert_eq!(fitted.bounds, rect(490., 190., 1000., 700.));
        let maximized = WindowState {
            maximized: true,
            ..state(rect(300., 100., 1000., 700.))
        };
        assert!(fit(maximized, &screens, MIN).unwrap().maximized);
    }

    #[test]
    fn windows_are_saved_by_name() {
        let dir = std::env::temp_dir().join(format!("hermes-window-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let main = state(rect(1., 2., 1280., 800.));
        let popout = WindowState {
            maximized: true,
            ..state(rect(5., 6., 700., 500.))
        };
        save(&dir, "main", main);
        save(&dir, "popout", popout);
        assert_eq!(load(&dir, "main"), Some(main));
        assert_eq!(load(&dir, "popout"), Some(popout));
        assert_eq!(load(&dir, "updater"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
