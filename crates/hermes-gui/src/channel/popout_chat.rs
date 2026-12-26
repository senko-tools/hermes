//! A chat in a window of its own (experimental, `general.experimental_windows`): the chat and its
//! message box, nothing more, so a DM can sit on another screen while the main window shows
//! something else. A channel lives in one place: while it has its own window, the main window's
//! page for it says so. There is still one `ChatView` and one draft, so read state, the typing
//! line and the draft carry over. It counts as watched (read marks, no notifications) while its
//! window has the focus.

use gpui_kit::{TitlebarOptions, WeakEntity, WindowOptions};

use super::*;
use crate::shell::surface::ExtraWindow;

/// A chat's own window, as the shell lists it.
#[derive(Default)]
pub struct ChatWindowState {
    pub window: ExtraWindow,
    /// Its window has the focus.
    pub active: bool,
}

/// What a chat's window holds: it draws the shell's chat for `key`.
pub struct ChatWindow {
    shell: WeakEntity<Shell>,
    key: ChannelKey,
    title: String,
    /// The message box takes the focus the first time the window is drawn.
    focused_once: bool,
}

impl Render for ChatWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            window.remove_window();
            return div().into_any_element();
        };
        // Brought back, or the setting went off: the shell no longer lists this window.
        let mine = match shell
            .read(cx)
            .chat_windows
            .get(&self.key)
            .map(|c| &c.window)
        {
            Some(ExtraWindow::Open(handle)) => *handle == window.window_handle(),
            Some(ExtraWindow::Opening) => true,
            _ => false,
        };
        if !mine {
            window.remove_window();
            return div().into_any_element();
        }
        let (inst, channel) = self.key.clone();
        let first = !std::mem::replace(&mut self.focused_once, true);
        let key = self.key.clone();
        let content = shell.update(cx, |shell, cx| {
            shell.begin_window_frame(window);
            // Its message box takes the focus when first shown, and when something asks for the
            // message box (a reply, an edit) while this window owns the keys.
            let asked = shell.focus_composer && shell.active_chat().as_ref() == Some(&key);
            if asked {
                shell.focus_composer = false;
            }
            let focus = first || asked;
            shell.images.free_unused_in(window);
            if focus && let Some(view) = shell.chats.get(&(inst.clone(), channel)) {
                view.input.update(cx, |input, cx| input.focus(window, cx));
            }
            let chat = shell
                .render_chat(inst.clone(), channel, cx)
                .into_any_element();
            let footer = shell
                .render_chat_footer(inst, channel, cx)
                .map(|(_, footer)| footer);
            shell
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
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(chat),
                )
                .children(footer)
                .children(shell.surface_layers(window, cx))
                .child(shell.redraw_waker(cx))
                .into_any_element()
        });
        crate::csd::frame(
            content,
            &self.title,
            |window, _| window.remove_window(),
            window,
        )
    }
}

impl Shell {
    /// Whether `key`'s chat is in a window of its own.
    pub fn chat_in_window(&self, key: &ChannelKey) -> bool {
        self.chat_windows.contains_key(key)
    }

    /// The chat of the window that owns menus and keys now (`shell::surface`): a chat window's
    /// own, else the main window's open chat.
    pub fn active_chat(&self) -> Option<ChannelKey> {
        let surface = self.surface.get();
        self.chat_windows
            .iter()
            .find(|(_, c)| c.window.handle().is_some_and(|h| h.window_id() == surface))
            .map(|(key, _)| key.clone())
            .or_else(|| self.main_chat())
    }

    /// The chats on screen: the main window's (unless it has its own window) and those in
    /// windows of their own.
    pub fn shown_chats(&self) -> Vec<ChannelKey> {
        let mut shown: Vec<ChannelKey> = self.chat_windows.keys().cloned().collect();
        if let Some(open) = self.open_channel()
            && !self.chat_in_window(&open)
        {
            shown.push(open);
        }
        shown.extend(self.thread_pane());
        shown
    }

    /// Whether I am looking at `key`'s chat: it shows in a window that has the focus.
    pub fn chat_watched(&self, key: &ChannelKey) -> bool {
        match self.chat_windows.get(key) {
            Some(state) => state.active,
            None => {
                self.focused
                    && (self.open_channel().as_ref() == Some(key)
                        || self.thread_pane().as_ref() == Some(key))
            }
        }
    }

    /// Whether any window of Hermes has the focus.
    pub fn any_window_focused(&self) -> bool {
        self.focused || self.chat_windows.values().any(|c| c.active)
    }

    /// Opens `key`'s chat in a window of its own; a chat that has one brings it to the front.
    pub fn open_chat_window(
        &mut self,
        key: ChannelKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.config.general.experimental_windows {
            return;
        }
        if let Some(state) = self.chat_windows.get(&key) {
            if let Some(handle) = state.window.handle() {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                });
            }
            return;
        }
        // Voice channels hold no messages (#85).
        let title = {
            let store = self.core.store();
            let Some(s) = store.instance(&key.0) else {
                return;
            };
            let Some(c) = s.channel(key.1) else {
                return;
            };
            if !c.kind.has_messages() {
                return;
            }
            let name = view::channel_title(s, c);
            match s.space_of(key.1).and_then(|id| s.spaces.get(&id)) {
                Some(space) => format!("{name} | {}", space.space.name),
                None => name,
            }
        };
        if self.open_channel().as_ref() == Some(&key) {
            self.remember_draft(&key, cx);
        }
        self.chat_view(&key, window, cx);
        self.chat_windows.insert(
            key.clone(),
            ChatWindowState {
                window: ExtraWindow::Opening,
                active: false,
            },
        );
        self.update_visible_channels();
        self.sync_rows(&key);
        let core = self.core.clone();
        let load = key.clone();
        let (inst, channel) = key.clone();
        self.run(
            cx,
            async move { core.open_channel(&inst, channel).await },
            move |this, result, _, cx| {
                if let Some(view) = this.chats.get_mut(&load) {
                    view.load_failed = result.is_err();
                }
                this.sync_rows(&load);
                this.mark_open_read(cx);
                cx.notify();
            },
        );
        let shell = cx.entity().downgrade();
        let app = hermes_client_core::profile::PROFILE.title;
        let title = format!("{title} - {app}");
        cx.defer(move |cx| open_chat_window(shell, key, title, cx));
        self.save_chat_windows(cx);
        cx.notify();
    }

    /// Closes `key`'s own window: the chat shows in the main window again.
    pub fn bring_chat_back(&mut self, key: &ChannelKey, cx: &mut Context<Self>) {
        let Some(state) = self.chat_windows.remove(key) else {
            return;
        };
        if let Some(handle) = state.window.handle() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        self.after_chat_window(cx);
    }

    /// A chat window opened, closed or changed focus: what is watched follows.
    fn after_chat_window(&mut self, cx: &mut Context<Self>) {
        self.core.set_app_focused(self.any_window_focused());
        self.update_visible_channels();
        self.save_chat_windows(cx);
        cx.notify();
    }

    /// A chat window got or lost the focus.
    fn chat_window_activation(&mut self, key: &ChannelKey, active: bool, cx: &mut Context<Self>) {
        let Some(state) = self.chat_windows.get_mut(key) else {
            return;
        };
        state.active = active;
        self.core.set_app_focused(self.any_window_focused());
        if active {
            self.mark_open_read(cx);
        } else if !self.any_window_focused() {
            // What was just read reaches the server before the app may be closed.
            let core = self.core.clone();
            self.runtime
                .spawn(async move { core.flush_read_marks().await });
        }
        cx.notify();
    }

    /// Closes the chat windows when the setting goes off, and those whose channel is gone.
    pub fn sync_chat_windows(&mut self, cx: &mut Context<Self>) {
        if self.chat_windows.is_empty() {
            return;
        }
        let gone: Vec<ChannelKey> = {
            let on = self.config.general.experimental_windows;
            let store = self.core.store();
            self.chat_windows
                .keys()
                .filter(|(inst, channel)| {
                    !on || store
                        .instance(inst)
                        .is_some_and(|s| s.me.is_some() && s.channel(*channel).is_none())
                        || !self.core.instance_ids().iter().any(|i| i == inst)
                })
                .cloned()
                .collect()
        };
        for key in gone {
            self.remember_draft(&key, cx);
            self.bring_chat_back(&key, cx);
        }
    }

    /// Keeps which chats have windows of their own, so they open again with Hermes.
    fn save_chat_windows(&mut self, cx: &mut Context<Self>) {
        let open: Vec<String> = self
            .chat_windows
            .keys()
            .map(|(inst, channel)| format!("{inst}/{}", channel.0))
            .collect();
        if self.config.general.chat_windows != open {
            self.set_config(|c| c.general.chat_windows = open, cx);
        }
    }

    /// Opens again the chat windows that were open when Hermes closed, once their accounts are
    /// there.
    pub fn reopen_chat_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.config.general.experimental_windows || self.chat_windows_reopened {
            return;
        }
        let wanted: Vec<ChannelKey> = self
            .config
            .general
            .chat_windows
            .iter()
            .filter_map(|entry| {
                let (inst, channel) = entry.rsplit_once('/')?;
                Some((inst.to_owned(), Id(channel.parse().ok()?)))
            })
            .collect();
        let ready = {
            let store = self.core.store();
            wanted
                .iter()
                .all(|(inst, _)| store.instance(inst).is_none_or(|s| s.me.is_some()))
        };
        if !ready {
            return;
        }
        self.chat_windows_reopened = true;
        for key in wanted {
            let exists = {
                let store = self.core.store();
                store
                    .instance(&key.0)
                    .is_some_and(|s| s.channel(key.1).is_some())
            };
            if exists {
                self.open_chat_window(key, window, cx);
            }
        }
        self.save_chat_windows(cx);
    }

    /// The main window's chat page while that chat is in a window of its own.
    pub fn render_chat_elsewhere(&self, key: &ChannelKey, cx: &mut Context<Self>) -> AnyElement {
        let back = key.clone();
        let front = key.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .text_color(theme::text_secondary())
            .child("This chat is in its own window.")
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        crate::ui::Button::new("chat-show-window", "Show it")
                            .on_click(move |this, window, cx| {
                                this.open_chat_window(front.clone(), window, cx)
                            })
                            .render(self, cx),
                    )
                    .child(
                        crate::ui::Button::new("chat-bring-back", "Bring it back here")
                            .on_click(move |this, _, cx| {
                                this.bring_chat_back(&back, cx);
                                this.focus_composer = true;
                            })
                            .render(self, cx),
                    ),
            )
            .into_any_element()
    }

    /// A middle click on a chat's row opens it in a window of its own (experimental).
    pub fn with_window_click<E: InteractiveElement>(
        &self,
        element: E,
        key: ChannelKey,
        cx: &mut Context<Self>,
    ) -> E {
        if !self.config.general.experimental_windows {
            return element;
        }
        element.on_mouse_up(
            gpui_kit::MouseButton::Middle,
            cx.listener(move |this, _, window, cx| {
                this.open_chat_window(key.clone(), window, cx);
            }),
        )
    }
}

/// Opens a chat's window, outside any update of the shell.
fn open_chat_window(shell: WeakEntity<Shell>, key: ChannelKey, title: String, cx: &mut App) {
    let config_dir = shell
        .upgrade()
        .and_then(|s| s.read(cx).core.paths().map(|p| p.dir.clone()));
    // One place per chat, kept under its own name (leaked once per chat ever popped out:
    // `window_place` names are `'static`).
    let place: &'static str = Box::leak(format!("chat-{}-{}", key.0, key.1.0).into_boxed_str());
    let options = WindowOptions {
        window_bounds: Some(crate::window_place::open_bounds(
            config_dir.as_deref(),
            place,
            gpui_kit::size(px(520.), px(680.)),
            (320., 300.),
            cx,
        )),
        window_min_size: Some(gpui_kit::size(px(320.), px(300.))),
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
    let window_key = key.clone();
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        crate::theme::scale_text(window);
        let handle = window.window_handle();
        cx.new(|cx| {
            crate::window_place::remember(config_dir, place, window, cx);
            if let Some(main) = main.upgrade() {
                cx.observe(&main, |_, _, cx| cx.notify()).detach();
            }
            let active_key = window_key.clone();
            let active_shell = main.clone();
            cx.observe_window_activation(window, move |_, window, cx| {
                let active = window.is_window_active();
                let key = active_key.clone();
                let _ = active_shell.update(cx, |shell, cx| {
                    shell.chat_window_activation(&key, active, cx);
                });
            })
            .detach();
            // Closed by the user: the chat shows in the main window again. Later, as the
            // window can go while the shell is being updated.
            let released = main.clone();
            let released_key = window_key.clone();
            cx.on_release(move |_: &mut ChatWindow, cx| {
                let released = released.clone();
                let key = released_key.clone();
                cx.defer(move |cx| {
                    let _ = released.update(cx, |shell, cx| {
                        if shell.chat_windows.get(&key).and_then(|c| c.window.handle())
                            == Some(handle)
                        {
                            shell.remember_draft(&key, cx);
                            shell.chat_windows.remove(&key);
                            if !shell.quitting {
                                shell.after_chat_window(cx);
                            }
                        }
                        shell.images.forget_window(handle.window_id());
                        shell.end_window(handle.window_id(), cx);
                    });
                });
            })
            .detach();
            ChatWindow {
                shell: main,
                key: window_key,
                title,
                focused_once: false,
            }
        })
    });
    let _ = shell.update(cx, |shell, cx| {
        let opening = shell
            .chat_windows
            .get(&key)
            .is_some_and(|c| matches!(c.window, ExtraWindow::Opening));
        match opened {
            Ok((handle, _)) if opening => {
                shell.images.add_window(handle.window_id());
                if let Some(state) = shell.chat_windows.get_mut(&key) {
                    state.window = ExtraWindow::Open(handle);
                }
            }
            // Brought back while it opened.
            Ok((handle, _)) => {
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
            Err(err) => {
                shell.chat_windows.remove(&key);
                shell.after_chat_window(cx);
                shell.error(format!("could not open a window: {err}"), cx);
            }
        }
        cx.notify();
    });
}
