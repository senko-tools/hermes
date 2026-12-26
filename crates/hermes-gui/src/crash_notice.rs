//! "Hermes closed unexpectedly last time" (#37): the newest crash report, offered once on the
//! next start, with Open report, Copy and Not now. `HERMES_CRASH_TEST=1` makes a debug build
//! crash on purpose, to try it.

use std::path::PathBuf;

use gpui_kit::Context;
use gpui_kit::component::button::Button;
use gpui_kit::prelude::*;

use crate::assets;
use crate::notice::{Notice, Severity};
use crate::shell::Shell;

/// Set to 1, a debug build panics once its window is open.
const CRASH_TEST_ENV: &str = "HERMES_CRASH_TEST";

impl Shell {
    /// Finds a report written since the last start; offered once, so it is marked at once.
    pub fn offer_crash_report(&mut self, cx: &mut Context<Self>) {
        let Some(logs) = self.core.paths().map(|p| p.logs()) else {
            return;
        };
        let offered = self.config.general.crash_offered.clone();
        let Some(report) = hermes_client_core::crash::unoffered_report(&logs, &offered) else {
            return;
        };
        let name = report
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.set_config(|c| c.general.crash_offered = name, cx);
        self.crash_report = Some(report);
    }

    pub fn crash_test(&self) {
        if cfg!(debug_assertions) && std::env::var(CRASH_TEST_ENV).is_ok_and(|v| v == "1") {
            panic!("{CRASH_TEST_ENV}=1: crashing on purpose");
        }
    }

    pub(crate) fn crash_notice(&self, cx: &mut Context<Self>) -> Option<Notice> {
        let report: PathBuf = self.crash_report.clone()?;
        let (open, copy) = (report.clone(), report);
        Some(
            Notice::new(
                "crash-report",
                Severity::Warning,
                "Hermes closed unexpectedly last time. The report helps find out why.",
            )
            .words("Hermes closed unexpectedly last time. The report helps find out why.")
            .button(
                Button::new("crash-open")
                    .cursor_pointer()
                    .label("Open report")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Err(err) = hermes_client_core::os_open::file(&open) {
                            this.error(format!("could not open the report: {err}"), cx);
                        }
                    })),
            )
            .button(
                Button::new("crash-copy")
                    .cursor_pointer()
                    .label("Copy")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match std::fs::read_to_string(&copy) {
                            Ok(text) => {
                                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
                                this.info("Report copied", cx);
                            }
                            Err(err) => this.error(format!("could not read the report: {err}"), cx),
                        }
                    })),
            )
            .dismiss(
                crate::ui::tip_button(self, "crash-dismiss", assets::CLOSE, "Not now", cx)
                    .occlude()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_later("crash-report", |s| s.crash_report = None, cx);
                    })),
            )
            .leaving(crate::modal::closing("crash-report")),
        )
    }
}
