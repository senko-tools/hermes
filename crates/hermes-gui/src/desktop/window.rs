//! Hiding the window to the tray and bringing it back. gpui has no way to hide a window, so this
//! calls the system directly with the window's own handle: Windows, X11 (unmapping it), or
//! Wayland (through the patched gpui-pre-linux, which takes the toplevel away and back).

use gpui_kit::Window;

/// Whether the window can be hidden (to the tray): on Windows and Linux (X11 and Wayland).
pub fn can_hide() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

/// Hides or shows the window without closing it. Elsewhere windows stay shown (see `can_hide`).
#[cfg(windows)]
pub fn set_visible(window: &Window, visible: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_RESTORE, ShowWindowAsync};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    if let RawWindowHandle::Win32(handle) = handle.as_raw() {
        let hwnd = HWND(handle.hwnd.get() as *mut _);
        // SAFETY: the handle comes from the live window this call borrows.
        #[allow(unsafe_code)]
        let _ = unsafe { ShowWindowAsync(hwnd, if visible { SW_RESTORE } else { SW_HIDE }) };
    }
}

/// Linux: X11 unmaps the window (it leaves the screen and the taskbar) or maps it again; Wayland
/// takes the toplevel away and makes it again (`gpui_linux::set_wayland_window_hidden`).
#[cfg(target_os = "linux")]
pub fn set_visible(window: &Window, visible: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::sync::{Mutex, OnceLock};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;

    static CONN: OnceLock<Option<Mutex<x11rb::rust_connection::RustConnection>>> = OnceLock::new();
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let id = match handle.as_raw() {
        RawWindowHandle::Wayland(h) => {
            if !gpui_linux::set_wayland_window_hidden(h.surface.as_ptr(), !visible) {
                tracing::warn!(
                    "could not {} the window",
                    if visible { "show" } else { "hide" }
                );
            }
            return;
        }
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    };
    let Some(id) = id else {
        return;
    };
    let conn = CONN.get_or_init(|| x11rb::connect(None).ok().map(|(c, _)| Mutex::new(c)));
    let Some(conn) = conn else {
        return;
    };
    let conn = conn.lock().expect("x11 connection");
    let sent = if visible {
        conn.map_window(id).map(drop)
    } else {
        conn.unmap_window(id).map(drop)
    };
    if let Err(err) = sent.and_then(|()| conn.flush()) {
        tracing::warn!(
            "could not {} the window: {err}",
            if visible { "show" } else { "hide" }
        );
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn set_visible(_window: &Window, _visible: bool) {}

/// Whether clicks can go through a window to the app under it here (`set_click_through`):
/// Windows and X11, not Wayland.
pub fn can_click_through() -> bool {
    #[cfg(target_os = "linux")]
    let linux = !crate::desktop::wayland();
    #[cfg(not(target_os = "linux"))]
    let linux = false;
    cfg!(windows) || linux
}

/// Lets clicks (and the pointer) go through the window to whatever is under it, or not.
/// Windows: a layered, transparent window; X11: an empty input shape.
#[cfg(windows)]
pub fn set_click_through(window: &Window, on: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW,
        WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    if let RawWindowHandle::Win32(handle) = handle.as_raw() {
        let hwnd = HWND(handle.hwnd.get() as *mut _);
        let through = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
        // SAFETY: the handle comes from the live window this call borrows; only its extended
        // style changes.
        #[allow(unsafe_code)]
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let wanted = if on {
                style | through
            } else {
                style & !through
            };
            if wanted != style {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
                // A layered window shows only once its layering is set: fully opaque (the
                // panel's own colour carries its opacity).
                if on {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub fn set_click_through(window: &Window, on: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::shape::SK;
    use x11rb::protocol::xfixes::ConnectionExt as _;

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let id = match handle.as_raw() {
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    };
    let Some(id) = id else {
        return;
    };
    let Ok((conn, _)) = x11rb::connect(None) else {
        return;
    };
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        conn.xfixes_query_version(5, 0)?.reply()?;
        if on {
            let region = conn.generate_id()?;
            conn.xfixes_create_region(region, &[])?;
            conn.xfixes_set_window_shape_region(id, SK::INPUT, 0, 0, region)?;
            conn.xfixes_destroy_region(region)?;
        } else {
            conn.xfixes_set_window_shape_region(id, SK::INPUT, 0, 0, x11rb::NONE)?;
        }
        conn.flush()?;
        Ok(())
    })();
    if let Err(err) = result {
        tracing::warn!("overlay click-through: {err}");
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn set_click_through(_window: &Window, _on: bool) {}

/// Takes the system frame off a window, so nothing but what it draws shows. On Windows the
/// toolkit's pop-up windows are made with an empty style, which the system reads as a framed
/// window with a caption: the caption is hidden, but a thin frame stays on the sides and bottom.
/// Elsewhere pop-ups have no frame, and this does nothing.
#[cfg(windows)]
pub fn remove_frame(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
        SetWindowLongPtrW, SetWindowPos, WS_POPUP, WS_VISIBLE,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    if let RawWindowHandle::Win32(handle) = handle.as_raw() {
        let hwnd = HWND(handle.hwnd.get() as *mut _);
        // SAFETY: the handle comes from the live window this call borrows; only its style
        // changes, and the frame is worked out again for the same place and size.
        #[allow(unsafe_code)]
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP.0 | WS_VISIBLE.0) as isize);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(not(windows))]
pub fn remove_frame(_window: &Window) {}

/// Brings the window to the front with an activation token another launch was given (Wayland;
/// elsewhere raising needs none, and this does nothing).
pub fn activate_with(window: &Window, token: &str) {
    #[cfg(target_os = "linux")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Wayland(h) = handle.as_raw()
        {
            gpui_linux::activate_wayland_window(h.surface.as_ptr(), token);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (window, token);
}

/// Colours the native title bar like the app: dark mode when `background` is dark, and the
/// background itself where Windows allows it (Windows 11; Windows 10 only has dark and light).
#[cfg(windows)]
pub fn set_title_bar(window: &Window, background: gpui_kit::Rgba) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{COLORREF, HWND};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    use windows::core::BOOL;

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    let dark = BOOL::from(background.r * 0.299 + background.g * 0.587 + background.b * 0.114 < 0.5);
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    let caption = COLORREF(byte(background.r) | byte(background.g) << 8 | byte(background.b) << 16);
    // SAFETY: the handle comes from the live window, the pointers to values living through the
    // calls, with their sizes. Windows 10 refuses the caption colour, which changes nothing.
    #[allow(unsafe_code)]
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&dark).cast(),
            size_of::<BOOL>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            std::ptr::from_ref(&caption).cast(),
            size_of::<COLORREF>() as u32,
        );
    }
}

#[cfg(not(windows))]
pub fn set_title_bar(_window: &Window, _background: gpui_kit::Rgba) {}

/// Flashes the taskbar button until the window gets the focus.
#[cfg(windows)]
pub fn flash(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx,
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    if let RawWindowHandle::Win32(handle) = handle.as_raw() {
        let info = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd: HWND(handle.hwnd.get() as *mut _),
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        // SAFETY: the structure is filled in and the handle comes from the live window.
        #[allow(unsafe_code)]
        let _ = unsafe { FlashWindowEx(&info) };
    }
}

/// Elsewhere: the window asks for attention (X11 sets the urgency hint, which taskbars show by
/// highlighting the button; Wayland compositors do the same where gpui can ask).
#[cfg(not(windows))]
pub fn flash(window: &Window) {
    window.request_attention();
}

/// Asks Windows for 1 ms timers while it lives. By default they fire every 15.6 ms, which makes a
/// 60 fps animation stutter (frames 31 and 47 ms apart); the level meter holds one while it shows.
pub struct FineTimers(());

impl FineTimers {
    pub fn new() -> FineTimers {
        #[cfg(windows)]
        // SAFETY: plain call, paired with `timeEndPeriod` in `drop`.
        #[allow(unsafe_code)]
        unsafe {
            windows::Win32::Media::timeBeginPeriod(1);
        }
        FineTimers(())
    }
}

impl Drop for FineTimers {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: undoes the `timeBeginPeriod` of `new`.
        #[allow(unsafe_code)]
        unsafe {
            windows::Win32::Media::timeEndPeriod(1);
        }
    }
}

impl Default for FineTimers {
    fn default() -> FineTimers {
        FineTimers::new()
    }
}
