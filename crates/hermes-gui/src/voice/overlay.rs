//! The voice overlay: the people in the call, listed in a corner of a screen on top of other apps
//! (borderless and windowed games, not exclusive fullscreen ones), with who speaks and who is
//! muted. It has no background, no buttons and no title: clicks always go through it, and it is
//! placed by a corner chosen in Settings, never dragged. Its opacity fades the avatars, names and
//! icons; at 0 % there is no window at all.

use gpui_kit::{App, Bounds, Pixels, WeakEntity, WindowBackgroundAppearance, WindowKind};
use gpui_kit::{WindowOptions, point};
use hermes_client_core::config::{self, OverlayCorner};

use super::*;
use crate::shell::surface::ExtraWindow;

/// How far the overlay keeps from the screen's edges.
const MARGIN: f32 = 16.;
const AVATAR: f32 = 22.;
const ROW: f32 = 30.;
/// The window's width with names, and with avatars only (the avatar, its ring and its badge).
const WIDTH_NAMES: f32 = 220.;
const WIDTH_AVATARS: f32 = AVATAR + 4. + 8.;
/// The most people it lists; the rest are counted on one more row.
const MAX_ROWS: usize = 12;
/// What is behind names and icons when the shadow is on.
const SHADOW: u32 = 0x000000d9;
/// How much of the way to fully opaque the person speaking is lifted: a little, never all.
const SPEAKING_LIFT: f32 = 0.5;

/// What decides where the overlay window is and how big: a change opens it again.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayPlace {
    corner: OverlayCorner,
    screen: String,
    names: bool,
}

impl OverlayPlace {
    fn of(voice: &config::Voice) -> OverlayPlace {
        OverlayPlace {
            corner: voice.overlay_corner,
            screen: voice.overlay_screen.clone(),
            names: voice.overlay_names,
        }
    }
}

/// What the overlay window holds: it draws the shell's call.
pub struct Overlay {
    shell: WeakEntity<Shell>,
    /// Clicks were set to go through the window.
    click_through: bool,
}

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            window.remove_window();
            return div().into_any_element();
        };
        if !self.click_through {
            crate::desktop::window::remove_frame(window);
            crate::desktop::window::set_click_through(window, true);
            self.click_through = true;
        }
        shell.update(cx, |shell, _| {
            // Its hovers are kept as its own (`shell::surface`).
            shell.begin_window_frame(window);
            shell.render_overlay()
        })
    }
}

/// Whether the overlay should be open: turned on, not fully faded out, and in a call.
fn wanted(voice: &config::Voice, in_call: bool) -> bool {
    voice.overlay && voice.overlay_opacity > 0.005 && in_call
}

/// The window's size: room for the longest list, so it never resizes or moves as people come.
fn window_size(names: bool) -> (f32, f32) {
    let width = if names { WIDTH_NAMES } else { WIDTH_AVATARS };
    (width, (MAX_ROWS + 1) as f32 * ROW)
}

/// Where the window's top left goes in `screen` (x, y, width, height) for `corner`.
fn window_origin(
    screen: (f32, f32, f32, f32),
    size: (f32, f32),
    corner: OverlayCorner,
) -> (f32, f32) {
    let (x, y, w, h) = screen;
    let left = matches!(corner, OverlayCorner::TopLeft | OverlayCorner::BottomLeft);
    let top = matches!(corner, OverlayCorner::TopLeft | OverlayCorner::TopRight);
    (
        if left {
            x + MARGIN
        } else {
            x + w - MARGIN - size.0
        },
        if top {
            y + MARGIN
        } else {
            y + h - MARGIN - size.1
        },
    )
}

fn is_right(corner: OverlayCorner) -> bool {
    matches!(corner, OverlayCorner::TopRight | OverlayCorner::BottomRight)
}

/// A row's opacity: the person speaking stands out a little from the rest.
fn row_opacity(opacity: f32, speaking: bool) -> f32 {
    if speaking {
        opacity + (1. - opacity) * SPEAKING_LIFT
    } else {
        opacity
    }
}

fn is_bottom(corner: OverlayCorner) -> bool {
    matches!(
        corner,
        OverlayCorner::BottomLeft | OverlayCorner::BottomRight
    )
}

/// The screens the overlay can be on, for Settings: (the value saved, its name). The first is
/// the main screen, saved as "".
pub fn overlay_screens(cx: &App) -> Vec<(String, String)> {
    let primary = cx.primary_display().map(|d| d.id());
    let mut screens = vec![(String::new(), "Main screen".to_owned())];
    let mut n = 1;
    for display in cx.displays() {
        if Some(display.id()) == primary {
            continue;
        }
        let Ok(uuid) = display.uuid() else { continue };
        n += 1;
        let size = display.bounds().size;
        screens.push((
            uuid.to_string(),
            format!(
                "Screen {n} ({:.0} × {:.0})",
                f32::from(size.width),
                f32::from(size.height)
            ),
        ));
    }
    screens
}

/// The area of the screen saved as `screen` (or of the main screen when it is not there) that the
/// taskbar leaves, so a bottom corner is never under the taskbar.
fn screen_area(screen: &str, cx: &App) -> Option<Bounds<Pixels>> {
    let chosen = (!screen.is_empty())
        .then(|| {
            cx.displays()
                .into_iter()
                .find(|d| d.uuid().is_ok_and(|u| u.to_string() == screen))
        })
        .flatten()
        .or_else(|| cx.primary_display());
    chosen.map(|d| d.visible_bounds())
}

/// `make(color)` with a dark copy of it 1 px right and down behind it, when `shadow` is on.
/// `text` lets it shrink (a name that truncates); an icon keeps its size.
fn shadowed(
    shadow: bool,
    text: bool,
    color: gpui_kit::Rgba,
    make: impl Fn(gpui_kit::Rgba) -> AnyElement,
) -> AnyElement {
    if !shadow {
        return make(color);
    }
    div()
        .relative()
        .when(text, |d| d.min_w_0())
        .when(!text, |d| d.flex_shrink_0())
        .child(
            div()
                .absolute()
                .top(px(1.))
                .left(px(1.))
                .size_full()
                .child(make(gpui_kit::rgba(SHADOW))),
        )
        .child(make(color))
        .into_any_element()
}

impl Shell {
    /// Opens or closes the overlay to match the config and the call, and opens it again where
    /// the settings now place it.
    pub fn sync_overlay(&mut self, cx: &mut Context<Self>) {
        let in_call = self.core.voice_channel().is_some() && !self.leaving_voice;
        let wanted = wanted(&self.config.voice, in_call);
        let place = OverlayPlace::of(&self.config.voice);
        if let ExtraWindow::Open(handle) = &self.overlay
            && (!wanted || self.overlay_place.as_ref() != Some(&place))
        {
            let handle = *handle;
            self.overlay = ExtraWindow::Closed;
            self.overlay_place = None;
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        if wanted && self.overlay.is_closed() {
            self.overlay = ExtraWindow::Opening;
            self.overlay_place = Some(place.clone());
            let shell = cx.entity().downgrade();
            cx.defer(move |cx| open_overlay(shell, place, cx));
        }
    }

    /// The overlay's content: the people, in the chosen corner of the window.
    fn render_overlay(&mut self) -> AnyElement {
        let voice = &self.config.voice;
        let (opacity, corner, names, shadow) = (
            voice.overlay_opacity.clamp(0., 1.) as f32,
            voice.overlay_corner,
            voice.overlay_names,
            voice.overlay_shadow,
        );
        let Some((inst, channel)) = self.core.voice_channel() else {
            return div().into_any_element();
        };
        let people: Vec<_> = {
            let store = self.core.store();
            let Some(s) = store.instance(&inst) else {
                return div().into_any_element();
            };
            let space = s.space_of(channel);
            let mut occupants: Vec<_> = s
                .voice_states
                .values()
                .filter(|v| v.channel_id == channel)
                .collect();
            occupants.sort_by_key(|v| (v.joined_at, v.user_id));
            occupants
                .into_iter()
                .map(|v| {
                    (
                        v.user_id,
                        s.display_name(space, v.user_id),
                        v.self_mute || v.server_mute,
                        v.self_deaf || v.server_deaf,
                        self.avatar(&inst, s.user(v.user_id), AVATAR),
                    )
                })
                .collect()
        };
        let total = people.len();
        let right = is_right(corner);
        let mut rows: Vec<AnyElement> = people
            .into_iter()
            .take(MAX_ROWS)
            .map(|(user, name, muted, deafened, avatar)| {
                let speaking = self.core.is_speaking(&inst, user);
                let state_icon = if deafened {
                    Some(assets::HEADPHONES_OFF)
                } else if muted {
                    Some(assets::MIC_OFF)
                } else {
                    None
                };
                let ring = div()
                    .flex_shrink_0()
                    .rounded(px(theme::avatar_radius(AVATAR + 4.)))
                    .border_2()
                    .when(shadow, |d| {
                        d.shadow(vec![gpui_kit::BoxShadow {
                            color: gpui_kit::hsla(0., 0., 0., 0.6),
                            offset: point(px(0.), px(1.)),
                            blur_radius: px(3.),
                            spread_radius: px(0.),
                            inset: false,
                        }])
                    })
                    .child(avatar)
                    .with_spring(
                        SharedString::from(format!("overlay-ring-{user}")),
                        gpui_kit::SpringAnimation::new(ring_spring(speaking)).to(speaking),
                        |d, phase| {
                            d.border_color(theme::alpha(theme::speaking(), phase.0.clamp(0., 1.)))
                        },
                    );
                let state = |size: f32| {
                    state_icon.map(|glyph| {
                        shadowed(shadow, false, theme::muted_voice(), move |color| {
                            icon(glyph, size, color).into_any_element()
                        })
                    })
                };
                let faded = row_opacity(opacity, speaking);
                if !names {
                    // Avatars only: the mute or deafen icon is a badge on the avatar's corner.
                    return div()
                        .relative()
                        .opacity(faded)
                        .h(px(ROW))
                        .flex()
                        .items_center()
                        .child(ring)
                        .children(state(11.).map(|badge| {
                            div().absolute().bottom(px(1.)).right(px(-4.)).child(badge)
                        }))
                        .into_any_element();
                }
                let text_color = if speaking {
                    theme::text()
                } else {
                    theme::text_secondary()
                };
                let label = shadowed(shadow, true, text_color, |color| {
                    div()
                        .truncate()
                        .text_color(color)
                        .child(name.clone())
                        .into_any_element()
                });
                div()
                    .flex()
                    .items_center()
                    .opacity(faded)
                    .gap(px(7.))
                    .h(px(ROW))
                    .max_w_full()
                    .text_size(theme::secondary_size())
                    .child(ring)
                    .child(label)
                    .children(state(13.))
                    .into_any_element()
            })
            .collect();
        if total > MAX_ROWS {
            let rest = total - MAX_ROWS;
            let more = if names {
                format!("and {rest} more")
            } else {
                format!("+{rest}")
            };
            rows.push(
                div()
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .text_size(theme::caption_size())
                    .opacity(opacity)
                    .child(shadowed(shadow, true, theme::text_secondary(), |color| {
                        div()
                            .text_color(color)
                            .child(more.clone())
                            .into_any_element()
                    }))
                    .into_any_element(),
            );
        }
        // The avatars are always on the left of the names. In a right corner the list, as wide
        // as its longest row, is pushed against the right edge.
        div()
            .size_full()
            .flex()
            .when(right, |d| d.justify_end())
            .when(is_bottom(corner), |d| d.items_end())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .max_w_full()
                    .min_w_0()
                    .children(rows),
            )
            .into_any_element()
    }
}

/// Opens the overlay window at `place`, outside any update of the shell.
fn open_overlay(shell: WeakEntity<Shell>, place: OverlayPlace, cx: &mut App) {
    let (width, height) = window_size(place.names);
    let area = screen_area(&place.screen, cx);
    let origin = area.map_or((MARGIN, MARGIN), |a| {
        window_origin(
            (
                f32::from(a.origin.x),
                f32::from(a.origin.y),
                f32::from(a.size.width),
                f32::from(a.size.height),
            ),
            (width, height),
            place.corner,
        )
    });
    let bounds = Bounds::new(
        point(px(origin.0), px(origin.1)),
        size(px(width), px(height)),
    );
    let options = WindowOptions {
        window_bounds: Some(gpui_kit::WindowBounds::Windowed(bounds)),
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
                        if matches!(shell.overlay, ExtraWindow::Open(h) if h.window_id() == id) {
                            shell.overlay = ExtraWindow::Closed;
                            shell.overlay_place = None;
                            shell.set_config(|c| c.voice.overlay = false, cx);
                        }
                        shell.end_window(id, cx);
                    });
                });
            })
            .detach();
            Overlay {
                shell: main,
                click_through: false,
            }
        })
    });
    let _ = shell.update(cx, |shell, cx| {
        match opened {
            Ok((handle, _)) => {
                shell.overlay = ExtraWindow::Open(handle);
                // The toolkit's root fills every window with the theme's background: the
                // overlay's has none, so the game shows between the names.
                let _ = handle.update(cx, |_, window, cx| {
                    if let Some(Some(root)) = window.root::<gpui_kit::base::Root>() {
                        root.update(cx, |root, cx| {
                            use gpui_kit::Styled as _;
                            root.style().background = Some(gpui_kit::transparent_black().into());
                            cx.notify();
                        });
                    }
                });
                // The call ended, or the overlay was turned off or placed elsewhere, while it
                // opened.
                shell.sync_overlay(cx);
            }
            Err(err) => {
                shell.overlay = ExtraWindow::Closed;
                shell.overlay_place = None;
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
    fn the_overlay_sits_in_its_corner_of_the_screen() {
        // A second screen right of a 1920 wide one.
        let screen = (1920., 0., 2560., 1440.);
        let size = (200., 300.);
        assert_eq!(
            window_origin(screen, size, OverlayCorner::TopLeft),
            (1920. + MARGIN, MARGIN)
        );
        assert_eq!(
            window_origin(screen, size, OverlayCorner::TopRight),
            (1920. + 2560. - MARGIN - 200., MARGIN)
        );
        assert_eq!(
            window_origin(screen, size, OverlayCorner::BottomLeft),
            (1920. + MARGIN, 1440. - MARGIN - 300.)
        );
        assert_eq!(
            window_origin(screen, size, OverlayCorner::BottomRight),
            (1920. + 2560. - MARGIN - 200., 1440. - MARGIN - 300.)
        );
    }

    #[test]
    fn avatars_only_is_a_narrow_window_as_tall_as_the_longest_list() {
        let (names_w, names_h) = window_size(true);
        let (avatars_w, avatars_h) = window_size(false);
        assert!(avatars_w < names_w / 4.);
        assert_eq!(names_h, avatars_h);
        assert_eq!(names_h, (MAX_ROWS + 1) as f32 * ROW);
    }

    #[test]
    fn the_person_speaking_is_a_little_more_opaque() {
        assert_eq!(row_opacity(0.6, false), 0.6);
        let lifted = row_opacity(0.6, true);
        assert!(lifted > 0.7 && lifted < 1.);
        assert_eq!(row_opacity(1., true), 1.);
    }

    #[test]
    fn no_overlay_at_zero_opacity_or_outside_a_call() {
        let mut voice = config::Voice {
            overlay: true,
            ..Default::default()
        };
        assert!(wanted(&voice, true));
        assert!(!wanted(&voice, false));
        voice.overlay_opacity = 0.;
        assert!(!wanted(&voice, true));
        voice.overlay_opacity = 0.01;
        assert!(wanted(&voice, true));
        voice.overlay = false;
        assert!(!wanted(&voice, true));
    }
}
