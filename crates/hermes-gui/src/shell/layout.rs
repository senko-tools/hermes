//! The panes' widths and what is shown, kept across restarts.

use super::*;

impl Shell {
    pub fn toggle_members(&mut self, cx: &mut Context<Self>) {
        // Hidden: it narrows away first; shown again meanwhile: it widens back.
        let shown = !self.show_members || crate::modal::closing("members-panel");
        if shown {
            self.cancel_closing("members-panel");
            self.show_members = true;
        } else {
            self.close_later("members-panel", |s| s.show_members = false, cx);
        }
        self.set_config(|c| c.sidebar.show_members = shown, cx);
        // The config says it is hidden at once; the panel still shows while it narrows.
        self.show_members = shown || crate::modal::closing("members-panel");
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        let shown = !self.sidebar_visible;
        self.sidebar_visible = shown;
        self.set_config(|c| c.sidebar.visible = shown, cx);
    }

    /// Reads what was open last time from `[[layout]]`. The first channel counts: a layout saved
    /// by the iced client can hold several.
    pub(super) fn restore_layout(&mut self) {
        let restored = self.config.layout.iter().find_map(|table| {
            match table.get("buffer")?.as_str()? {
                "channel" | "voice_room" => {}
                _ => return None,
            }
            let inst = table.get("instance")?.as_str()?.to_owned();
            let channel = Id(table.get("channel")?.as_str()?.parse::<u64>().ok()?);
            let members = table
                .get("members")
                .and_then(toml::Value::as_bool)
                .unwrap_or(true);
            Some((inst, channel, members))
        });
        if let Some((inst, channel, _)) = restored {
            self.restore = Some((inst, channel));
        }
    }

    /// Writes what is open to `[[layout]]` in `config.toml`.
    pub fn save_layout(&mut self, cx: &Context<Self>) {
        if let Some(open) = self.open_channel() {
            self.remember_draft(&open, cx);
        }
        for key in self.chat_windows.keys().cloned().chain(self.thread_pane()) {
            self.remember_draft(&key, cx);
        }
        self.core.save_outbox();
        let mut table = toml::Table::new();
        match &self.page {
            Page::Chat(inst, channel) => {
                table.insert("buffer".into(), "channel".into());
                table.insert("instance".into(), inst.clone().into());
                table.insert("channel".into(), channel.to_string().into());
                table.insert("members".into(), self.show_members.into());
            }
            Page::Voice(inst, channel) => {
                table.insert("buffer".into(), "voice_room".into());
                table.insert("instance".into(), inst.clone().into());
                table.insert("channel".into(), channel.to_string().into());
            }
            Page::Friends | Page::Results(_) => {}
        }
        let tables = if table.is_empty() {
            Vec::new()
        } else {
            vec![toml::Value::Table(table)]
        };
        let value = toml::Value::Array(tables);
        if let Err(err) = self.core.set_setting("layout", &value.to_string()) {
            tracing::error!("layout not saved: {err}");
        }
    }

    /// The sidebar's edge: dragging starts on press, a double-click goes back to the default.
    pub(super) fn render_resize_handle(
        &self,
        on_right: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("sidebar-edge")
            // Over the rows at the edge: a press here resizes, it does not also click them.
            .occlude()
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(6.))
            .when(on_right, |d| d.left(px(-3.)))
            .when(!on_right, |d| d.right(px(-3.)))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, cx| {
                    if event.click_count >= 2 {
                        this.set_config(|c| c.sidebar.width = 240, cx);
                        return;
                    }
                    let width = f32::from(this.config.sidebar.width);
                    this.resizing = Some((event.position.x.as_f32(), width));
                    cx.notify();
                }),
            )
    }

    pub(super) fn resize_to(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some((start, width)) = self.resizing else {
            return;
        };
        let moved = (x - start) / crate::theme::scale();
        if self.resizing_members {
            self.config.sidebar.member_list_width = (width - moved).clamp(180., 420.) as u16;
            cx.notify();
            return;
        }
        if self.resizing_thread {
            self.drag_thread_edge(width - moved);
            cx.notify();
            return;
        }
        let on_right =
            self.config.sidebar.position == hermes_client_core::config::SidebarPosition::Right;
        let new = if on_right {
            width - moved
        } else {
            width + moved
        };
        self.config.sidebar.width = new.clamp(180., 480.) as u16;
        cx.notify();
    }

    pub(super) fn end_resize(&mut self, cx: &mut Context<Self>) {
        if self.resizing.take().is_some() {
            if std::mem::take(&mut self.resizing_members) {
                let width = self.config.sidebar.member_list_width;
                self.set_config(|c| c.sidebar.member_list_width = width, cx);
            } else if std::mem::take(&mut self.resizing_thread) {
                let width = self.config.sidebar.thread_width;
                self.set_config(|c| c.sidebar.thread_width = width, cx);
            } else {
                let width = self.config.sidebar.width;
                self.set_config(|c| c.sidebar.width = width, cx);
            }
        }
    }

    /// The font or scale changed: every message's height with it.
    pub fn remeasure_chats(&self) {
        for view in self.chats.values() {
            view.list.remeasure();
        }
    }
}
