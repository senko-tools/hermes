//! The status line, the notices over the content, and "copied" on buttons.

use super::*;

/// How long a copy button says "Copied".
pub(super) const COPIED_FOR: Duration = Duration::from_millis(1200);

impl Shell {
    pub fn show_status(&mut self, text: String, level: Level, cx: &mut Context<Self>) {
        self.status_serial += 1;
        let serial = self.status_serial;
        self.cancel_closing("status");
        self.status = Some(Status {
            text,
            level,
            serial,
        });
        if matches!(level, Level::Info | Level::Success) {
            cx.spawn(async move |this, cx| {
                let seconds = INFO_SECONDS.load(std::sync::atomic::Ordering::Relaxed);
                cx.background_executor()
                    .timer(Duration::from_secs(seconds))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.status.as_ref().is_some_and(|s| s.serial == serial) {
                        this.close_later("status", |s| s.status = None, cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub fn info(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.show_status(text.into(), Level::Info, cx);
    }

    /// Something asked for went through.
    pub fn success(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.show_status(text.into(), Level::Success, cx);
    }

    pub fn warn(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.show_status(text.into(), Level::Warning, cx);
    }

    pub fn error(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        tracing::warn!("{text}");
        self.show_status(text, Level::Error, cx);
    }

    /// A bot could not be used. When its owner has a new device, asks about that instead.
    pub fn bot_error(
        &mut self,
        inst: &str,
        err: &hermes_client_core::CoreError,
        cx: &mut Context<Self>,
    ) {
        match err {
            hermes_client_core::CoreError::NewOwnerDevice { owner, .. } => {
                let target = crate::menu_entries::Target::Member(inst.to_owned(), None, *owner);
                self.confirm = Some((target, crate::menu_entries::Action::TrustDevices));
                cx.notify();
            }
            err => self.error(err.to_string(), cx),
        }
    }

    /// Puts text on the clipboard; `what` names it for the status line.
    pub fn copy(&mut self, text: String, what: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
        self.success(format!("{what} copied"), cx);
    }

    /// The same from a copy button named `button`: it says "Copied" for a moment.
    pub fn copy_from(
        &mut self,
        button: impl Into<String>,
        text: String,
        what: &str,
        cx: &mut Context<Self>,
    ) {
        self.copy(text, what, cx);
        self.flash_copied(button.into(), cx);
    }

    /// The copy button `button` says "Copied" for [`COPIED_FOR`].
    pub(super) fn flash_copied(&mut self, button: String, cx: &mut Context<Self>) {
        self.copied = Some(button.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied.as_deref() == Some(button.as_str()) {
                    this.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Copies `text` from a copy button named `button` without a status line (the button
    /// shows it worked): an error's own copy button must not replace the error.
    pub fn copy_quietly(&mut self, button: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
        self.flash_copied(button, cx);
    }

    /// A copy button's label: `label`, or "Copied" just after it was used.
    pub fn copy_label(&self, button: &str, label: &'static str) -> &'static str {
        if self.copied.as_deref() == Some(button) {
            "Copied"
        } else {
            label
        }
    }

    /// The status line, as a notice.
    pub(super) fn status_notice(&self, cx: &mut Context<Self>) -> Option<Notice> {
        let status = self.status.as_ref()?;
        let severity = match status.level {
            Level::Info => Severity::Info,
            Level::Success => Severity::Success,
            Level::Warning => Severity::Warning,
            Level::Error => Severity::Error,
        };
        let serial = status.serial;
        let text = if matches!(status.level, Level::Info | Level::Success) {
            div().child(status.text.clone())
        } else {
            // Warnings and errors can be selected and copied (#18).
            crate::ui::error_text(self, format!("status-{serial}"), status.text.clone(), cx)
        };
        let notice = Notice::new(format!("status-{serial}"), severity, text)
            .words(status.text.clone())
            .dismiss(
                crate::ui::tip_button(self, "status-dismiss", assets::CLOSE, "Dismiss", cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_later("status", |s| s.status = None, cx);
                    })),
            )
            .leaving(crate::modal::closing("status"));
        // An info line goes by itself: a thin bar runs out until it does.
        Some(if matches!(status.level, Level::Info | Level::Success) {
            let seconds = INFO_SECONDS
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(1);
            notice.countdown(Duration::from_secs(seconds))
        } else {
            notice
        })
    }

    /// Every notice that shows now, over the top of the content area (#61): an incoming call,
    /// the open chat's connection, the status line, then an update.
    pub fn render_notices(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut notices = Vec::new();
        notices.extend(self.call_notice(cx));
        notices.extend(self.view_as_notice(cx));
        if let Page::Chat(inst, _) = &self.page {
            notices.extend(self.connection_notice(inst, cx));
        }
        notices.extend(self.status_notice(cx));
        notices.extend(self.download_notices(cx));
        notices.extend(self.crash_notice(cx));
        notices.extend(
            self.update_notice(cx)
                .or_else(|| self.newer_server_notice(cx)),
        );
        crate::notice::stack(notices, self.notice_height.clone())
    }

    /// How far down the notices reach in the content area, in unscaled pixels: 0 with none.
    pub fn notices_bottom(&self) -> f32 {
        self.notice_height.get()
    }
}
