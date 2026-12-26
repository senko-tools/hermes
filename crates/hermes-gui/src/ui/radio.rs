//! Radio lists: one of several, each with an optional hint.

use super::*;

/// One of several options that each want a line of explanation: rows with a radio dot, a title
/// and an optional hint. The dot fills in when chosen.
pub fn radio_list(
    shell: &Shell,
    id: impl Into<SharedString>,
    options: Vec<(SharedString, Option<SharedString>)>,
    chosen: Option<usize>,
    on_pick: impl Fn(&mut Shell, usize, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Div {
    let id: SharedString = id.into();
    let on_pick = std::rc::Rc::new(on_pick);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .children(options.into_iter().enumerate().map(|(n, (title, hint))| {
            let key = SharedString::from(format!("{id}-{n}"));
            let (name, about) = (title.clone(), hint.clone());
            let hover = hovered(shell, &key);
            let on = chosen == Some(n);
            let dot = div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .size(px(16.))
                .rounded_full()
                .border_2()
                .with_spring(
                    SharedString::from(format!("{key}-dot")),
                    spring(state(hover, on)),
                    |d, t| {
                        let t = t.clamp(0., 2.);
                        let h = t.min(1.);
                        let fill = (t - 1.).max(0.);
                        let ring = theme::mix(theme::text_tertiary(), theme::accent(), h.max(fill));
                        d.border_color(ring)
                            .child(div().size(px(8. * fill)).rounded_full().bg(theme::accent()))
                    },
                );
            let text = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(theme::body_size())
                        .text_color(if on {
                            theme::text()
                        } else {
                            theme::text_secondary()
                        })
                        .child(title),
                )
                .children(hint.map(|hint| {
                    div()
                        .text_size(theme::secondary_size())
                        .text_color(theme::text_tertiary())
                        .child(hint)
                }));
            let face = div()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(8.))
                .py(px(4.))
                .rounded(theme::radius_small())
                .with_spring(
                    SharedString::from(format!("{key}-row")),
                    spring(if hover { 1. } else { 0. }),
                    |d, t| d.bg(theme::alpha(theme::hover(), t.clamp(0., 1.))),
                )
                .child(dot)
                .child(text);
            let on_pick = on_pick.clone();
            let action = act(cx, move |this, window, cx| on_pick(this, n, window, cx));
            pressable(
                div()
                    .id(key.clone())
                    .named(gpui_kit::Role::RadioButton, name)
                    .when_some(about, |d, about| d.aria_description(about))
                    .aria_toggled(on.into())
                    .rounded(theme::radius_small())
                    .child(face),
                shell,
                &key,
                true,
                Some(action),
                cx,
            )
        }))
}
