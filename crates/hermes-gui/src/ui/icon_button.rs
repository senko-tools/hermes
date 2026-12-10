//! Buttons that are only an icon, and the chevron.

use super::*;

/// A fold's chevron (`glyph`, a down-pointing icon the caller styled): it points down while
/// `open` and turns to point right as it folds, on a spring. Server categories and settings
/// groups share it.
pub fn chevron(glyph: gpui_kit::Svg, id: String, open: bool) -> impl IntoElement + use<> {
    glyph.with_spring(
        SharedString::from(id),
        gpui_kit::SpringAnimation::new(theme::paced(gpui_kit::SpringConfig::new(420., 32., 1.)))
            .to(!open),
        |d, phase| {
            d.with_transformation(gpui_kit::Transformation::rotate(gpui_kit::radians(
                -std::f32::consts::FRAC_PI_2 * phase.0,
            )))
        },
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
    div()
        .id(id)
        .relative()
        .flex_shrink_0()
        .size(px(28.))
        .rounded(theme::radius_small())
        .cursor_pointer()
        .on_hover(shell.track_hover(hover, cx))
        .child(face)
}

/// [`icon_button`] that says what it does when hovered.
pub fn tip_button(
    shell: &Shell,
    id: impl Into<gpui_kit::ElementId>,
    glyph: &'static str,
    tip: &'static str,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    icon_button(shell, id, glyph, cx).tooltip(move |window, cx| {
        gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
    })
}
