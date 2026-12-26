//! Entries of a page's navigation column.

use super::*;

/// An entry of a page's navigation column (settings tabs, server settings tabs). The caller
/// adds what a click does.
pub fn nav_item(
    shell: &Shell,
    glyph: &str,
    name: &str,
    selected: bool,
    id: String,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let hover = SharedString::from(format!("{id}-hover"));
    let hovered = shell.is_hovered(&hover);
    // The chosen tab's background flows out of the last one and into the new one.
    let pill = div()
        .absolute()
        .inset_0()
        .rounded(theme::row_radius())
        .with_spring(
            SharedString::from(format!("{id}-pill")),
            spring(if selected { 1. } else { 0. }),
            |d, t| {
                let t = t.clamp(0., 1.);
                // It grows from the left edge as it fills in.
                d.bg(theme::alpha(theme::selected(), t))
                    .right(gpui_kit::relative(0.3 * (1. - t)))
            },
        );
    // Under the pointer the text and icon turn accent; the chosen one keeps its own colours.
    let glyph = glyph.to_owned();
    let name = SharedString::from(name.to_owned());
    let says = name.clone();
    let label = div().flex().items_center().gap(px(8.)).with_spring(
        SharedString::from(format!("{id}-text")),
        spring(state(hovered, selected)),
        move |d, t| {
            let t = t.clamp(0., 2.);
            let hover = t.min(1.);
            let chosen = (t - 1.).max(0.);
            let text = theme::mix(theme::text_secondary(), theme::accent(), hover);
            let glyph_color = theme::mix(theme::text_tertiary(), theme::accent(), hover);
            d.text_color(theme::mix(text, theme::text(), chosen))
                .child(icon(
                    &glyph,
                    18.,
                    theme::mix(glyph_color, theme::text_tertiary(), chosen),
                ))
                .child(name.clone())
        },
    );
    let id = SharedString::from(id);
    let row = div()
        .id(id.clone())
        .named(gpui_kit::Role::Tab, says)
        .aria_selected(selected)
        .relative()
        .child(pill)
        .flex()
        .flex_shrink_0()
        .items_center()
        .h(px(34.))
        .px(px(8.))
        .rounded(theme::row_radius())
        .cursor_pointer()
        .text_size(theme::body_size())
        .on_hover(shell.track_hover(hover, cx))
        .child(label);
    tab_stop(row, shell, &id, cx)
}

/// "‹ Back": a line that goes back, its arrow and text turning accent under the pointer and
/// fading back. The caller sets its size and adds the click.
pub fn back_link(
    shell: &Shell,
    id: &'static str,
    label: impl IntoElement,
    icon_size: f32,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let hot = shell.is_hovered(id);
    let rest = theme::text_tertiary();
    let link = div()
        .id(id)
        .named(gpui_kit::Role::Button, "Back")
        .flex()
        .items_center()
        .cursor_pointer()
        .text_color(rest)
        .on_hover(shell.track_hover(id, cx))
        .child(tint(
            icon(crate::assets::ARROW_LEFT, icon_size, rest),
            format!("{id}-icon"),
            hot,
            rest,
            theme::accent(),
        ))
        .child(tint(
            div().flex_1().min_w_0().truncate().child(label),
            format!("{id}-text"),
            hot,
            rest,
            theme::accent(),
        ));
    quiet_tab_stop(link, shell, &id.into(), cx)
}
