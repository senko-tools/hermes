//! Opening windows where they were (#90): the saved place, fitted to the screens there are now
//! (`hermes_client_core::window_state`), and saving it again half a second after the window was
//! last moved, resized, maximized or restored.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{App, Bounds, Context, Pixels, Window, WindowBounds, point, px, size};
use hermes_client_core::window_state::{self, Rect, WindowState};

/// How long the window must stay put before its place is written.
const SETTLE: Duration = Duration::from_millis(500);

fn rect(b: Bounds<Pixels>) -> Rect {
    Rect {
        x: f32::from(b.origin.x),
        y: f32::from(b.origin.y),
        width: f32::from(b.size.width),
        height: f32::from(b.size.height),
    }
}

fn bounds(r: Rect) -> Bounds<Pixels> {
    Bounds::new(point(px(r.x), px(r.y)), size(px(r.width), px(r.height)))
}

/// Where the window called `name` opens: its saved place if it still fits on a screen,
/// otherwise `default` (a size) in the middle of the main screen.
pub fn open_bounds(
    dir: Option<&Path>,
    name: &str,
    default: gpui_kit::Size<Pixels>,
    min: (f32, f32),
    cx: &App,
) -> WindowBounds {
    let screens: Vec<Rect> = cx
        .displays()
        .iter()
        .map(|d| rect(d.visible_bounds()))
        .collect();
    let saved = dir
        .and_then(|dir| window_state::load(dir, name))
        .and_then(|state| window_state::fit(state, &screens, min));
    match saved {
        Some(state) if state.maximized => WindowBounds::Maximized(bounds(state.bounds)),
        Some(state) => WindowBounds::Windowed(bounds(state.bounds)),
        None => WindowBounds::Windowed(Bounds::centered(None, default, cx)),
    }
}

/// Keeps saving the place of `window` as `name` while it is open.
pub fn remember<T: 'static>(
    dir: Option<PathBuf>,
    name: &'static str,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let Some(dir) = dir else { return };
    let changes = Rc::new(Cell::new(0u64));
    cx.observe_window_bounds(window, move |_, window, cx| {
        let state = match window.window_bounds() {
            WindowBounds::Windowed(b) => WindowState {
                bounds: rect(b),
                maximized: false,
            },
            WindowBounds::Maximized(b) => WindowState {
                bounds: rect(b),
                maximized: true,
            },
            // Full screen is for a moment (a video); the place before it is what to keep.
            WindowBounds::Fullscreen(_) => return,
        };
        let change = changes.get() + 1;
        changes.set(change);
        let (changes, dir) = (changes.clone(), dir.clone());
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(SETTLE).await;
            if changes.get() == change {
                cx.background_executor()
                    .spawn(async move { window_state::save(&dir, name, state) })
                    .await;
            }
        })
        .detach();
    })
    .detach();
}
