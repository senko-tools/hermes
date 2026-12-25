//! The window Hermes shows when `config.toml` can't be read, instead of not starting: which line
//! it is, and a way on. The app itself is not there yet, so this is a small app of its own;
//! "Try again" and "Start without …" start Hermes anew.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::{Context, SharedString, TitlebarOptions, Window, WindowOptions, div, size};
use hermes_client_core::config::{self, ConfigError};

use crate::theme::{self, px};

const WIDTH: f32 = 620.;
const HEIGHT: f32 = 420.;

struct ConfigErrorView {
    path: PathBuf,
    /// The lines "Start without …" would leave out; empty when the file can't be read at all.
    faults: Vec<String>,
    why: SharedString,
    failed: Option<SharedString>,
}

/// Shows `error` until the window is closed. `true`: start Hermes again.
pub fn show(error: ConfigError) -> bool {
    let (path, why, faults) = match error {
        ConfigError::Parse(path, why) => {
            let bytes = std::fs::read(&path).unwrap_or_default();
            let (_, faults) = config::without_errors(&String::from_utf8_lossy(&bytes));
            (path, why, faults)
        }
        ConfigError::Io(path, err) => (path, err.to_string(), Vec::new()),
        ConfigError::InvalidSetting(why) => (PathBuf::new(), why, Vec::new()),
    };
    let again = std::rc::Rc::new(std::cell::Cell::new(false));
    let chosen = again.clone();
    gpui_kit::application()
        .with_assets(crate::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            crate::assets::load_fonts(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            theme::apply_to_kit(cx);
            let bounds = gpui_kit::Bounds::centered(
                None,
                size(gpui_kit::px(WIDTH), gpui_kit::px(HEIGHT)),
                cx,
            );
            let options = WindowOptions {
                window_bounds: Some(gpui_kit::WindowBounds::Windowed(bounds)),
                is_resizable: false,
                titlebar: Some(TitlebarOptions {
                    title: Some(hermes_client_core::profile::PROFILE.title.into()),
                    ..Default::default()
                }),
                app_id: Some(crate::desktop::APP_ID.into()),
                ..Default::default()
            };
            cx.set_global(Again(chosen));
            let opened = gpui_kit::open_window(options, cx, move |_, cx| {
                cx.new(|_| ConfigErrorView {
                    path,
                    faults,
                    why: why.trim_end().to_owned().into(),
                    failed: None,
                })
            });
            if let Err(err) = opened {
                eprintln!("no window for the config error: {err}");
                cx.quit();
            }
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
    again.get()
}

/// Whether to start again once the window is gone.
struct Again(std::rc::Rc<std::cell::Cell<bool>>);
impl gpui_kit::Global for Again {}

fn start_again(cx: &mut gpui_kit::App) {
    cx.global::<Again>().0.set(true);
    cx.quit();
}

impl ConfigErrorView {
    fn repair(&mut self, cx: &mut Context<Self>) {
        match config::repair(&self.path) {
            Ok(_) => start_again(cx),
            Err(err) => {
                self.failed = Some(format!("That didn't work: {err}").into());
                cx.notify();
            }
        }
    }
}

impl Render for ConfigErrorView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faults = self.faults.len();
        let note = match faults {
            0 => "Look at the file, then try again.".to_owned(),
            1 => "Hermes can start without this line. Your accounts and other settings stay, and \
                  the file as it is now is kept as config.broken.toml."
                .to_owned(),
            n => format!(
                "Hermes can start without the {n} lines it can't read. Your other settings stay, \
                 and the file as it is now is kept as config.broken.toml."
            ),
        };
        let path = self.path.clone();
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(
                Button::new("config-open")
                    .cursor_pointer()
                    .label("Open the file")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Err(err) = hermes_client_core::os_open::file(&path) {
                            this.failed = Some(format!("It could not be opened: {err}").into());
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("config-again")
                    .cursor_pointer()
                    .label("Try again")
                    .on_click(|_, _, cx| start_again(cx)),
            )
            .when(faults > 0, |d| {
                d.child(
                    Button::new("config-repair")
                        .cursor_pointer()
                        .primary()
                        .label(if faults == 1 {
                            "Start without this line"
                        } else {
                            "Start without these lines"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.repair(cx))),
                )
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .bg(theme::sidebar())
            .font_family(theme::font())
            .text_color(theme::text())
            .text_size(theme::body_size())
            .child(
                div()
                    .text_size(theme::heading_size())
                    .child("Hermes can't read its settings"),
            )
            .child(
                div()
                    .text_color(theme::text_secondary())
                    .child(self.path.display().to_string()),
            )
            .child(
                div()
                    .id("config-why")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(10.))
                    .rounded(theme::radius_small())
                    .bg(theme::hover())
                    .children(
                        // Each line on its own: the arrow under the fault keeps its place.
                        self.why
                            .lines()
                            .map(|l| div().whitespace_nowrap().child(l.replace(' ', "\u{a0}"))),
                    ),
            )
            .child(
                div()
                    .text_color(theme::text_secondary())
                    .child(self.failed.clone().unwrap_or_else(|| note.into())),
            )
            .child(buttons)
    }
}
