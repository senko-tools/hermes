//! The icon rail and the sidebar next to it. The rail's top icon is the app icon and opens
//! Friends, with the DMs in the sidebar; the other icons are spaces, each showing its channels.
//! Instances stay out of it unless none is saved or one needs attention; the rest is in the menu
//! of the empty space and in settings.
//!
//! One file per part: `rail`, `rows` (how a row looks), `home`, `channels`, `dragging`,
//! `me_panel`, `connection`.

use crate::ui::Named as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnimationExt as _, AnyElement, Context, Div, DragMoveEvent, FontWeight, SharedString, Stateful,
    div,
};
use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::{ChannelKind, User};
use hermes_client_core::{InstanceId, view};

use crate::assets::{self, icon};
use crate::collapsed::Node;
use crate::drag::{self, Ghost, Item, Kind, Place, RowBox, Shape, Slot};
use crate::menu_entries::Target;
use crate::shell::{Page, Selected, Shell};
use crate::theme::{self, px};
use crate::tree::{self, Badge, Row};
use crate::ui::HoverFill as _;

mod channels;
mod connection;
mod dragging;
mod home;
mod me_panel;
mod rail;
mod rows;
pub use connection::*;
use rail::*;
pub use rows::*;

/// The hover group of channel rows.
const CHANNEL_ROW: &str = "channel-row";

impl Shell {
    /// The rail stays beside the settings pages: a click on it leaves them for what it opens.
    pub(crate) fn close_pages(&mut self, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            self.close_settings(cx);
        }
        if self.open_space_page.is_some() {
            self.close_space_settings(cx);
        }
    }

    pub fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let header = match &self.selected {
            Selected::Space(inst, space) => {
                let store = self.core.store();
                store
                    .instance(inst)
                    .and_then(|s| s.spaces.get(space))
                    .map(|st| (inst.clone(), *space, st.space.name.clone()))
            }
            Selected::Home => None,
        };
        let rows = match self.selected.clone() {
            Selected::Home => self.home_rows(cx),
            Selected::Space(inst, space) => self.space_rows(inst, space, cx),
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::sidebar())
            .children(header.map(|(inst, space, name)| {
                let key = SharedString::from(format!("sidebar-header-{inst}-{space}"));
                let target = Target::Space(inst, space);
                let open = target.clone();
                let header_hot = self.is_hovered("space-header");
                let element = div()
                    .id("space-header")
                    .named(gpui_kit::Role::Button, format!("{name}, server menu"))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .h(px(theme::SIDEBAR_HEADER))
                    .px(px(16.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(theme::border())
                    .cursor_pointer()
                    .group("space-header")
                    .font_weight(FontWeight::BOLD)
                    .text_size(theme::body_size())
                    .text_color(theme::accent_highlight())
                    .on_hover(self.track_hover("space-header", cx))
                    .child(crate::ui::tint(
                        div().min_w_0().truncate().child(name),
                        "space-header-text",
                        header_hot,
                        theme::accent_highlight(),
                        theme::accent(),
                    ))
                    .child(crate::ui::tint(
                        icon(assets::CHEVRON_DOWN, 18., theme::accent_highlight()),
                        "space-header-icon",
                        header_hot,
                        theme::accent_highlight(),
                        theme::accent(),
                    ))
                    .child(div().flex_1())
                    .child(self.popup_trigger())
                    .on_click(cx.listener(
                        move |this, event: &gpui_kit::ClickEvent, window, cx| {
                            this.open_menu_from_click(open.clone(), event.position(), window, cx);
                        },
                    ));
                // Another server's name fades in with its channels.
                let element = crate::ui::quiet_tab_stop(element, self, &"space-header".into(), cx);
                self.with_menu(element, target, cx).with_animation(
                    key,
                    gpui_kit::Animation::new(theme::fade()).with_easing(gpui_kit::ease_out_quint()),
                    |d, t| d.opacity(t),
                )
            }))
            .child(self.sidebar_rows(rows, cx))
    }

    /// The scrolling rows of the sidebar, and the empty space under them.
    fn sidebar_rows(&self, rows: Vec<AnyElement>, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::AnimationExt as _;
        let list = div()
            .id("sidebar-rows")
            .named(gpui_kit::Role::List, "Channels and conversations");
        // A dragged channel lands wherever it is let go over the list: gaps and margins too.
        let list = match &self.selected {
            Selected::Space(inst, space) => self.channel_list_drop(list, inst.clone(), *space, cx),
            Selected::Home => list,
        };
        list.flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(8.))
            .pt(px(8.))
            .gap(px(2.))
            .children(rows)
            .child({
                // Under a server's channels: making more of them. Under the DMs: the
                // instances.
                let empty = div().id("sidebar-empty").flex_1().min_h(px(48.));
                match &self.selected {
                    Selected::Space(inst, space) => {
                        let empty = self.channel_end_drop(empty, cx);
                        self.with_menu(empty, Target::ChannelArea(inst.clone(), *space), cx)
                    }
                    Selected::Home => self.with_instances_menu(empty, cx),
                }
            })
            // Another server's channels fade in.
            .relative()
            .with_animation(
                SharedString::from(format!("sidebar-{:?}", self.selected)),
                gpui_kit::Animation::new(theme::fade()).with_easing(gpui_kit::ease_out_quint()),
                |d, t| d.opacity(t),
            )
    }

    /// Under the rail and the sidebar, across both: the voice panel and the user panel.
    pub fn render_bottom_panels(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut panels: Vec<AnyElement> = self.render_voice_panel(cx).into_iter().collect();
        // Just left: the panel's place closes instead of vanishing.
        if panels.is_empty() && crate::modal::closing("voice-panel") {
            use gpui_kit::AnimationExt as _;
            let height = self.voice_panel_height.get();
            panels.push(
                div()
                    .flex_shrink_0()
                    .bg(theme::footer())
                    .border_t_1()
                    .border_color(theme::border())
                    .with_animation(
                        "voice-panel-out",
                        gpui_kit::Animation::new(crate::modal::pop())
                            .with_easing(gpui_kit::ease_out_quint()),
                        move |d, t| d.h(gpui_kit::px(height * (1. - t))),
                    )
                    .into_any_element(),
            );
        }
        panels.push(self.render_me(cx).into_any_element());
        panels
    }
}

fn section_heading(text: &'static str) -> AnyElement {
    section_heading_owned(text.to_owned())
}

fn section_heading_owned(text: String) -> AnyElement {
    div()
        .flex_shrink_0()
        .px(px(8.))
        .py(px(6.))
        .text_size(theme::caption_size())
        .text_color(theme::text_tertiary())
        .child(text.clone())
        .map(|d| crate::ui::headline(d, 2, text))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{ConnLook, rail_slot_top};
    use hermes_client_core::gateway::ConnStatus;
    use std::time::Duration;

    #[test]
    fn the_tooltip_says_how_many_are_in_voice() {
        assert_eq!(super::rail_tooltip("Home", 0), "Home");
        assert_eq!(super::rail_tooltip("Home", 3), "Home - 3 in voice");
    }

    #[test]
    fn connection_look_ignores_blips_and_shows_the_worst() {
        let secs = |s| Some(Duration::from_secs(s));
        let up = (ConnStatus::Connected, None);
        let blip = (ConnStatus::Reconnecting { attempt: 1 }, secs(1));
        let lost = (ConnStatus::Reconnecting { attempt: 3 }, secs(5));
        let failed = (ConnStatus::Failed { reason: "x".into() }, secs(60));
        let offline = (ConnStatus::Offline, secs(60));
        assert_eq!(ConnLook::of(std::slice::from_ref(&up)), ConnLook::Connected);
        assert_eq!(ConnLook::of(&[up.clone(), blip]), ConnLook::Connected);
        assert_eq!(
            ConnLook::of(&[up.clone(), lost.clone()]),
            ConnLook::Reconnecting
        );
        assert_eq!(ConnLook::of(&[lost, failed]), ConnLook::Disconnected);
        assert_eq!(
            ConnLook::of(std::slice::from_ref(&offline)),
            ConnLook::Offline
        );
        assert_eq!(ConnLook::of(&[offline, up]), ConnLook::Connected);
        assert_eq!(
            ConnLook::of(&[(ConnStatus::LoggedOut, None)]),
            ConnLook::Disconnected
        );
        assert_eq!(ConnLook::of(&[]), ConnLook::Offline);
    }

    #[test]
    fn rail_slots_sit_under_each_other() {
        assert_eq!(rail_slot_top(0., 0.), 12.);
        assert_eq!(rail_slot_top(1., 0.), 78.);
        assert_eq!(rail_slot_top(2., 0.), 134.);
        assert_eq!(rail_slot_top(2., 30.), 104.);
    }

    #[test]
    fn between_two_slots_is_in_between() {
        assert_eq!(rail_slot_top(0.5, 0.), 45.);
        assert_eq!(rail_slot_top(1.5, 0.), 106.);
    }
}
