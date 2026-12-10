//! Buttons with a label.

use super::*;

/// What a [`button`] is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// The main action of a form or dialog: filled accent.
    Primary,
    /// "Change", "Test", "Reset": a subtle filled surface, a shade lighter under the pointer.
    Secondary,
    /// Delete, leave, log out: red text, filling red under the pointer.
    Danger,
}

/// A button with a label. Its colours spring under the pointer like every other control's.
#[allow(clippy::too_many_arguments)]
pub fn button(
    shell: &Shell,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    enabled: bool,
    action: impl Fn(&mut Shell, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let id: SharedString = id.into();
    let label: SharedString = label.into();
    let hover = enabled && hovered(shell, &id);
    let face = div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h_full()
        .px(px(12.))
        .rounded(theme::radius_small())
        .whitespace_nowrap()
        // A light line along the top edge, inside.
        .shadow(vec![shadow(0.07, true, 1., 0., true)])
        .with_spring(
            SharedString::from(format!("{id}-face")),
            spring(if hover { 1. } else { 0. }),
            move |d, t| {
                let t = t.clamp(0., 1.);
                let (bg, text) = button_colors(kind, t);
                // An edge a shade lighter than the face, so it reads as a raised plate.
                d.bg(bg)
                    .border_1()
                    .border_color(theme::mix(bg, text, 0.14))
                    .text_color(text)
                    .child(label.clone())
            },
        );
    let el = div()
        .id(id.clone())
        .flex_shrink_0()
        .h(control_h())
        .rounded(theme::radius_small())
        .text_size(theme::secondary_size())
        .when(enabled, |d| {
            d.shadow(vec![shadow(0.28, false, 1., 2., false)])
                // Pressed, it sinks: the shadow under it goes and the face moves down a pixel.
                .active(|s| s.shadow_none().pt(px(1.)))
        })
        .child(face);
    pressable(el, shell, &id, enabled, Some(act(cx, action)), cx)
}

/// A black or white shadow `y` px down: outside a raised control, or inside it (`inset`) for
/// the light line along its top edge.
fn shadow(alpha: f32, white: bool, y: f32, blur: f32, inset: bool) -> gpui_kit::BoxShadow {
    gpui_kit::BoxShadow {
        color: gpui_kit::hsla(0., 0., if white { 1. } else { 0. }, alpha),
        offset: gpui_kit::point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset,
    }
}

/// A button's fill and text at hover `t` (0 at rest, 1 under the pointer).
fn button_colors(kind: ButtonKind, t: f32) -> (gpui_kit::Rgba, gpui_kit::Rgba) {
    match kind {
        ButtonKind::Primary => (
            theme::mix(theme::button_primary(), theme::button_primary_hover(), t),
            theme::button_primary_text(),
        ),
        ButtonKind::Secondary => (
            theme::mix(
                theme::button_secondary(),
                theme::button_secondary_hover(),
                t,
            ),
            theme::button_secondary_text(),
        ),
        ButtonKind::Danger => (
            theme::mix(
                theme::alpha(theme::button_danger(), 0.12),
                theme::button_danger(),
                t,
            ),
            theme::mix(theme::danger(), theme::button_danger_text(), t),
        ),
    }
}
