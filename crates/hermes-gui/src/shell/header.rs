//! The header over the main panel and its buttons.

use super::*;
use crate::ui::Named as _;

/// The hover group of the header's "Find anything" box.
pub(super) const FIND_KEY: &str = "header-find";

impl Shell {
    /// The bar over the main panel, holding the page's buttons and fields.
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .h(px(theme::SIDEBAR_HEADER))
            .border_b_1()
            .border_color(theme::border())
            .child(div().flex_1())
            .children(self.render_header_controls(cx))
            .into_any_element()
    }

    /// The page's buttons and fields in the header. (More come with search and the member list.)
    pub(super) fn render_header_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.settings.is_some() || self.open_space_page.is_some() {
            return Vec::new();
        }
        let mut controls: Vec<AnyElement> = Vec::new();
        // What Ctrl+K opens, for those who do not know the key yet.
        let find_hot = self.is_hovered(FIND_KEY);
        let find = div()
            .id(FIND_KEY)
            .named(gpui_kit::Role::Button, "Find anything")
            .flex()
            .items_center()
            .gap(px(6.))
            .w(px(210.))
            .h(px(28.))
            .px(px(8.))
            .mr(px(8.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            .bg(crate::theme::raised())
            .text_size(crate::theme::caption_size())
            .text_color(theme::text_tertiary())
            // Like the other header buttons: it brightens under the pointer.
            .on_hover(self.track_hover(FIND_KEY, cx))
            .child(crate::ui::tint(
                icon(assets::SEARCH, 14., theme::text_tertiary()),
                "header-find-icon",
                find_hot,
                theme::text_tertiary(),
                theme::accent(),
            ))
            .child(crate::ui::tint(
                div().flex_1().truncate().child("Find anything"),
                "header-find-text",
                find_hot,
                theme::text_tertiary(),
                theme::text_secondary(),
            ))
            .child(
                crate::keybinds::Keybinds::combo_text(
                    &self.config.keys,
                    crate::keybinds::KeyAction::CommandBar,
                )
                .unwrap_or_default(),
            )
            .on_click(cx.listener(|this, _, window, cx| this.open_command_bar(window, cx)));
        let find = crate::ui::quiet_tab_stop(find, self, &FIND_KEY.into(), cx);
        controls.push(find.into_any_element());
        if let Some(button) = self.voice_header_button(cx) {
            controls.push(button);
        }
        // Experimental: the call I am in, on its page, can go to a window of its own.
        if self.config.general.experimental_windows
            && let Page::Voice(inst, channel) = &self.page
            && self.core.voice_channel() == Some((inst.clone(), *channel))
            && !self.call_in_window(&(inst.clone(), *channel))
        {
            controls.push(
                crate::ui::tip_button(
                    self,
                    "header-call-window",
                    assets::OPEN_IN_NEW,
                    "Open the call in its own window",
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_call_window(cx)))
                .into_any_element(),
            );
        }
        if let Some((inst, channel)) = self.open_channel() {
            if self.core.channel_is_private(&inst, channel) {
                let keys_inst = inst.clone();
                controls.push(
                    crate::ui::tip_button(
                        self,
                        "header-keys",
                        assets::LOCK,
                        "End-to-end encrypted: compare safety numbers",
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_keys_dialog(keys_inst.clone(), channel, cx);
                    }))
                    .into_any_element(),
                );
            }
            if let Some(new) = self.threads_here(&inst, channel) {
                let threads_inst = inst.clone();
                controls.push(
                    crate::ui::tip_button(self, "header-threads", assets::CHAT, "Threads", cx)
                        .children(new.then(|| {
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(7.))
                                .rounded_full()
                                .bg(theme::accent())
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let key = Key::Threads(threads_inst.clone(), channel);
                            this.open_results(key, window, cx);
                        }))
                        .into_any_element(),
                );
            }
            let (pins_inst, search_inst) = (inst.clone(), inst);
            let date_inst = search_inst.clone();
            controls.push(
                crate::ui::tip_button(self, "header-pins", assets::PIN, "Pinned messages", cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_results(Key::Pins(pins_inst.clone(), channel), window, cx);
                    }))
                    .into_any_element(),
            );
            controls.push(
                crate::ui::tip_button(self, "header-members", assets::USERS, "Member list", cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_members(cx);
                    }))
                    // Pressed in while the list shows; the press flows in and out.
                    .with_spring(
                        "header-members-on",
                        gpui_kit::SpringAnimation::new(crate::theme::paced(
                            crate::hover::HOVER_SPRING,
                        ))
                        .to(self.show_members),
                        |d, phase| d.bg(theme::alpha(theme::selected(), phase.0.clamp(0., 1.))),
                    )
                    .into_any_element(),
            );
            controls.push(
                crate::ui::tip_button(self, "header-search", assets::SEARCH, "Search", cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.search_from(search_inst.clone(), channel, window, cx);
                    }))
                    .into_any_element(),
            );
            controls.push(
                crate::ui::tip_button(self, "header-date", assets::CALENDAR, "Jump to a date", cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_form_jump_to_date(date_inst.clone(), channel, window, cx);
                    }))
                    .into_any_element(),
            );
        }
        controls.push(
            crate::ui::tip_button(self, "header-mentions", assets::AT, "Mentions", cx)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_results(Key::Mentions, window, cx);
                }))
                .into_any_element(),
        );
        controls.push(
            crate::ui::tip_button(self, "header-saved", assets::BOOKMARK, "Saved messages", cx)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_results(Key::Saved, window, cx);
                }))
                .into_any_element(),
        );
        vec![
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .mr(px(8.))
                .children(controls)
                .into_any_element(),
        ]
    }
}
