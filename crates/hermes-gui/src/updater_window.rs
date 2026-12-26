//! The updater's window, much like Steam's: a small borderless window, dragged by any part of it,
//! that is the only window while Hermes updates. It says what it is doing, with how much is done
//! and how fast, over a thin bar, and a × in the corner cancels until it installs. The main window
//! hides while it runs and comes back when it is cancelled or fails. It downloads only what
//! changed, or all of Hermes when that can't be had (see `hermes_client_core::updater`).

use crate::ui::Named as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, SharedString, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowControlArea, WindowOptions, div, relative, size,
};
use hermes_client_core::updater::{self, Stage};

use crate::assets::{self, icon};
use crate::shell::Shell;
use crate::theme::{self, px};

/// The window's size, before the UI scale.
const WIDTH: f32 = 420.;
const HEIGHT: f32 = 164.;

pub struct UpdaterView {
    shell: WeakEntity<Shell>,
    /// The main window, shown again from here.
    main: AnyWindowHandle,
    version: String,
    url: String,
    stage: Stage,
    /// The small update could not be had: said until the end.
    full: bool,
    speed: Speed,
}

/// How often the window says something new while numbers run: they stay readable.
const EVERY: Duration = Duration::from_millis(200);

/// Bytes per second, measured over about a second at a time.
#[derive(Default)]
struct Speed {
    since: Option<(Instant, u64)>,
    per_second: Option<u64>,
}

impl Speed {
    fn at(&mut self, now: Instant, done: u64) {
        let Some((start, before)) = self.since.filter(|(_, before)| *before <= done) else {
            // The first bytes, or another download from its start.
            *self = Speed {
                since: Some((now, done)),
                per_second: None,
            };
            return;
        };
        let took = now.duration_since(start).as_secs_f64();
        if took < 1. {
            return;
        }
        let measured = (done - before) as f64 / took;
        let smooth = match self.per_second {
            Some(last) => (last as f64 + measured) / 2.,
            None => measured,
        };
        *self = Speed {
            since: Some((now, done)),
            per_second: Some(smooth as u64),
        };
    }
}

impl UpdaterView {
    fn show(&mut self, stage: Stage) {
        if let Stage::Downloading { done, full, .. } = stage {
            self.full |= full;
            self.speed.at(Instant::now(), done);
        }
        self.stage = stage;
    }
}

/// The updater's window and the work it shows.
pub struct Updater {
    pub window: AnyWindowHandle,
    /// Set by Cancel: the work stops at its next step.
    cancel: Arc<AtomicBool>,
    task: Option<tokio::task::JoinHandle<()>>,
    /// Whether the main window showed when the update started: it shows again only then.
    main_was_visible: bool,
}

/// What the updater is doing.
fn status_line(stage: &Stage) -> String {
    match stage {
        Stage::Checking => "Checking what is new…".into(),
        Stage::Downloading { .. } => "Downloading…".into(),
        Stage::Unpacking { .. } => "Unpacking…".into(),
        Stage::Installing => "Installing…".into(),
        Stage::Restarting => "Starting Hermes…".into(),
        Stage::UpToDate => "Hermes is up to date".into(),
        Stage::Failed(err) => format!("The update failed: {err}"),
    }
}

/// How much of the download is there, and how fast it comes: `12.4 / 45.0 MB, 3.1 MB/s`.
fn amount(stage: &Stage, per_second: Option<u64>) -> Option<String> {
    let Stage::Downloading { done, total, .. } = stage else {
        return None;
    };
    let amount = updater::human_progress(*done, *total);
    Some(match per_second {
        Some(speed) if speed >= 1024 * 1024 => {
            format!("{amount}, {:.1} MB/s", speed as f64 / 1024. / 1024.)
        }
        Some(speed) => format!("{amount}, {} KB/s", speed / 1024),
        None => amount,
    })
}

/// How far along, 0–1. The download is nearly all of it.
fn fraction(stage: &Stage) -> f32 {
    let part = |done: u64, total: u64| (done as f64 / total.max(1) as f64).clamp(0., 1.) as f32;
    match stage {
        Stage::Checking | Stage::Failed(_) => 0.,
        Stage::Downloading { done, total, .. } => part(*done, *total) * 0.9,
        Stage::Unpacking { done, total } => 0.9 + part(*done, *total) * 0.06,
        Stage::Installing => 0.98,
        Stage::Restarting | Stage::UpToDate => 1.,
    }
}

/// Until it installs, the update can still be stopped.
fn cancellable(stage: &Stage) -> bool {
    matches!(
        stage,
        Stage::Checking | Stage::Downloading { .. } | Stage::Unpacking { .. }
    )
}

/// Runs `f` on the shell with the main window, once the updater's window is done handling its
/// event: until then that window can't be closed or replaced.
fn with_shell(
    shell: &WeakEntity<Shell>,
    main: AnyWindowHandle,
    cx: &mut App,
    f: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) {
    let shell = shell.clone();
    cx.defer(move |cx| {
        let _ = cx.update_window(main, move |_, window, cx| {
            let _ = shell.update(cx, |s, cx| f(s, window, cx));
        });
    });
}

impl Render for UpdaterView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::{AnimationExt as _, SpringAnimation};
        let failed = matches!(self.stage, Stage::Failed(_));
        let done = matches!(self.stage, Stage::UpToDate);
        let (shell, main) = (self.shell.clone(), self.main);
        let close = cancellable(&self.stage).then(|| {
            let shell = shell.clone();
            div()
                .id("update-cancel")
                .named(gpui_kit::Role::Button, "Close")
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(theme::radius_small())
                .cursor_pointer()
                .hover(|d| d.bg(theme::hover()))
                .child(icon(assets::CLOSE, 14., theme::text_secondary()))
                .on_click(move |_, _, cx| {
                    with_shell(&shell, main, cx, |s, window, cx| {
                        s.close_updater(window, cx)
                    });
                })
        });
        let buttons = (failed || done).then(|| {
            let row = div().id("update-buttons").occlude().flex().gap(px(8.));
            if done {
                return row.child(
                    Button::new("update-close")
                        .cursor_pointer()
                        .primary()
                        .label("Close")
                        .on_click(move |_, _, cx| {
                            with_shell(&shell, main, cx, |s, window, cx| {
                                s.close_updater(window, cx)
                            });
                        }),
                );
            }
            let page = self.url.clone();
            let (version, url) = (self.version.clone(), self.url.clone());
            row.child(
                Button::new("update-page")
                    .cursor_pointer()
                    .label("Release page")
                    .on_click(move |_, _, _| {
                        let _ = crate::open::url(&page);
                    }),
            )
            .child(
                Button::new("update-retry")
                    .cursor_pointer()
                    .primary()
                    .label("Try again")
                    .on_click(move |_, _, cx| {
                        let (version, url) = (version.clone(), url.clone());
                        with_shell(&shell, main, cx, move |s, window, cx| {
                            s.start_update(version, url, window, cx)
                        });
                    }),
            )
        });
        div()
            .id("updater")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(18.))
            .pt(px(12.))
            .pb(px(16.))
            .bg(theme::sidebar())
            .border_1()
            .border_color(theme::border())
            .font_family(theme::font())
            .text_color(theme::text())
            .text_size(theme::body_size())
            // Dragged by any part that is not a button, like Steam's.
            .window_control_area(WindowControlArea::Drag)
            // 1. The feather, the title and the ×.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .min_h(px(24.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded(theme::radius_small())
                            .bg(theme::accent())
                            .child(icon(assets::FEATHER, 16., theme::rgb_u32(0xffffff))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(format!("Updating Hermes to {}", self.version)),
                    )
                    .children(close),
            )
            // 2. What it is doing.
            .child(
                div()
                    .mt(px(6.))
                    .min_h(px(18.))
                    .flex()
                    .justify_between()
                    .gap(px(12.))
                    .text_size(theme::secondary_size())
                    .text_color(if failed {
                        theme::danger()
                    } else {
                        theme::text_secondary()
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(2)
                            .child(status_line(&self.stage)),
                    )
                    .children(
                        amount(&self.stage, self.speed.per_second)
                            .map(|amount| div().flex_shrink_0().child(amount)),
                    ),
            )
            // 3. The bar.
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(theme::raised())
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .rounded(px(3.))
                            .bg(if failed {
                                theme::danger()
                            } else {
                                theme::accent()
                            })
                            .with_spring(
                                "update-bar",
                                SpringAnimation::new(theme::paced(theme::SPRING_SLIDE))
                                    .to(fraction(&self.stage)),
                                |d, phase| d.w(relative(phase.clamp(0., 1.))),
                            ),
                    ),
            )
            // 4. Why it takes longer.
            .children((self.full && !failed && !done).then(|| {
                div()
                    .text_size(theme::secondary_size())
                    .text_color(theme::text_tertiary())
                    .child("Downloading the whole app this time.")
            }))
            .children(buttons.map(|row| div().mt_auto().flex().justify_end().child(row)))
    }
}

/// The command line the new version starts with: this one's, without a link (already handled)
/// or the updater's own flags.
fn restart_args() -> Vec<std::ffi::OsString> {
    std::env::args_os()
        .skip(1)
        .filter(|a| {
            let a = a.to_string_lossy();
            a != updater::AFTER_FLAG
                && a != updater::FAILED_FLAG
                && !a.to_ascii_lowercase().starts_with("hermes:")
        })
        .collect()
}

impl Shell {
    /// Hides the main window and updates to `version` in the updater's window (a new one, or in
    /// place of the open one). `window` is the main window.
    pub fn start_update(
        &mut self,
        version: String,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Text comes back after the restart, files waiting in a message box do not.
        if self.updater.is_none()
            && let Some((key, _)) = self.chats.iter().find(|(_, view)| view.has_files())
        {
            let title = {
                let store = self.core.store();
                (store.instance(&key.0)).and_then(|s| {
                    Some(hermes_client_core::view::channel_title(
                        s,
                        s.channel(key.1)?,
                    ))
                })
            };
            let title = title.unwrap_or_else(|| "a chat".to_owned());
            self.info(
                format!(
                    "Files are waiting in the message box of {title}. Send or remove them, then \
                     update."
                ),
                cx,
            );
            return;
        }
        let main_was_visible = match self.updater.take() {
            Some(old) => {
                old.cancel.store(true, Ordering::Relaxed);
                if let Some(task) = old.task {
                    task.abort();
                }
                let _ = old.window.update(cx, |_, window, _| window.remove_window());
                old.main_was_visible
            }
            None => self.window_visible,
        };
        let shell = cx.entity().downgrade();
        let main = self.window;
        let scale = theme::scale();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(gpui_kit::px(WIDTH * scale), gpui_kit::px(HEIGHT * scale)),
                cx,
            ))),
            is_resizable: false,
            is_minimizable: false,
            // No title bar (the taskbar still shows the title): the window is dragged by its body.
            titlebar: Some(TitlebarOptions {
                title: Some(SharedString::from(format!("Updating Hermes to {version}"))),
                appears_transparent: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let view_version = version.clone();
        let view_url = url.clone();
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let view = cx.new(|_| UpdaterView {
                shell: shell.clone(),
                main,
                version: view_version,
                url: view_url,
                stage: Stage::Checking,
                full: false,
                speed: Speed::default(),
            });
            // Alt+F4 is the × (refused once it installs).
            let closing = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                let Some(stage) = closing.upgrade().map(|v| v.read(cx).stage.clone()) else {
                    return true;
                };
                if cancellable(&stage) || matches!(stage, Stage::Failed(_) | Stage::UpToDate) {
                    with_shell(&shell, main, cx, |s, window, cx| {
                        s.close_updater(window, cx)
                    });
                    return true;
                }
                false
            });
            view
        });
        let (updater_window, view) = match opened {
            Ok(opened) => opened,
            Err(err) => {
                self.error(format!("could not open the updater: {err}"), cx);
                return;
            }
        };
        if main_was_visible {
            self.hide_window(window, cx);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Stage>();
        let stopped = cancel.clone();
        let task = self.runtime.spawn(async move {
            let send = |stage: Stage| {
                if !stopped.load(Ordering::Relaxed) {
                    let _ = tx.send(stage);
                }
            };
            let work = async {
                send(Stage::Checking);
                let Some(ready) = updater::get(&version, &send).await? else {
                    send(Stage::UpToDate);
                    return Ok(());
                };
                if stopped.load(Ordering::Relaxed) {
                    return Ok(());
                }
                send(Stage::Installing);
                let installed = tokio::task::spawn_blocking(move || {
                    updater::install(&ready.plan, &ready.staging)
                })
                .await
                .map_err(|e| e.to_string())?;
                installed?;
                send(Stage::Restarting);
                Ok::<(), String>(())
            };
            if let Err(err) = work.await {
                tracing::warn!("update failed: {err}");
                send(Stage::Failed(err));
            }
        });
        let view_handle = view.clone();
        cx.spawn(async move |this, cx| {
            while let Some(mut stage) = rx.recv().await {
                // Only the newest of what came meanwhile.
                while let Ok(newer) = rx.try_recv() {
                    stage = newer;
                }
                let restarting = stage == Stage::Restarting;
                let failed = matches!(stage, Stage::Failed(_));
                view_handle.update(cx, |v, cx| {
                    v.show(stage);
                    cx.notify();
                });
                if failed {
                    // The main window comes back beside the error.
                    let _ = cx.update_window(main, |_, window, cx| {
                        let _ = this.update(cx, |s, cx| s.show_main_after_update(window, cx));
                    });
                }
                if restarting {
                    let _ = this.update(cx, |s, cx| {
                        s.save_layout(cx);
                        s.core
                            .flush_read_marks_blocking(crate::desktop_shell::QUIT_FLUSH);
                    });
                    match updater::restart(&restart_args()) {
                        Ok(()) => {
                            cx.update(|cx| cx.quit());
                        }
                        Err(err) => {
                            updater::roll_back();
                            view_handle.update(cx, |v, cx| {
                                v.stage = Stage::Failed(err);
                                cx.notify();
                            });
                            let _ = cx.update_window(main, |_, window, cx| {
                                let _ =
                                    this.update(cx, |s, cx| s.show_main_after_update(window, cx));
                            });
                        }
                    }
                    return;
                }
                cx.background_executor().timer(EVERY).await;
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        self.updater = Some(Updater {
            window: updater_window,
            cancel,
            task: Some(task),
            main_was_visible,
        });
    }

    /// Stops the update (until it installs), closes its window and shows the main window again.
    /// `window` is the main window.
    pub fn close_updater(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_main_after_update(window, cx);
        if let Some(updater) = self.updater.take() {
            updater.cancel.store(true, Ordering::Relaxed);
            if let Some(task) = updater.task {
                task.abort();
            }
            // Fails when the window is closing itself (Alt+F4); it goes anyway.
            let _ = updater
                .window
                .update(cx, |_, window, _| window.remove_window());
        }
        cx.notify();
    }

    /// The main window again, if it showed when the update started.
    fn show_main_after_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .updater
            .as_ref()
            .is_some_and(|updater| updater.main_was_visible)
            && !self.window_visible
        {
            self.show_window(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downloading(done: u64, total: u64) -> Stage {
        Stage::Downloading {
            done: done << 20,
            total: total << 20,
            full: false,
        }
    }

    #[test]
    fn the_amount_has_a_speed_once_it_is_known() {
        let stage = downloading(5, 45);
        assert_eq!(amount(&stage, None).unwrap(), "5.0 / 45.0 MB");
        assert_eq!(
            amount(&stage, Some(3 << 20)).unwrap(),
            "5.0 / 45.0 MB, 3.0 MB/s"
        );
        assert_eq!(
            amount(&stage, Some(300 << 10)).unwrap(),
            "5.0 / 45.0 MB, 300 KB/s"
        );
        assert_eq!(amount(&Stage::Installing, Some(1)), None);
    }

    #[test]
    fn the_speed_is_measured_over_a_second_and_starts_again_with_the_download() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut speed = Speed::default();
        speed.at(start, 1000);
        speed.at(after(500), 9000);
        assert_eq!(speed.per_second, None);
        speed.at(after(2000), 5000);
        assert_eq!(speed.per_second, Some(2000));
        speed.at(after(3000), 9000);
        assert_eq!(speed.per_second, Some(3000));
        speed.at(after(3100), 0);
        assert_eq!(speed.per_second, None);
    }

    #[test]
    fn the_bar_only_goes_forward() {
        let unpacking = |done| Stage::Unpacking { done, total: 10 };
        let stages = [
            Stage::Checking,
            downloading(0, 4),
            downloading(4, 4),
            Stage::Unpacking { done: 0, total: 0 },
            unpacking(5),
            unpacking(10),
            Stage::Installing,
            Stage::Restarting,
        ];
        assert!(stages.iter().is_sorted_by_key(fraction));
    }
}
