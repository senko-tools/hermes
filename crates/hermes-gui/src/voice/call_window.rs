//! The call in a window of its own (experimental, `general.experimental_windows`): the voice
//! page of the call I am in (tiles, shares and the call bar), so it can sit on another screen.
//! Like the share pop-out it is only its content. While it is open the main window's voice page
//! for that call says so instead of drawing the call twice (share pictures are drawn in one
//! window only). It closes when the call ends.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::{App, RenderImage, TitlebarOptions, WeakEntity, WindowOptions};

use super::*;
use crate::shell::ChannelKey;
use crate::shell::surface::ExtraWindow;

/// What the call window holds: it draws the shell's voice page for `key`.
pub struct CallWindow {
    shell: WeakEntity<Shell>,
    key: ChannelKey,
    /// The share pictures this window drew last: freed from its GPU memory once replaced.
    shown: HashMap<ChannelKey, Arc<RenderImage>>,
    /// Shown in Hermes' own title bar where the desktop draws none (`csd`).
    title: String,
}

impl Render for CallWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            window.remove_window();
            return div().into_any_element();
        };
        // Brought back, or the call ended: the shell no longer lists this window.
        let mine = match &shell.read(cx).call_window {
            ExtraWindow::Open(handle) => *handle == window.window_handle(),
            ExtraWindow::Opening => true,
            ExtraWindow::Closed => false,
        };
        if !mine {
            window.remove_window();
            return div().into_any_element();
        }
        let (inst, channel) = self.key.clone();
        let (content, pictures) = shell.update(cx, |shell, cx| {
            shell.begin_window_frame(window);
            let page = shell.render_voice(inst, channel, cx).into_any_element();
            let root = shell
                .surface_root(div(), cx)
                .relative()
                .flex()
                .flex_col()
                .size_full()
                .font_family(theme::font())
                .bg(theme::background())
                .text_color(theme::text())
                .text_size(theme::body_size())
                .child(shell.smooth_scroll.catcher())
                .child(div().relative().flex_1().min_h_0().child(page))
                .children(shell.surface_layers(window, cx))
                .child(shell.redraw_waker(cx));
            let pictures: HashMap<ChannelKey, Arc<RenderImage>> = shell
                .screens
                .iter()
                .map(|(key, share)| (key.clone(), share.image.clone()))
                .collect();
            (root.into_any_element(), pictures)
        });
        // Pictures this window drew that were replaced or ended leave its GPU memory.
        for (key, old) in self.shown.drain() {
            if pictures.get(&key).is_none_or(|now| !Arc::ptr_eq(now, &old)) {
                let _ = window.drop_image(old);
            }
        }
        self.shown = pictures;
        crate::csd::frame(
            content,
            &self.title,
            |window, _| window.remove_window(),
            window,
        )
    }
}

impl Shell {
    /// Whether the call window shows `key`'s call (the main window then does not).
    pub fn call_in_window(&self, key: &ChannelKey) -> bool {
        !self.call_window.is_closed() && self.call_window_key.as_ref() == Some(key)
    }

    /// Opens the call I am in in a window of its own.
    pub fn open_call_window(&mut self, cx: &mut Context<Self>) {
        if !self.config.general.experimental_windows || !self.call_window.is_closed() {
            return;
        }
        let Some(key) = self.core.voice_channel() else {
            return;
        };
        let title = {
            let store = self.core.store();
            store
                .instance(&key.0)
                .and_then(|s| Some(view::channel_title(s, s.channel(key.1)?)))
                .unwrap_or_else(|| "Call".into())
        };
        self.call_window = ExtraWindow::Opening;
        self.call_window_key = Some(key.clone());
        let shell = cx.entity().downgrade();
        cx.defer(move |cx| open_call_window(shell, key, title, cx));
        cx.notify();
    }

    /// Closes the call window: the call shows in the main window again.
    pub fn bring_call_back(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.call_window.handle() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        self.call_window = ExtraWindow::Closed;
        self.call_window_key = None;
        cx.notify();
    }

    /// Closes the call window once its call ended or experimental windows were turned off.
    pub fn sync_call_window(&mut self, cx: &mut Context<Self>) {
        if self.call_window.is_closed() {
            return;
        }
        if !self.config.general.experimental_windows
            || self.core.voice_channel() != self.call_window_key
        {
            self.bring_call_back(cx);
        }
    }

    /// The main window's voice page while its call is in a window of its own.
    pub fn render_call_elsewhere(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .text_color(theme::text_secondary())
            .child("This call is in its own window.")
            .child(
                crate::ui::Button::new("call-bring-back", "Bring it back here")
                    .on_click(|this, _, cx| this.bring_call_back(cx))
                    .render(self, cx),
            )
            .into_any_element()
    }
}

/// Opens the call window, outside any update of the shell.
fn open_call_window(shell: WeakEntity<Shell>, key: ChannelKey, title: String, cx: &mut App) {
    let config_dir = shell
        .upgrade()
        .and_then(|s| s.read(cx).core.paths().map(|p| p.dir.clone()));
    let options = WindowOptions {
        window_bounds: Some(crate::window_place::open_bounds(
            config_dir.as_deref(),
            "call",
            size(px(1100.), px(720.)),
            (480., 320.),
            cx,
        )),
        window_min_size: Some(size(px(480.), px(320.))),
        // It goes beside what is being done (often to another screen): the focus stays.
        focus: false,
        // Smooth beside a focused window too (#66); drawn only when something changed.
        inactive_frame_interval: None,
        titlebar: Some(TitlebarOptions {
            title: Some(title.clone().into()),
            appears_transparent: false,
            ..Default::default()
        }),
        app_id: Some(crate::desktop::APP_ID.into()),
        ..Default::default()
    };
    let main = shell.clone();
    let bar_title = title;
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        crate::theme::scale_text(window);
        let id = window.window_handle();
        cx.new(|cx| {
            crate::window_place::remember(config_dir, "call", window, cx);
            // Drawn again when the shell changes (a picture arrived, someone speaks), never on
            // every screen refresh (#60).
            if let Some(main) = main.upgrade() {
                cx.observe(&main, |_, _, cx| cx.notify()).detach();
            }
            // Closed by the user: the call shows in the main window again. Later, as the
            // window can go while the shell is being updated.
            let released = main.clone();
            cx.on_release(move |_: &mut CallWindow, cx| {
                let released = released.clone();
                cx.defer(move |cx| {
                    let _ = released.update(cx, |shell, cx| {
                        if shell.call_window.handle() == Some(id) {
                            shell.call_window = ExtraWindow::Closed;
                            shell.call_window_key = None;
                        }
                        shell.end_window(id.window_id(), cx);
                    });
                });
            })
            .detach();
            CallWindow {
                shell: main,
                key,
                shown: HashMap::new(),
                title: bar_title,
            }
        })
    });
    let _ = shell.update(cx, |shell, cx| {
        match opened {
            Ok((handle, _)) if matches!(shell.call_window, ExtraWindow::Opening) => {
                shell.call_window = ExtraWindow::Open(handle);
                // The call ended while it opened.
                shell.sync_call_window(cx);
            }
            // Brought back while it opened.
            Ok((handle, _)) => {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
            Err(err) => {
                shell.call_window = ExtraWindow::Closed;
                shell.call_window_key = None;
                shell.error(format!("could not open a window: {err}"), cx);
            }
        }
        cx.notify();
    });
}
