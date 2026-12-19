//! The voice overlay: a small window that stays on top of other apps (borderless and windowed
//! games, not exclusive fullscreen ones) and shows who is in the call and who speaks, with mute,
//! deafen and leave. Clicks can go through it to the app under it; a global key turns that on and
//! off, as a window that lets clicks through cannot be clicked to stop it.
//!
//! Like the share pop-out it is only its content: no title bar, dragged by the call's name.

use gpui_kit::{
    App, MouseButton, WeakEntity, WindowBackgroundAppearance, WindowKind, WindowOptions,
};

use super::*;
use crate::shell::surface::ExtraWindow;

/// The overlay's width, and its height is its rows'.
const WIDTH: f32 = 240.;
const HEADER: f32 = 28.;
const ROW: f32 = 26.;
const PAD: f32 = 8.;
/// The most people it lists; the rest are counted on one more row.
const MAX_ROWS: usize = 12;

/// What the overlay window holds: it draws the shell's call.
pub struct Overlay {
    shell: WeakEntity<Shell>,
    /// Click-through as last set on the window.
    click_through: Option<bool>,
    /// The height last given to the window.
    height: f32,
}

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            window.remove_window();
            return div().into_any_element();
        };
        let (content, rows, through) = shell.update(cx, |shell, cx| {
            // Its hovers are kept as its own (`shell::surface`).
            shell.begin_window_frame(window);
            shell.render_overlay(cx)
        });
        if self.click_through != Some(through) {
            crate::desktop::window::set_click_through(window, through);
            self.click_through = Some(through);
        }
        let height = overlay_height(rows);
        if (height - self.height).abs() > 0.5 {
            window.resize(size(px(WIDTH), px(height)));
            self.height = height;
        }
        content
    }
}

/// The window's height for `rows` people.
fn overlay_height(rows: usize) -> f32 {
    HEADER + rows.clamp(1, MAX_ROWS + 1) as f32 * ROW + PAD * 2.
}

impl Shell {
    /// Opens or closes the overlay to match the config and the call: open while in a call with
    /// the overlay on.
    pub fn sync_overlay(&mut self, cx: &mut Context<Self>) {
        let wanted =
            self.config.voice.overlay && self.core.voice_channel().is_some() && !self.leaving_voice;
        match (&self.overlay, wanted) {
            (ExtraWindow::Closed, true) => {
                self.overlay = ExtraWindow::Opening;
                let shell = cx.entity().downgrade();
                cx.defer(move |cx| open_overlay(shell, cx));
            }
            (ExtraWindow::Open(handle), false) => {
                let handle = *handle;
                self.overlay = ExtraWindow::Closed;
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
            _ => {}
        }
    }

    /// The global key: clicks go through the overlay, or stop going through.
    pub fn toggle_overlay_click_through(&mut self, cx: &mut Context<Self>) {
        let on = !self.config.voice.overlay_click_through;
        self.set_config(|c| c.voice.overlay_click_through = on, cx);
        cx.notify();
    }

    /// One of the overlay's small buttons.
    fn call_overlay_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        color: gpui_kit::Rgba,
        act: fn(&mut Shell, &mut Context<Shell>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .size(px(22.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            .hover_fill(self, theme::hover(), cx)
            .child(icon(glyph, 14., color))
            .on_click(cx.listener(move |this, _, _, cx| {
                act(this, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// The overlay's content, how many rows it has, and whether clicks go through it.
    fn render_overlay(&mut self, cx: &mut Context<Self>) -> (AnyElement, usize, bool) {
        let through =
            self.config.voice.overlay_click_through && crate::desktop::window::can_click_through();
        let opacity = self.config.voice.overlay_opacity.clamp(0.3, 1.) as f32;
        let Some((inst, channel)) = self.core.voice_channel() else {
            return (div().into_any_element(), 0, through);
        };
        let (title, people) = {
            let store = self.core.store();
            let Some(s) = store.instance(&inst) else {
                return (div().into_any_element(), 0, through);
            };
            let title = s
                .channel(channel)
                .map(|c| view::channel_title(s, c))
                .unwrap_or_else(|| "Voice".into());
            let space = s.space_of(channel);
            let mut occupants: Vec<_> = s
                .voice_states
                .values()
                .filter(|v| v.channel_id == channel)
                .collect();
            occupants.sort_by_key(|v| (v.joined_at, v.user_id));
            let people: Vec<_> = occupants
                .into_iter()
                .map(|v| {
                    (
                        v.user_id,
                        s.display_name(space, v.user_id),
                        v.self_mute || v.server_mute,
                        v.self_deaf || v.server_deaf,
                        self.avatar(&inst, s.user(v.user_id), 18.),
                    )
                })
                .collect();
            (title, people)
        };
        let total = people.len();
        let mut rows: Vec<AnyElement> = people
            .into_iter()
            .take(MAX_ROWS)
            .map(|(user, name, muted, deafened, avatar)| {
                let speaking = self.core.is_speaking(&inst, user);
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(ROW))
                    .text_size(theme::secondary_size())
                    .text_color(if speaking {
                        theme::text()
                    } else {
                        theme::text_secondary()
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .rounded(px(theme::avatar_radius(22.)))
                            .border_2()
                            .child(avatar)
                            .with_spring(
                                SharedString::from(format!("overlay-ring-{user}")),
                                gpui_kit::SpringAnimation::new(ring_spring(speaking)).to(speaking),
                                |d, phase| {
                                    d.border_color(theme::alpha(
                                        theme::speaking(),
                                        phase.0.clamp(0., 1.),
                                    ))
                                },
                            ),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(deafened, |d| {
                        d.child(icon(assets::HEADPHONES_OFF, 13., theme::muted_voice()))
                    })
                    .when(muted && !deafened, |d| {
                        d.child(icon(assets::MIC_OFF, 13., theme::muted_voice()))
                    })
                    .into_any_element()
            })
            .collect();
        if total > MAX_ROWS {
            rows.push(
                div()
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .text_size(theme::caption_size())
                    .text_color(theme::text_tertiary())
                    .child(format!("and {} more", total - MAX_ROWS))
                    .into_any_element(),
            );
        }
        let row_count = rows.len();
        let (mute_icon, mute_color) = if self.core.self_mute() || self.core.self_deaf() {
            (assets::MIC_OFF, theme::muted_voice())
        } else {
            (assets::MIC, theme::icon_color())
        };
        let (deaf_icon, deaf_color) = if self.core.self_deaf() {
            (assets::HEADPHONES_OFF, theme::muted_voice())
        } else {
            (assets::HEADPHONES, theme::icon_color())
        };
        let buttons = [
            self.call_overlay_button(
                "overlay-mute",
                mute_icon,
                mute_color,
                Shell::toggle_mute,
                cx,
            ),
            self.call_overlay_button(
                "overlay-deafen",
                deaf_icon,
                deaf_color,
                Shell::toggle_deafen,
                cx,
            ),
            self.call_overlay_button(
                "overlay-leave",
                assets::HANG_UP,
                theme::danger(),
                Shell::leave_voice,
                cx,
            ),
        ];
        let header = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .h(px(HEADER))
            .child(
                // Dragging the call's name moves the window.
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::caption_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_secondary())
                    .cursor_move()
                    .on_mouse_down(MouseButton::Left, |_, window: &mut Window, _: &mut App| {
                        window.start_window_move();
                    })
                    .child(title),
            )
            .when(!through, |d| d.children(buttons));
        let content = div()
            .size_full()
            .flex()
            .flex_col()
            .px(px(PAD + 2.))
            .py(px(PAD))
            .rounded(px(10.))
            .bg(theme::alpha(theme::background(), opacity))
            .border_1()
            .border_color(theme::alpha(theme::border(), opacity))
            .child(header)
            .children(rows)
            .into_any_element();
        (content, row_count, through)
    }
}

/// Opens the overlay window, outside any update of the shell.
fn open_overlay(shell: WeakEntity<Shell>, cx: &mut App) {
    let config_dir = shell
        .upgrade()
        .and_then(|s| s.read(cx).core.paths().map(|p| p.dir.clone()));
    let mut bounds = crate::window_place::open_bounds(
        config_dir.as_deref(),
        "overlay",
        size(px(WIDTH), px(overlay_height(2))),
        (WIDTH, HEADER),
        cx,
    );
    // Never opened before: the top left of the main screen, not its middle.
    if config_dir
        .as_deref()
        .and_then(|dir| hermes_client_core::window_state::load(dir, "overlay"))
        .is_none()
        && let Some(display) = cx.primary_display()
    {
        let area = display.visible_bounds();
        bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::new(
            area.origin + gpui_kit::point(px(24.), px(24.)),
            size(px(WIDTH), px(overlay_height(2))),
        ));
    }
    let options = WindowOptions {
        window_bounds: Some(bounds),
        titlebar: None,
        // Opening it never takes the focus from the game.
        focus: false,
        kind: WindowKind::PopUp,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some(crate::desktop::APP_ID.into()),
        ..Default::default()
    };
    let main = shell.clone();
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        let id = window.window_handle().window_id();
        cx.new(|cx| {
            crate::window_place::remember(config_dir, "overlay", window, cx);
            // Drawn again when the shell changes (someone speaks, joins or mutes), never on
            // every screen refresh (#60).
            if let Some(main) = main.upgrade() {
                cx.observe(&main, |_, _, cx| cx.notify()).detach();
            }
            // Closed by the system (not by the shell): the overlay stays off.
            let released = main.clone();
            cx.on_release(move |_: &mut Overlay, cx| {
                let released = released.clone();
                cx.defer(move |cx| {
                    let _ = released.update(cx, |shell, cx| {
                        if matches!(shell.overlay, ExtraWindow::Open(_)) {
                            shell.overlay = ExtraWindow::Closed;
                            shell.set_config(|c| c.voice.overlay = false, cx);
                        }
                        shell.end_window(id, cx);
                    });
                });
            })
            .detach();
            Overlay {
                shell: main,
                click_through: None,
                height: 0.,
            }
        })
    });
    let _ = shell.update(cx, |shell, cx| {
        match opened {
            Ok((handle, _)) => {
                shell.overlay = ExtraWindow::Open(handle);
                // The call ended or the overlay was turned off while it opened.
                shell.sync_overlay(cx);
            }
            Err(err) => {
                shell.overlay = ExtraWindow::Closed;
                shell.set_config(|c| c.voice.overlay = false, cx);
                shell.error(format!("could not open the overlay: {err}"), cx);
            }
        }
        cx.notify();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overlay_is_as_tall_as_its_rows_up_to_the_limit() {
        // An empty call still has room for one row, and a big one stops at the limit plus
        // the "and N more" row.
        assert_eq!(overlay_height(0), overlay_height(1));
        assert!(overlay_height(3) > overlay_height(2));
        assert_eq!(overlay_height(50), overlay_height(MAX_ROWS + 1));
        assert_eq!(overlay_height(2), HEADER + 2. * ROW + PAD * 2.);
    }
}
