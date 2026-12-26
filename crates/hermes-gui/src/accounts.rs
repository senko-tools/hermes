//! Several accounts as one (#100). Each account has a colour; small marks say which account a
//! row, a server or the message box belongs to; a card lists the accounts (at Home), or the ones
//! in a server several of them are in, where one is picked. With one account none of this shows.

use crate::ui::Named as _;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Div, FontWeight, Rgba, SharedString, Window, div};
use hermes_client_core::InstanceId;
use hermes_client_core::config::ACCOUNT_COLOURS;
use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::User;

use crate::shell::{Page, Selected, Shell};
use crate::theme::{self, px};
use crate::ui::HoverFill as _;

/// The palette's colours (0xRRGGBB) before the theme tints them, and their names.
const PALETTE: [(u32, &str); ACCOUNT_COLOURS as usize] = [
    (0x2bb3a3, "Teal"),
    (0xe0a030, "Amber"),
    (0x9b7be0, "Violet"),
    (0xe0607e, "Rose"),
    (0x4a9fe0, "Sky"),
    (0x8cc04a, "Lime"),
    (0xe07a4a, "Coral"),
    (0xc46fc4, "Orchid"),
];

/// Colour `index` of the account palette in the current theme: a fifth of the way towards the
/// text colour, so it is a little lighter on dark themes and deeper on light ones.
pub fn palette(index: u8) -> Rgba {
    let (hex, _) = PALETTE[usize::from(index % ACCOUNT_COLOURS)];
    theme::mix(theme::rgb_u32(hex), theme::text(), 0.2)
}

/// The name of palette colour `index`, for Settings.
pub fn palette_name(index: u8) -> &'static str {
    PALETTE[usize::from(index % ACCOUNT_COLOURS)].1
}

/// Up to this many accounts split a shared server's dot; more show a neutral one.
pub const SPLIT_MAX: usize = 4;

/// The card's id, for its animation and `close_later`.
pub const POPUP: &str = "accounts-card-in";
const CARD_WIDTH: f32 = 300.;

/// What the accounts card lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardFor {
    /// Every account: the user panel at Home.
    All,
    /// The accounts in a server several of them are in, to pick which one is used there.
    Server(Id),
}

impl Shell {
    /// More than one account is saved: the account marks show.
    pub fn several_accounts(&self) -> bool {
        self.config.instances.len() > 1
    }

    /// The colour `inst` is marked with, unless colours are off or there is only one account.
    pub fn account_colour(&self, inst: &str) -> Option<Rgba> {
        if !self.several_accounts() || !self.config.general.account_colours {
            return None;
        }
        self.config.account_colour(inst).map(palette)
    }

    /// `inst`'s palette colour even when the marks are off (Settings' swatches).
    pub fn account_colour_always(&self, inst: &str) -> Rgba {
        palette(self.config.account_colour(inst).unwrap_or(0))
    }

    /// A row's account bar: a short line in the account's colour along its left edge. The row
    /// must be `relative()`; the bar sits over its padding.
    pub fn account_bar(&self, inst: &str) -> Option<Div> {
        let colour = self.account_colour(inst)?;
        Some(
            div()
                .absolute()
                .left(px(1.))
                .top(px(7.))
                .bottom(px(7.))
                .w(px(2.))
                .rounded(px(1.))
                .bg(colour),
        )
    }

    /// Me on `inst`: who I am there, from its store.
    pub fn me_on(&self, inst: &str) -> Option<User> {
        let store = self.core.store();
        store
            .instance(inst)
            .and_then(|s| s.me.as_ref().map(|m| m.user.clone()))
    }

    /// My picture on `inst` at `size`, in a thin ring of the account's colour when colours are
    /// on.
    pub fn account_mark(&self, inst: &str, size: f32) -> AnyElement {
        let me = self.me_on(inst);
        let avatar = self.avatar(inst, me.as_ref(), size);
        match self.account_colour(inst) {
            Some(colour) => div()
                .flex_shrink_0()
                .p(px(1.))
                .rounded(px(theme::avatar_radius(size + 4.)))
                .border_1()
                .border_color(colour)
                .child(avatar)
                .into_any_element(),
            None => avatar,
        }
    }

    /// The account a row belongs to, shown on its right while the row is under the pointer
    /// (`hot`), fading in and out: my small picture there, its tooltip naming the account.
    /// Nothing with one account.
    pub fn account_hover_mark(
        &self,
        inst: &str,
        hot: bool,
        id: impl Into<SharedString>,
    ) -> Option<AnyElement> {
        if !self.several_accounts() {
            return None;
        }
        let id = id.into();
        let tip = SharedString::from(format!("As {}", self.core.account_label(inst)));
        Some(
            crate::ui::fade_on(
                div()
                    .id(id.clone())
                    .flex_shrink_0()
                    .child(self.account_mark(inst, 14.))
                    .tip(tip),
                format!("{id}-in"),
                hot,
            )
            .into_any_element(),
        )
    }

    /// My pictures on `insts`, overlapping a little, each in a ring of `ground` (the colour
    /// around them) so they read apart. At most three; more add a count.
    pub fn avatar_stack(&self, insts: &[InstanceId], size: f32, ground: Rgba) -> AnyElement {
        const SHOWN: usize = 3;
        let overlap = size * 0.35;
        let mut row = div().flex().flex_shrink_0().items_center();
        for (n, inst) in insts.iter().take(SHOWN).enumerate() {
            let me = self.me_on(inst);
            row = row.child(
                div()
                    .flex_shrink_0()
                    .when(n > 0, |d| d.ml(px(-overlap)))
                    .rounded(px(theme::avatar_radius(size + 4.)))
                    .border_2()
                    .border_color(ground)
                    .child(self.avatar(inst, me.as_ref(), size)),
            );
        }
        if insts.len() > SHOWN {
            row = row.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .ml(px(-overlap))
                    .size(px(size + 4.))
                    .rounded(px((size + 4.) / 2.))
                    .border_2()
                    .border_color(ground)
                    .bg(theme::selected())
                    .text_size(theme::caption_size())
                    .text_color(theme::text_secondary())
                    .child(format!("+{}", insts.len() - SHOWN)),
            );
        }
        row.into_any_element()
    }

    /// The dot that says which account a rail icon is for: its colour; split into the colours
    /// of up to [`SPLIT_MAX`] accounts sharing the server; neutral with more. A ring of `ground`
    /// sets it off from the icon. `None` with one account or the dot turned off.
    pub fn account_dot(&self, insts: &[InstanceId], size: f32, ground: Rgba) -> Option<Div> {
        if !self.several_accounts() || !self.config.general.rail_account_dot() {
            return None;
        }
        let colours: Vec<Rgba> = insts
            .iter()
            .filter_map(|i| self.account_colour(i))
            .collect();
        let inner = size - 4.;
        let fill = match colours.as_slice() {
            [] => return None,
            [one] => div().size_full().bg(*one),
            many if many.len() > SPLIT_MAX => div().size_full().bg(theme::text_tertiary()),
            // Four in quarters; two or three side by side.
            [a, b, c, d] => {
                let half = |x: Rgba, y: Rgba| {
                    div()
                        .flex()
                        .flex_1()
                        .child(div().flex_1().bg(x))
                        .child(div().flex_1().bg(y))
                };
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(half(*a, *b))
                    .child(half(*c, *d))
            }
            many => div()
                .flex()
                .size_full()
                .children(many.iter().map(|c| div().flex_1().h_full().bg(*c))),
        };
        Some(
            div()
                .flex_shrink_0()
                .size(px(size))
                .rounded(px(size / 2.))
                .border_2()
                .border_color(ground)
                .bg(ground)
                .child(
                    div()
                        .size(px(inner))
                        .rounded(px(inner / 2.))
                        .overflow_hidden()
                        .child(fill),
                ),
        )
    }

    /// The accounts of mine in the server `space` of `inst`'s server, in config order: `inst`
    /// alone unless another account of mine is on that server and in that space too.
    pub fn accounts_in_space(&self, inst: &str, space: Id) -> Vec<InstanceId> {
        let store = self.core.store();
        self.config
            .accounts_on_server_of(inst)
            .into_iter()
            .filter(|i| {
                i == inst
                    || store
                        .instance(i)
                        .is_some_and(|s| s.spaces.contains_key(&space))
            })
            .collect()
    }

    /// The key a shared server's last used account is kept under: its address and id.
    fn server_key(&self, inst: &str, space: Id) -> String {
        format!("{}/{space}", self.core.server_address(inst))
    }

    /// Which account to open `space` with: the one used there last, if it is still there.
    pub fn account_for_space(&self, inst: &InstanceId, space: Id) -> InstanceId {
        let accounts = self.accounts_in_space(inst, space);
        if accounts.len() < 2 {
            return inst.clone();
        }
        self.config
            .sidebar
            .server_account
            .get(&self.server_key(inst, space))
            .filter(|last| accounts.contains(last))
            .cloned()
            .unwrap_or_else(|| inst.clone())
    }

    /// Uses `inst` in `space` from now on: the channel list, unread marks and the message box
    /// follow. The chat that was open stays open when that account can see it.
    pub fn switch_space_account(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = self.server_key(&inst, space);
        let remembered = inst.clone();
        self.set_config(
            |c| {
                c.sidebar.server_account.insert(key, remembered);
            },
            cx,
        );
        let same_channel = match &self.page {
            Page::Chat(_, channel) | Page::Voice(_, channel) => Some(*channel),
            _ => None,
        }
        .filter(|channel| {
            let store = self.core.store();
            store
                .instance(&inst)
                .is_some_and(|s| s.channel(*channel).is_some())
        });
        match same_channel {
            Some(channel) => {
                self.selected = Selected::Space(inst.clone(), space);
                self.select(inst, channel, window, cx);
            }
            None => self.select_space(inst, space, window, cx),
        }
    }

    /// Opens the accounts card beside what was clicked.
    pub fn open_accounts_card(&mut self, what: CardFor, window: &Window, cx: &mut Context<Self>) {
        let key = crate::modal::PopupKey::Accounts;
        if self.dismissed_by_this_press(&key) {
            return;
        }
        let from = self.popup_from(window.mouse_position());
        self.cancel_closing(POPUP);
        self.accounts_card = Some((what, from));
        cx.notify();
    }

    pub fn close_accounts_card(&mut self, cx: &mut Context<Self>) {
        self.close_later(POPUP, |s| s.accounts_card = None, cx);
        cx.notify();
    }

    /// One account in the card: its colour, my picture there with my status, my name, and the
    /// server. `current` marks the one in use.
    fn account_card_row(
        &self,
        inst: &InstanceId,
        current: bool,
        on_click: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let me = self.me_on(inst);
        let status = self.core.status(inst);
        let presence = crate::shell::presence_status(self.core.account_presence(inst));
        let shown_status = match status {
            ConnStatus::Connected => presence,
            _ => hermes_client_core::proto::models::Status::Offline,
        };
        let state = match status {
            _ if self.core.is_paused(inst) => Some("paused"),
            ConnStatus::LoggedOut => Some("signed out"),
            ConnStatus::Connected => None,
            ConnStatus::Failed { .. } => Some("not connected"),
            _ => Some("connecting…"),
        };
        let mut detail = self.core.server_address(inst);
        if self.core.own_presence(inst).is_some() {
            detail.push_str(" · own status");
        }
        if self.core.is_account_muted(inst) {
            detail.push_str(" · muted");
        }
        if let Some(state) = state {
            detail = format!("{detail} · {state}");
        }
        let name = self.core.account_name(inst);
        let id = SharedString::from(format!("accounts-card-{inst}"));
        div()
            .id(id)
            .group("accounts-card-row")
            .relative()
            .flex()
            .items_center()
            .gap(px(10.))
            .pl(px(10.))
            .pr(px(8.))
            .py(px(6.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            .when(current, |d| d.bg(theme::selected()))
            .hover_fill(self, theme::hover(), cx)
            .children(self.account_bar(inst))
            .child(self.avatar_with_status_on(
                inst,
                me.as_ref(),
                28.,
                shown_status,
                theme::sidebar(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(detail),
                    ),
            )
            .when(current, |d| {
                d.child(crate::assets::icon(
                    crate::assets::CHECK,
                    14.,
                    theme::text_secondary(),
                ))
            })
            .on_mouse_up(
                gpui_kit::MouseButton::Left,
                cx.listener(move |this, _, window, cx| on_click(this, window, cx)),
            )
            .into_any_element()
    }

    pub fn render_accounts_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (what, from) = self.accounts_card.as_ref()?;
        let (title, rows, footer): (String, Vec<AnyElement>, AnyElement) = match what {
            CardFor::All => {
                let rows = self
                    .core
                    .instance_ids()
                    .iter()
                    .map(|inst| {
                        let open = inst.clone();
                        self.account_card_row(
                            inst,
                            false,
                            move |this, window, cx| {
                                this.close_accounts_card(cx);
                                if this.core.status(&open) == ConnStatus::LoggedOut {
                                    this.sign_in(&open, window, cx);
                                } else {
                                    let at = this.popup_from(window.mouse_position());
                                    this.open_my_profile(open.clone(), at, cx);
                                }
                            },
                            cx,
                        )
                    })
                    .collect();
                let manage = card_link(
                    self,
                    "accounts-card-manage",
                    "Manage accounts…",
                    cx,
                    |this, window, cx| {
                        this.close_accounts_card(cx);
                        this.open_settings_account(None, window, cx);
                    },
                );
                ("Your accounts".to_owned(), rows, manage)
            }
            CardFor::Server(space) => {
                let Selected::Space(current, _) = &self.selected else {
                    return None;
                };
                let space = *space;
                let server = {
                    let store = self.core.store();
                    store
                        .instance(current)
                        .and_then(|s| s.spaces.get(&space))
                        .map(|st| st.space.name.clone())
                        .unwrap_or_default()
                };
                let rows = self
                    .accounts_in_space(current, space)
                    .iter()
                    .map(|inst| {
                        let pick = inst.clone();
                        self.account_card_row(
                            inst,
                            inst == current,
                            move |this, window, cx| {
                                this.close_accounts_card(cx);
                                this.switch_space_account(pick.clone(), space, window, cx);
                            },
                            cx,
                        )
                    })
                    .collect();
                let profile = current.clone();
                let mine = card_link(
                    self,
                    "accounts-card-profile",
                    "View my profile here",
                    cx,
                    move |this, window, cx| {
                        this.close_accounts_card(cx);
                        let at = this.popup_from(window.mouse_position());
                        this.open_my_profile(profile.clone(), at, cx);
                    },
                );
                (format!("Use {server} as"), rows, mine)
            }
        };
        Some(crate::modal::popup(
            POPUP,
            *from,
            CARD_WIDTH,
            self.viewport,
            crate::modal::popup_card("accounts-card", CARD_WIDTH)
                .aria_label("Accounts")
                .gap(px(2.))
                .p(px(6.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_accounts_card(cx)))
                .child(
                    div()
                        .px(px(8.))
                        .pt(px(4.))
                        .pb(px(2.))
                        .text_size(theme::caption_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_tertiary())
                        .child(title.to_uppercase()),
                )
                .children(rows)
                .child(div().mx(px(6.)).my(px(4.)).h(px(1.)).bg(theme::border()))
                .child(footer),
        ))
    }
}

/// A quiet line at the bottom of the card that does one thing.
fn card_link(
    shell: &Shell,
    id: &'static str,
    label: &'static str,
    cx: &mut Context<Shell>,
    run: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .px(px(10.))
        .py(px(6.))
        .rounded(theme::radius_small())
        .cursor_pointer()
        .text_color(theme::text_secondary())
        .hover_fill(shell, theme::hover(), cx)
        .child(crate::ui::tint(
            div().child(label),
            format!("{id}-text"),
            shell.is_hovered(&crate::ui::fill_key(&id.into())),
            theme::text_secondary(),
            theme::text(),
        ))
        .on_mouse_up(
            gpui_kit::MouseButton::Left,
            cx.listener(move |this, _, window, cx| run(this, window, cx)),
        )
        .into_any_element()
}

impl Shell {
    /// Which of my accounts opens a link to `channel` on the server at `host` (#100): the one in
    /// use if it is there, else one that can see the channel, else any on that server.
    pub fn account_for_link(&self, host: &str, channel: Id) -> Option<InstanceId> {
        let on_host: Vec<InstanceId> = self
            .core
            .instance_ids()
            .into_iter()
            .filter(|i| i == host || self.core.server_address(i).eq_ignore_ascii_case(host))
            .collect();
        let sees = |i: &InstanceId| {
            self.core
                .store()
                .instance(i)
                .is_some_and(|s| s.channel(channel).is_some())
        };
        self.default_account()
            .filter(|d| on_host.contains(d) && sees(d))
            .or_else(|| on_host.iter().find(|i| sees(i)).cloned())
            .or_else(|| on_host.first().cloned())
    }
}

/// Which account a dialog acts as.
pub type PickAccount = fn(&mut Shell, InstanceId, &mut Context<Shell>);

impl Shell {
    /// A dialog's account choice (#100): the chosen account's picture in its colour, its name
    /// and server, and a menu of the signed-in accounts. Nothing with one account.
    pub fn account_picker(
        &self,
        id: &'static str,
        chosen: &InstanceId,
        pick: PickAccount,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.several_accounts() {
            return None;
        }
        let button = div()
            .id(id)
            .named(
                gpui_kit::Role::Button,
                format!("As {}", self.core.account_label(chosen)),
            )
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(36.))
            .px(px(10.))
            .rounded(theme::radius_small())
            .border_1()
            .border_color(theme::border())
            .cursor_pointer()
            .hover_fill(self, theme::hover(), cx)
            .child(self.account_mark(chosen, 18.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.core.account_label(chosen)),
            )
            .child(crate::assets::icon(
                crate::assets::CHEVRON_DOWN,
                16.,
                theme::text_tertiary(),
            ))
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    let lines = this.account_picker_lines(pick);
                    let trigger = this.popup_from(event.position()).trigger;
                    this.open_lines(
                        crate::modal::PopupKey::AccountPicker,
                        lines,
                        event.position(),
                        trigger,
                        window,
                        cx,
                    );
                }),
            );
        let button = crate::ui::quiet_tab_stop(button, self, &id.into(), cx);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(theme::secondary_size())
                        .text_color(theme::text_tertiary())
                        .child("As"),
                )
                .child(self.hug_target(button.into_any_element()))
                .into_any_element(),
        )
    }

    /// The accounts a dialog can act as: those signed in, each with its colour.
    fn account_picker_lines(&self, pick: PickAccount) -> Vec<crate::menu::Line> {
        self.core
            .instance_ids()
            .into_iter()
            .filter(|inst| self.core.status(inst) != ConnStatus::LoggedOut)
            .map(|inst| crate::menu::Line::Item {
                label: self.core.account_label(&inst).into(),
                checked: false,
                danger: false,
                dot: Some(self.account_colour_always(&inst)),
                run: std::rc::Rc::new(move |this, _, cx| {
                    pick(this, inst.clone(), cx);
                    cx.notify();
                }),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_palette_has_a_name_for_each_colour() {
        let names: Vec<&str> = (0..ACCOUNT_COLOURS).map(palette_name).collect();
        assert_eq!(names.len(), usize::from(ACCOUNT_COLOURS));
        assert_eq!(
            palette_name(ACCOUNT_COLOURS),
            palette_name(0),
            "wraps round"
        );
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len());
    }
}
