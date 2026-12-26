//! Chips: tags and filters that are on or off.

use super::*;

/// A tag or filter that is on or off, where many can be on: outlined when off, filled with the
/// accent when on. Never in a joined track (one of a few is [`segmented`]). The caller adds what
/// a click does.
pub fn chip(
    shell: &Shell,
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    chosen: bool,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let id = id.into();
    let label = label.into();
    let name = label.clone();
    let hover = SharedString::from(format!("{id:?}-hover"));
    let key = SharedString::from(format!("{id:?}"));
    let to = state(shell.is_hovered(&hover), chosen);
    let face = div()
        .id("face")
        .px(px(10.))
        .py(px(4.))
        .rounded_full()
        .border_1()
        .truncate()
        .child(label)
        .with_spring(
            SharedString::from(format!("{id:?}-chosen")),
            spring(to),
            |d, t| {
                let t = t.clamp(0., 2.);
                // Rest to hover: the outline and text turn accent. Hover to on: it fills in.
                let hover = t.min(1.);
                let fill = (t - 1.).max(0.);
                let text = theme::mix(theme::text_secondary(), theme::accent(), hover);
                let outline = theme::mix(theme::border(), theme::accent(), hover);
                d.bg(theme::alpha(theme::accent(), fill))
                    .border_color(theme::mix(outline, theme::accent(), fill))
                    .text_color(theme::mix(text, theme::on_accent(), fill))
            },
        );
    let chip = div()
        .id(id)
        .named(gpui_kit::Role::Button, name)
        .aria_toggled(chosen.into())
        .rounded_full()
        .cursor_pointer()
        .max_w_full()
        .overflow_hidden()
        .text_size(theme::secondary_size())
        .on_hover(shell.track_hover(hover, cx))
        .child(face);
    quiet_tab_stop(chip, shell, &key, cx)
}
