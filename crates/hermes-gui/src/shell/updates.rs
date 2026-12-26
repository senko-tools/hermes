//! Checking for updates, and the notices about a new version or a newer server.

use super::*;

/// Where a "Check for updates" asked by hand is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateCheck {
    Idle,
    Checking,
    /// Nothing newer: said for [`UP_TO_DATE_FOR`], then back to `Idle`.
    UpToDate,
    Failed,
}

/// How often a running Hermes looks for a new version: it can stay in the tray for days.
const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// How long "Up to date" shows on the About page.
pub(super) const UP_TO_DATE_FOR: std::time::Duration = std::time::Duration::from_secs(2);

impl Shell {
    /// Asks now, and says what came of it.
    pub fn check_for_update_now(&mut self, cx: &mut Context<Self>) {
        if self.update_check == UpdateCheck::Checking {
            return;
        }
        self.update_check = UpdateCheck::Checking;
        cx.notify();
        self.run(
            cx,
            hermes_client_core::update::check(env!("CARGO_PKG_VERSION")),
            |this, result, _, cx| {
                match result {
                    Ok(Some(update)) => {
                        this.update_check = UpdateCheck::Idle;
                        this.update_dismissed = false;
                        this.update = Some(update);
                    }
                    Ok(None) => {
                        this.update_check = UpdateCheck::UpToDate;
                        // The About page says it by the version; elsewhere (the newer-server
                        // notice) the status line does.
                        if !this.about_open() {
                            this.success("Hermes is up to date", cx);
                        }
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(UP_TO_DATE_FOR).await;
                            let _ = this.update(cx, |this, cx| {
                                if this.update_check == UpdateCheck::UpToDate {
                                    this.update_check = UpdateCheck::Idle;
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                    Err(err) => {
                        this.update_check = UpdateCheck::Failed;
                        this.error(format!("could not check for updates: {err}"), cx);
                    }
                }
                cx.notify();
            },
        );
    }

    /// Whether the settings show the About page.
    pub(super) fn about_open(&self) -> bool {
        self.settings
            .as_ref()
            .is_some_and(|page| page.tab == crate::settings::Tab::About)
    }

    /// Looks for a new version now and every [`CHECK_EVERY`] (`general.check_for_updates`).
    pub(super) fn watch_for_updates(&mut self, cx: &mut Context<Self>) {
        let undone = hermes_client_core::updater::undone();
        if undone {
            self.error(
                "The new version of Hermes didn't start, so this one is back.",
                cx,
            );
        }
        self.check_for_update(!undone, cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_EVERY).await;
                let checked = this.update(cx, |this, cx| {
                    // Not over a check or an update that is going on.
                    if this.updater.is_none() && this.update_check != UpdateCheck::Checking {
                        this.check_for_update(false, cx);
                    }
                });
                if checked.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn check_for_update(&mut self, on_start: bool, cx: &mut Context<Self>) {
        if !self.config.general.check_for_updates {
            return;
        }
        self.run(
            cx,
            hermes_client_core::update::check(env!("CARGO_PKG_VERSION")),
            move |this, result, window, cx| match result {
                Ok(update) => {
                    // Installed right away when that is wanted and this build can: like Steam,
                    // Hermes opens into the updater. Never later on: it would interrupt.
                    if let Some(found) = &update
                        && on_start
                        && this.config.general.auto_update
                        && hermes_client_core::updater::available()
                    {
                        this.start_update(found.version.clone(), found.url.clone(), window, cx);
                    }
                    if update.is_some() && !this.update_dismissed {
                        this.update = update;
                        cx.notify();
                    }
                }
                Err(err) => tracing::info!("update check failed: {err}"),
            },
        );
    }

    /// "Hermes X is available": clicking it shows what changed (`update_notes`), which has the
    /// Update button.
    pub(super) fn update_notice(&self, cx: &mut Context<Self>) -> Option<Notice> {
        let update = self.update.as_ref()?;
        let text = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(format!("Hermes {} is available", update.version)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .text_color(theme::text_secondary())
                    .child("See what's new")
                    .child(
                        icon(assets::CHEVRON_DOWN, 16., theme::text_tertiary())
                            .with_transformation(gpui_kit::Transformation::rotate(
                                gpui_kit::radians(-std::f32::consts::FRAC_PI_2),
                            )),
                    ),
            );
        Some(
            Notice::new(format!("update-{}", update.version), Severity::Info, text)
                .words(format!(
                    "Hermes {} is available. See what's new",
                    update.version
                ))
                .icon(icon(assets::DOWNLOAD, 16., theme::accent()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.cancel_closing("update-notes");
                    this.update_notes_open = true;
                    cx.notify();
                }))
                .dismiss(
                    crate::ui::tip_button(self, "update-dismiss", assets::CLOSE, "Not now", cx)
                        .occlude()
                        .on_click(cx.listener(|this, _, _, cx| {
                            // Until Hermes starts again, or someone asks.
                            this.update_dismissed = true;
                            this.close_later("update-notice", |s| s.update = None, cx);
                        })),
                )
                .leaving(crate::modal::closing("update-notice")),
        )
    }

    /// A server can do things this build doesn't know: some of it doesn't show until Hermes is
    /// updated.
    pub(super) fn newer_server_notice(&self, cx: &mut Context<Self>) -> Option<Notice> {
        if self.newer_server_dismissed {
            return None;
        }
        let newer = {
            let store = self.core.store();
            store.instances.values().any(|s| s.server_is_newer())
        };
        if !newer {
            return None;
        }
        Some(
            Notice::new(
                "newer-server",
                Severity::Info,
                "A server you use is newer than this Hermes: some things won't show until you \
                 update.",
            )
            .button(
                crate::ui::Button::new("newer-server-check", "Check for update")
                    .on_click(|this, _, cx| this.check_for_update_now(cx))
                    .render(self, cx)
                    .occlude(),
            )
            .dismiss(
                crate::ui::tip_button(self, "newer-server-dismiss", assets::CLOSE, "Not now", cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_later("newer-server", |s| s.newer_server_dismissed = true, cx);
                    })),
            )
            .leaving(crate::modal::closing("newer-server")),
        )
    }
}
