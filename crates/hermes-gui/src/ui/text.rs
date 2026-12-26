//! Text that acts: links and error lines.

use super::*;

/// An error's text, selectable like any text, with a copy button that shows a check mark for
/// a moment once used. The caller sets the colour and size around it.
pub fn error_text(
    shell: &Shell,
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    cx: &Context<Shell>,
) -> gpui_kit::Div {
    let id: SharedString = id.into();
    let text: SharedString = text.into();
    let button = format!("{id}-copy");
    let copied = shell.copied.as_deref() == Some(button.as_str());
    let glyph = if copied {
        crate::assets::CHECK
    } else {
        crate::assets::COPY
    };
    let tip = if copied { "Copied" } else { "Copy" };
    let copy_text = text.to_string();
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .min_w_0()
        .child(
            div().flex_1().min_w_0().child(
                gpui_kit::component::text::TextView::markdown(
                    SharedString::from(format!("{id}-text")),
                    text,
                )
                .selectable(true),
            ),
        )
        .child(
            tip_button(shell, SharedString::from(button.clone()), glyph, tip, cx).on_click(
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.copy_quietly(button.clone(), copy_text.clone(), cx);
                }),
            ),
        )
}

/// Text that is clicked like a link: the accent colour, underlined under the pointer. For a
/// quiet action next to other text ("Check for updates" by the version, "Codes" under a field)
/// where a button would be too loud. The caller adds `on_click`.
pub fn text_link(
    shell: &Shell,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let id = id.into();
    let label = label.into();
    let link = div()
        .id(id.clone())
        .named(gpui_kit::Role::Link, label.clone())
        .flex_shrink_0()
        .cursor_pointer()
        .text_color(theme::accent())
        .hover(|d| d.underline())
        .child(label);
    tab_stop(link, shell, &id, cx)
}
