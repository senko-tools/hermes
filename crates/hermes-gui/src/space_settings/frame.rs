//! The page's frame and the pieces its tabs share: list rows, cards, the back line.

use super::*;

pub(super) fn space_settings_list_row(
    title: impl IntoElement,
    detail: AnyElement,
) -> gpui_kit::Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(8.))
        .py(px(8.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(title)
                .child(detail),
        )
}

/// A row of the lists here: [`crate::ui::list_row`], a little smaller.
pub(super) fn list_row(
    shell: &Shell,
    id: String,
    selected: bool,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    crate::ui::list_row(shell, id, selected, 32., cx)
        .rounded(theme::radius_small())
        .text_size(theme::secondary_size())
}

/// A page's title (an item's name).
pub(super) fn heading(text: String) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .text_size(theme::heading_size())
        .font_weight(FontWeight::MEDIUM)
        .child(text.clone())
        .map(|d| crate::ui::headline(d, 1, text))
        .into_any_element()
}

/// The items of a list tab on one card; each row opens the item's own page (#62).
pub(super) fn list_card(rows: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .p(px(6.))
        .rounded(theme::radius_large())
        .border_1()
        .border_color(theme::border())
        .bg(theme::sidebar())
        .children(rows)
        .into_any_element()
}

/// The `›` at the end of a row that opens a page.
pub(super) fn opens() -> impl IntoElement {
    icon(assets::CHEVRON_DOWN, 16., theme::text_tertiary()).with_transformation(
        gpui_kit::Transformation::rotate(gpui_kit::radians(-std::f32::consts::FRAC_PI_2)),
    )
}

/// An item's own page: the line back to its list, its title with buttons on the right, and its
/// parts, in the same centered column as every page.
pub(super) fn item_page(
    back: AnyElement,
    title: AnyElement,
    actions: AnyElement,
    parts: Vec<AnyElement>,
) -> AnyElement {
    div()
        .id("item-page")
        .flex()
        .flex_col()
        .gap(px(20.))
        .size_full()
        .p(px(32.))
        .overflow_y_scroll()
        .child(page_part(back))
        .child(page_part(crate::settings::title_bar(title, Some(actions))))
        .children(parts.into_iter().map(page_part))
        .into_any_element()
}

impl Shell {
    pub fn render_space_settings(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = self.open_space_page.as_ref()?;
        let page = self.space_pages.get(key)?;
        let store = self.core.store();
        let s = store.instance(&page.inst)?;
        let st = s.spaces.get(&page.space)?;
        let tabs = view::space_settings_tabs(s, page.space);
        // A permission taken away while the page is open: the next tab I still have
        // (`check_space_settings` closes the page when none is left).
        let shown = if tabs.contains(&page.tab) {
            page.tab
        } else {
            *tabs.first()?
        };
        let nav: Vec<AnyElement> = tabs
            .into_iter()
            .map(|tab| {
                crate::ui::nav_item(
                    self,
                    tab_icon(tab),
                    tab.title(),
                    shown == tab,
                    format!("space-tab-{}", tab.title()),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_space_tab(tab, false, cx)))
                .into_any_element()
            })
            .collect();
        let content = match shown {
            Tab::Overview => self.tab_overview(page, s, cx),
            Tab::Emoji => self.tab_emoji(page, s, cx),
            Tab::Roles => self.tab_roles(page, s, cx),
            Tab::Channels => self.tab_channels(page, s, cx),
            Tab::Members => self.tab_members(page, s, cx),
            Tab::Bots => self.tab_bots_here(page, s, cx),
            Tab::Encryption => self.tab_encryption(page, s, cx),
            Tab::Invites => self.tab_invites(page, s, cx),
            Tab::Bans => self.tab_bans(page, s, cx),
            Tab::Reports => self.tab_reports(page, s, cx),
            Tab::Audit => self.tab_audit(page, s, cx),
        };
        Some(frame(
            self,
            cx,
            st.space.name.clone(),
            nav,
            crate::theme::enter(
                gpui_kit::SharedString::from(format!("space-settings-{shown:?}")),
                content,
            ),
            cx.listener(|this, _, _, cx| {
                this.close_later(
                    crate::settings::LEAVING,
                    |this| this.open_space_page = None,
                    cx,
                );
            }),
        ))
    }

    /// "‹ Roles": back from an item's page to its list; `close` forgets the open item.
    pub(super) fn back_line(
        &self,
        list: &'static str,
        close: impl Fn(&mut SpacePage) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        crate::ui::back_link(self, "item-back", list, 16., cx)
            .gap(px(6.))
            .h(px(24.))
            .text_size(theme::secondary_size())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(page) = this.open_page() {
                    close(page);
                }
                crate::settings::reset_page_scroll();
                cx.notify();
            }))
            .into_any_element()
    }
}
