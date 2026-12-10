//! How a sidebar row looks: badges, its lit state and pill, its reach and how rows come in.

use super::*;

/// A row without a hover look: the caller gives it one (gpui allows one per element).
pub(super) fn bare_row(id: impl Into<SharedString>, selected: bool, height: f32) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(8.))
        .h(px(height))
        .px(px(8.))
        .rounded(theme::row_radius())
        .text_size(theme::body_size())
        .cursor_pointer()
        .text_color(if selected {
            theme::text()
        } else {
            theme::text_secondary()
        })
}

pub(super) fn count_badge(count: u32) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .min_w(px(18.))
        .h(px(18.))
        .px(px(4.))
        .rounded(px(9.))
        .bg(theme::danger())
        .text_color(theme::on_accent())
        .text_size(theme::caption_size())
        .child(count.to_string())
}

pub(super) fn unread_dot() -> Div {
    div()
        .flex_shrink_0()
        .size(px(8.))
        .rounded(px(4.))
        .bg(theme::text())
}

/// A row's unread dot or mention count.
pub(super) fn badge_element(badge: Badge, counts: bool, dots: bool) -> Option<Div> {
    if badge.mentions > 0 && counts {
        Some(count_badge(badge.mentions))
    } else if (badge.unread || badge.mentions > 0) && dots {
        Some(unread_dot())
    } else {
        None
    }
}

/// The key a badge's pop plays under: a new one when it appears or its count changes.
pub(super) fn badge_key(id: &str, badge: Badge, counts: bool) -> String {
    if badge.mentions > 0 && counts {
        format!("badge-{id}-{}", badge.mentions)
    } else {
        format!("badge-{id}-dot")
    }
}

/// How a sidebar row looks in a state: the bar on its left edge and its backgrounds.
#[derive(Clone, Copy, Debug)]
pub struct RowState {
    /// Which state: the colours crossfade when it changes.
    pub(super) name: &'static str,
    pub(super) bar: gpui_kit::Rgba,
    pub(super) background: gpui_kit::Rgba,
    pub(super) hover: gpui_kit::Rgba,
}

impl RowState {
    /// What a row inside a highlighted block shows under the pointer, over the block's fill: the
    /// state's own hover, or where a theme gives it the same colour as the fill, a light wash of
    /// the bar's colour, so it always shows and stays on the block's hue.
    pub fn block_hover(&self) -> gpui_kit::Rgba {
        if self.hover == self.background {
            theme::alpha(self.bar, 0.12)
        } else {
            self.hover
        }
    }

    /// `None`: a plain row. The states are in order of what matters most.
    pub(super) fn of(selected: bool, connected: bool, badge: Badge) -> Option<RowState> {
        if selected {
            Some(RowState {
                name: "selected",
                bar: theme::row_selected_bar(),
                background: theme::row_selected_bg(),
                hover: theme::row_selected_hover(),
            })
        } else if connected {
            Some(RowState {
                name: "connected",
                bar: theme::row_connected_bar(),
                background: theme::row_connected_bg(),
                hover: theme::row_connected_hover(),
            })
        } else if badge.mentions > 0 {
            Some(RowState {
                name: "mention",
                bar: theme::row_mention_bar(),
                background: theme::row_mention_bg(),
                hover: theme::row_mention_hover(),
            })
        } else if badge.unread {
            Some(RowState {
                name: "unread",
                bar: theme::row_unread_bar(),
                background: theme::row_unread_bg(),
                hover: theme::row_unread_hover(),
            })
        } else {
            None
        }
    }
}

/// Key of the crossfade from `from` to `to`: a new one each time the state changes.
pub(super) fn tint_key(row: &str, part: &str, from: RowState, to: RowState) -> SharedString {
    SharedString::from(format!("{row}-{part}-{}-{}", from.name, to.name))
}

/// The bar on a highlighted row's left edge. It grows out from its middle when the row lights
/// up; going from one highlighted state to another only crossfades its colour from `from`.
pub(super) fn state_bar(row: &str, state: RowState, from: RowState) -> impl IntoElement {
    use gpui_kit::{Animation, AnimationExt as _, ease_out_quint, relative};
    div()
        .absolute()
        .left_0()
        .w(theme::indicator_width())
        .child(div().size_full().with_animation(
            tint_key(row, "bar-tint", from, state),
            Animation::new(theme::fade() * 2).with_easing(ease_out_quint()),
            move |d, t| d.bg(theme::mix(from.bar, state.bar, t)),
        ))
        .with_animation(
            SharedString::from(format!("{row}-bar")),
            Animation::new(theme::fade() * 2).with_easing(ease_out_quint()),
            |d, t| {
                let inset = relative(0.5 * (1. - t));
                d.top(inset).bottom(inset)
            },
        )
}

/// A highlighted row's background, under its content. It fades in when the row lights up and
/// crossfades from `from` when the state changes; `hover`: it shows the state's hover colour
/// under the pointer.
pub(super) fn state_fill(
    row: &str,
    state: RowState,
    from: RowState,
    hover: bool,
) -> impl IntoElement {
    use gpui_kit::{Animation, AnimationExt as _, ease_out_quint};
    div()
        .absolute()
        .inset_0()
        .child(
            div()
                .size_full()
                .when(hover, |d| d.hover(move |d| d.bg(state.hover)))
                .with_animation(
                    tint_key(row, "fill-tint", from, state),
                    Animation::new(theme::fade() * 2).with_easing(ease_out_quint()),
                    move |d, t| d.bg(theme::mix(from.background, state.background, t)),
                ),
        )
        .with_animation(
            SharedString::from(format!("{row}-fill")),
            Animation::new(theme::fade() * 2).with_easing(ease_out_quint()),
            |d, t| d.opacity(t),
        )
}

/// How far a highlighted row reaches left, into the list's padding, so its bar sits on the
/// rail's border line. `0` with the sidebar on the right, where the rail is on the other side.
pub(super) const LIST_PAD: f32 = 8.;

/// A highlighted row or block reaching `reach` left past the list's padding: its left corners
/// go square against the border, and `indent` plus `reach` move into its padding so its content
/// stays where it was.
pub(super) fn reach_left<E: Styled>(element: E, reach: f32, indent: f32, pad: f32) -> E {
    if reach <= 0. {
        return if indent > 0. {
            element.ml(px(indent))
        } else {
            element
        };
    }
    element
        .ml(px(-reach))
        .pl(px(pad + reach + indent))
        .rounded_tl(px(0.))
        .rounded_bl(px(0.))
}

/// Between two rows of a category that was just opened.
pub(super) const STAGGER: std::time::Duration = std::time::Duration::from_millis(18);

/// The `n`th row of a category that was just opened: it fades in and drops into place a moment
/// after the one above it.
pub(super) fn stagger_in(element: AnyElement, key: &str, n: u32) -> AnyElement {
    use gpui_kit::{Animation, AnimationExt as _};
    let delay = STAGGER * n;
    let total = theme::fade() * 2 + delay;
    let ease = gpui_kit::ease_out_quint();
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .child(element)
        .with_animation(
            SharedString::from(format!("{key}-{n}")),
            Animation::new(total),
            move |d, t| {
                let elapsed = total.as_secs_f32() * t - delay.as_secs_f32();
                let local = ease((elapsed / (theme::fade() * 2).as_secs_f32()).clamp(0., 1.));
                d.opacity(local).top(px(-4. * (1. - local)))
            },
        )
        .into_any_element()
}

impl Shell {
    /// A row's badge, as the settings want it shown. It pops in on a spring when it appears and
    /// again when its count changes, and shrinks away when it goes; `id` names the row.
    pub(super) fn badge(&self, id: &str, badge: Badge) -> Option<AnyElement> {
        use gpui_kit::{AnimationExt as _, SpringAnimation};
        let sidebar = &self.config.sidebar;
        let counts = sidebar.show_mention_counts;
        let shown = badge_element(badge, counts, sidebar.show_unread_dots).map(|_| badge);
        let (badge, leaving) = self.outgoing(&format!("badge-{id}"), shown)?;
        let key = if leaving {
            format!("badge-{id}-out")
        } else {
            badge_key(id, badge, counts)
        };
        let mentions = (badge.mentions > 0 && counts).then_some(badge.mentions);
        // A box as tall as the largest badge, so the row never moves while one grows in it.
        Some(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .h(px(18.))
                .with_spring(
                    SharedString::from(key),
                    SpringAnimation::new(crate::theme::paced(CHIP_SPRING))
                        .to(!leaving)
                        .from(leaving),
                    move |d, phase| {
                        let t = phase.0.clamp(0., 1.);
                        let pop = 0.5 + 0.5 * phase.0.max(0.);
                        let badge = match mentions {
                            Some(count) => count_badge(count)
                                .h(px(18. * pop))
                                .min_w(px(18. * pop))
                                .rounded(px(9. * pop)),
                            None => unread_dot().size(px(8. * pop)).rounded(px(4. * pop)),
                        };
                        // Leaving, its room closes with it.
                        let room = if mentions.is_some() { 18. } else { 8. };
                        d.min_w(px(if leaving { room * t } else { room }))
                            .child(badge.opacity(t))
                    },
                )
                .into_any_element(),
        )
    }

    /// The pill a row inside a highlighted block (`state`) shows under the pointer, inset evenly
    /// within the row so the block's bar and edges stay clear. It fades on the hover spring; the
    /// row notes its hover under `key` (`track_hover`) and lays this out first, under its content.
    pub fn block_hover_pill(&self, key: &str, state: RowState) -> AnyElement {
        use gpui_kit::{AnimationExt as _, SpringAnimation};
        let color = state.block_hover();
        div()
            .absolute()
            .top(px(2.))
            .bottom(px(2.))
            .left_0()
            .right_0()
            .rounded(theme::row_radius())
            .with_spring(
                SharedString::from(format!("{key}-pill")),
                SpringAnimation::new(theme::paced(crate::hover::HOVER_SPRING))
                    .to(self.is_hovered(key)),
                move |d, phase| d.bg(theme::alpha(color, phase.0.clamp(0., 1.))),
            )
            .into_any_element()
    }

    /// The state a highlighted row's colours crossfade from (itself when nothing changed), and
    /// notes the one it shows now. A row that isn't highlighted forgets it.
    pub(super) fn tint_from(&self, row: &str, state: Option<RowState>) -> Option<RowState> {
        let mut tints = self.row_tints.borrow_mut();
        let Some(state) = state else {
            tints.remove(row);
            return None;
        };
        let entry = tints.entry(row.to_owned()).or_insert((state, state));
        if entry.1.name != state.name {
            *entry = (entry.1, state);
        }
        Some(entry.0)
    }

    /// How far highlighted rows reach left past the list's padding: to the rail's border line
    /// when the rail is on their left.
    pub(super) fn row_reach(&self) -> f32 {
        if self.config.sidebar.position == hermes_client_core::config::SidebarPosition::Right {
            0.
        } else {
            LIST_PAD
        }
    }
}
