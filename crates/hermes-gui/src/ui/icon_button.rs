//! Buttons that are only an icon, and the chevron.

use super::*;

/// A fold's chevron (`glyph`, a down-pointing icon the caller styled): it points down while
/// `open` and turns to point right as it folds, on a spring. Server categories and settings
/// groups share it.
pub fn chevron(glyph: gpui_kit::Svg, id: String, open: bool) -> impl IntoElement + use<> {
    glyph.with_spring(
        SharedString::from(id),
        gpui_kit::SpringAnimation::new(theme::paced(theme::SPRING_SOFT)).to(!open),
        |d, phase| {
            d.with_transformation(gpui_kit::Transformation::rotate(gpui_kit::radians(
                -std::f32::consts::FRAC_PI_2 * phase.0,
            )))
        },
    )
}

/// A [`chevron`] that turns from `rest` to `to` while `hot`, and back on the hover spring: the
/// `to` copy fades in over the `rest` one (an icon's colour cannot spring under a rotation).
pub fn chevron_tinted(
    glyph: impl Fn(gpui_kit::Rgba) -> gpui_kit::Svg,
    id: String,
    open: bool,
    hot: bool,
    rest: gpui_kit::Rgba,
    to: gpui_kit::Rgba,
) -> gpui_kit::Div {
    div()
        .relative()
        .flex_shrink_0()
        .child(chevron(glyph(rest), id.clone(), open))
        .child(
            div()
                .absolute()
                .inset_0()
                .child(chevron(glyph(to), format!("{id}-hot"), open))
                .with_spring(
                    SharedString::from(format!("{id}-tint")),
                    spring(if hot { 1. } else { 0. }),
                    |d, t| d.opacity(t.clamp(0., 1.)),
                ),
        )
}

/// A small square button holding an icon. Under the pointer a soft background fades in behind
/// the icon and the icon turns accent. The caller adds what a click does.
pub fn icon_button(
    shell: &Shell,
    id: impl Into<gpui_kit::ElementId>,
    glyph: &'static str,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    icon_button_with(
        shell,
        id,
        move |color| icon(glyph, 18., color).into_any_element(),
        cx,
    )
}

/// [`icon_button`] whose icon the caller draws (turned, say), in the colour it is given.
pub fn icon_button_with(
    shell: &Shell,
    id: impl Into<gpui_kit::ElementId>,
    glyph: impl Fn(gpui_kit::Rgba) -> gpui_kit::AnyElement + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let id = id.into();
    let hover = SharedString::from(format!("{id:?}-hover"));
    let key = SharedString::from(format!("{id:?}"));
    let to = if shell.is_hovered(&hover) { 1. } else { 0. };
    // Its own layer, so a background the caller sets (a scrim over video) stays.
    let face = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::radius_small())
        .with_spring(
            SharedString::from(format!("{id:?}-face")),
            spring(to),
            move |d, t| {
                let t = t.clamp(0., 1.);
                d.bg(theme::alpha(theme::hover(), t))
                    .child(glyph(theme::mix(
                        theme::text_secondary(),
                        theme::accent(),
                        t,
                    )))
            },
        );
    let button = div()
        .id(id)
        .role(gpui_kit::Role::Button)
        .relative()
        .flex_shrink_0()
        .size(px(28.))
        .rounded(theme::radius_small())
        .cursor_pointer()
        .on_hover(shell.track_hover(hover, cx))
        .child(face);
    quiet_tab_stop(button, shell, &key, cx)
}

/// [`icon_button`] that says what it does when hovered.
pub fn tip_button(
    shell: &Shell,
    id: impl Into<gpui_kit::ElementId>,
    glyph: &'static str,
    tip: &'static str,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    // Tooltips draw over everything: not while a menu is open.
    icon_button(shell, id, glyph, cx)
        .aria_label(tip)
        .when(shell.menu.is_none(), |d| d.tooltip(crate::ui::tip(tip)))
}
