//! Controls used all over the app, built once so they look and move the same everywhere.
//!
//! Rule: a control that changes colour under the pointer notes its hover with
//! [`Shell::track_hover`] and springs to it. gpui's own text-colour `.hover` keeps a stale
//! "hovered" when the control's hover style comes and goes (a chip while it is chosen), so the
//! text stayed the hover colour once it was unchosen. A plain `.hover`
//! that is always attached is fine; one inside `.when(..)` is not, and a test keeps it out.

use gpui_kit::prelude::*;
use gpui_kit::{AnimationExt as _, Context, SharedString, div};

use crate::assets::icon;
use crate::shell::Shell;
use crate::theme::{self, px};

mod button;
mod chip;
mod dropdown;
mod hover_fill;
mod icon_button;
mod list_row;
mod names;
mod nav;
mod radio;
mod segmented;
mod switch;
mod tag;
mod text;
mod text_field;

pub use button::*;
pub use chip::*;
pub use dropdown::*;
pub use hover_fill::{HoverFill, fade_on, fill_key, tint};
pub use icon_button::*;
pub use list_row::*;
pub use names::*;
pub use nav::*;
pub use radio::*;
pub use segmented::*;
pub use switch::*;
pub use tag::*;
pub use text::*;
pub use text_field::TextField;

/// The spring every hover and choice follows.
pub fn spring(to: f32) -> gpui_kit::SpringAnimation<f32> {
    gpui_kit::SpringAnimation::new(theme::paced(crate::hover::HOVER_SPRING)).to(to)
}

/// What an element says when the pointer rests on it: `.tooltip(ui::tip("Copy"))`. One look
/// for every tooltip in the app.
pub fn tip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) -> gpui_kit::AnyView + 'static {
    let text = text.into();
    move |window, cx| gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
}

/// Plays something that appears in place in over `time`, or, while it is `leaving` (see
/// `Shell::outgoing`), out again: the same steps backwards and a quarter quicker. `draw(e, t)`
/// shows it at `t`, 0 gone to 1 there.
pub fn in_out<E: IntoElement + 'static>(
    element: E,
    key: impl Into<SharedString>,
    leaving: bool,
    time: std::time::Duration,
    draw: impl Fn(E, f32) -> E + 'static,
) -> gpui_kit::AnimationElement<E> {
    let key = key.into();
    if leaving {
        element.with_animation(
            SharedString::from(format!("{key}-out")),
            gpui_kit::Animation::new(time * 3 / 4).with_easing(gpui_kit::ease_out_quint()),
            move |e, t| draw(e, 1. - t),
        )
    } else {
        element.with_animation(
            key,
            gpui_kit::Animation::new(time).with_easing(gpui_kit::ease_out_quint()),
            draw,
        )
    }
}

/// Where a control rests: 0 at rest, 1 under the pointer, 2 chosen. One spring between them
/// moves its colours together, so choosing one under the pointer flows on from its hover.
pub fn state(hovered: bool, chosen: bool) -> f32 {
    if chosen {
        2.
    } else if hovered {
        1.
    } else {
        0.
    }
}

/// What a [`Segment`] shows before its label, drawn in its text colour of the moment (it
/// turns `on_accent` as the thumb covers it).
pub type Preview = std::rc::Rc<dyn Fn(gpui_kit::Rgba) -> gpui_kit::AnyElement>;

/// How tall a control is: buttons, dropdowns, segmented tracks.
pub fn control_h() -> gpui_kit::Pixels {
    px(32.)
}

/// What a control does when clicked, or pressed with Space or Enter while focused.
type Act = std::rc::Rc<dyn Fn(&mut gpui_kit::Window, &mut gpui_kit::App)>;

/// A `Shell::track_hover` listener shared by a control drawn again each frame.
type HoverListener = std::rc::Rc<dyn Fn(&bool, &mut gpui_kit::Window, &mut gpui_kit::App)>;

fn act(
    cx: &Context<Shell>,
    action: impl Fn(&mut Shell, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
) -> Act {
    let listener = cx.listener(move |this, _: &(), window, cx| action(this, window, cx));
    std::rc::Rc::new(move |window, cx| listener(&(), window, cx))
}

impl Shell {
    /// The keyboard focus of the control `key`, made the first time it is drawn.
    fn control_focus_handle(
        &self,
        key: &SharedString,
        cx: &gpui_kit::App,
    ) -> gpui_kit::FocusHandle {
        self.control_focus
            .borrow_mut()
            .entry(key.clone())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }
}

/// The keyboard focus ring of the control `key`, fading in and out on the hover spring. It
/// copies `el`'s corners, so they are set first; `outset`: how far out it sits (1 over a
/// control's own clear border). Nothing moves: it is a layer, not a border of `el`.
fn focus_ring(
    mut el: gpui_kit::Stateful<gpui_kit::Div>,
    key: &SharedString,
    on: bool,
    outset: f32,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let radii = el.style().corner_radii.clone();
    if el.style().position.is_none() {
        el = el.relative();
    }
    let mut ring = div()
        .absolute()
        .top(px(-outset))
        .left(px(-outset))
        .right(px(-outset))
        .bottom(px(-outset))
        .border_1()
        .border_color(theme::focus_ring());
    ring.style().corner_radii = radii;
    el.child(fade_on(ring, format!("{key}-ring"), on))
}

/// Lets Tab reach `el` (#31): it shows the focus ring while focused from the keyboard, and
/// Enter or Space click it (gpui does that for focused elements). Only for controls away from
/// the message box: a click focuses them too, which would take the focus from it.
fn tab_stop(
    mut el: gpui_kit::Stateful<gpui_kit::Div>,
    shell: &Shell,
    key: &SharedString,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let focus = shell.control_focus_handle(key, cx);
    let el = if el.style().corner_radii.top_left.is_none() {
        el.rounded(theme::row_radius())
    } else {
        el
    };
    let on = shell.focus_shown.as_ref() == Some(key);
    focus_ring(el.track_focus(&focus), key, on, 0.)
}

/// [`tab_stop`] for what is clicked while writing (icon buttons, list rows, chips): Tab reaches
/// it, but a click leaves the keyboard in the message box.
pub fn quiet_tab_stop(
    el: gpui_kit::Stateful<gpui_kit::Div>,
    shell: &Shell,
    key: &SharedString,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    tab_stop(el, shell, key, cx).on_mouse_down(gpui_kit::MouseButton::Left, |_, window, _| {
        window.prevent_default();
    })
}

/// Makes `el` a control: its pointer, hover, focus ring and what a click or Space/Enter does.
/// A disabled one is drawn at half strength and does nothing.
fn pressable(
    el: gpui_kit::Stateful<gpui_kit::Div>,
    shell: &Shell,
    key: &SharedString,
    enabled: bool,
    action: Option<Act>,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let el = el
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .on_hover(shell.track_hover(SharedString::from(format!("{key}-hover")), cx));
    if !enabled {
        return el.opacity(0.5).cursor_not_allowed();
    }
    let focus = shell.control_focus_handle(key, cx);
    let on = shell.focus_shown.as_ref() == Some(key);
    let el = focus_ring(el.cursor_pointer().track_focus(&focus), key, on, 1.);
    match action {
        Some(action) => {
            let on_key = action.clone();
            el.on_click(move |_, window, cx| action(window, cx))
                .on_key_down(move |event: &gpui_kit::KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                        cx.stop_propagation();
                        on_key(window, cx);
                    }
                })
        }
        None => el,
    }
}

fn hovered(shell: &Shell, key: &SharedString) -> bool {
    shell.is_hovered(&format!("{key}-hover"))
}

/// Where each option of a segmented choice sat (left edge and width inside its track), by
/// control id. Recorded after layout and read on the next frame, the way `channel::grow_in`
/// measures heights, so the thumb knows where to go without an extra redraw.
pub type Spans =
    std::rc::Rc<std::cell::RefCell<std::collections::HashMap<SharedString, Vec<(f32, f32)>>>>;

#[cfg(test)]
mod tests {
    use super::{coverage, thumb_span};

    const SPANS: [(f32, f32); 3] = [(0., 40.), (40., 60.), (100., 30.)];

    #[test]
    fn thumb_sits_on_whole_choices() {
        for (n, span) in SPANS.iter().enumerate() {
            assert_eq!(thumb_span(&SPANS, n as f32), Some(*span));
        }
    }

    #[test]
    fn thumb_blends_neighbours_on_the_way() {
        // Halfway from the first to the second: left edge and width both halfway.
        assert_eq!(thumb_span(&SPANS, 0.5), Some((20., 50.)));
        // A quarter of the way from the second to the third.
        assert_eq!(thumb_span(&SPANS, 1.25), Some((55., 52.5)));
    }

    #[test]
    fn thumb_overshoot_is_held_at_the_ends() {
        assert_eq!(thumb_span(&SPANS, -0.3), Some(SPANS[0]));
        assert_eq!(thumb_span(&SPANS, 2.4), Some(SPANS[2]));
        assert_eq!(thumb_span(&[], 0.), None);
        assert_eq!(thumb_span(&[(5., 10.)], 0.7), Some((5., 10.)));
    }

    #[test]
    fn labels_turn_as_the_thumb_covers_them() {
        let thumb = thumb_span(&SPANS, 0.5).unwrap(); // 20..70
        assert_eq!(coverage(SPANS[0], thumb), 0.5);
        assert_eq!(coverage(SPANS[1], thumb), 0.5);
        assert_eq!(coverage(SPANS[2], thumb), 0.);
        assert_eq!(coverage(SPANS[1], SPANS[1]), 1.);
        assert_eq!(coverage((0., 0.), SPANS[0]), 0.);
    }

    /// gpui's `.hover` keeps a stale state for a text colour whose hover style comes and goes
    /// (see the module docs): no text-colour `.hover` may sit inside a `.when(..)`.
    #[test]
    fn no_text_colour_hovers_that_come_and_go() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let lines: Vec<&str> = text.lines().collect();
                    let indent = |l: &str| l.len() - l.trim_start().len();
                    for (n, line) in lines.iter().enumerate() {
                        if !(line.contains(".hover(") && line.contains("text_color")) {
                            continue;
                        }
                        // On the same line as a `.when(`, or under one opened just above it.
                        let inside_when = line.contains(".when(")
                            || lines[n.saturating_sub(4)..n].iter().any(|above| {
                                above.contains(".when(")
                                    && above.trim_end().ends_with('{')
                                    && indent(above) < indent(line)
                            });
                        if inside_when {
                            found.push(format!("{}:{}", path.display(), n + 1));
                        }
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "use Shell::track_hover instead: {found:#?}"
        );
    }
}
