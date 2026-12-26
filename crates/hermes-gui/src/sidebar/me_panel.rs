//! The user panel at the bottom: me, my status, and how long I have been in voice.

use super::*;

/// A running time as `1:01:42`, or `2:05` under an hour.
pub(super) fn elapsed_text(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A status in words.
pub(super) fn presence_label(
    presence: hermes_client_core::proto::models::PresenceStatus,
) -> &'static str {
    use hermes_client_core::proto::models::PresenceStatus as P;
    match presence {
        P::Online => "Online",
        P::Idle => "Idle",
        P::Dnd => "Do not disturb",
        P::Invisible => "Invisible",
    }
}

impl Shell {
    /// How long I have been in this instance's voice channel.
    pub(super) fn time_in_voice(&self, inst: &str) -> Option<String> {
        let store = self.core.store();
        let s = store.instance(inst)?;
        let joined = s.voice_states.get(&s.me_id()?)?.joined_at;
        Some(elapsed_text(hermes_client_core::now_ms() - joined))
    }

    /// My name at the bottom: the status menu, the settings and the voice buttons.
    pub(super) fn render_me(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let me = if self.selected == Selected::Home && self.several_accounts() {
            self.render_me_all(cx)
        } else {
            self.render_me_one(cx)
        };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .h(px(theme::FOOTER_HEIGHT))
            .px(px(8.))
            .relative()
            .bg(theme::footer())
            .border_t_1()
            .border_color(theme::border())
            .text_size(theme::body_size())
            .child(self.popup_bar())
            .child(me)
            .child(self.render_connection_icon(cx))
            .children(self.render_me_buttons(cx))
    }

    /// The user panel at Home with several accounts: all of me as one (#100). A small stack of
    /// my pictures, the shared status; a click lists the accounts, the right click sets the
    /// status for all of them.
    pub(super) fn render_me_all(&self, cx: &mut Context<Self>) -> AnyElement {
        let ids = self.core.instance_ids();
        let presence = self.core.presence();
        let status = crate::shell::presence_status(presence);
        let subtitle = format!("{} accounts · {}", ids.len(), presence_label(presence));
        let me = div()
            .id("me")
            .named(gpui_kit::Role::Button, format!("You, {subtitle}"))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .h(px(40.))
            .px(px(4.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            .hover_fill(self, theme::hover(), cx)
            .child(self.avatar_stack(&ids, 22., theme::footer()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child("You"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .min_w_0()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(7.))
                                    .rounded(px(3.5))
                                    .bg(theme::status(status)),
                            )
                            .child(div().truncate().child(subtitle)),
                    ),
            )
            .child(self.popup_trigger())
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_accounts_card(crate::accounts::CardFor::All, window, cx);
            }));
        let me = crate::ui::quiet_tab_stop(me, self, &"me".into(), cx);
        self.with_menu(me, Target::AllMe, cx).into_any_element()
    }

    /// The user panel with one account: the open server's, else the only one. In a server
    /// several of my accounts are in, a click picks which of them to use there (#100).
    pub(super) fn render_me_one(&self, cx: &mut Context<Self>) -> AnyElement {
        let inst = match &self.selected {
            Selected::Space(inst, _) => Some(inst.clone()),
            Selected::Home => self.default_account(),
        };
        let shared_space = match &self.selected {
            Selected::Space(inst, space) if self.accounts_in_space(inst, *space).len() > 1 => {
                Some(*space)
            }
            _ => None,
        };
        let (name, handle, avatar) = {
            let me = inst.as_ref().and_then(|i| self.me_on(i));
            let name = me
                .as_ref()
                .map_or_else(|| "Not signed in".to_owned(), |u| u.name().to_owned());
            let handle = me.as_ref().map(User::handle);
            let presence = crate::shell::presence_status(
                inst.as_ref()
                    .map_or(self.core.presence(), |i| self.core.account_presence(i)),
            );
            let avatar = self.avatar_with_status_on(
                inst.as_deref().unwrap_or(""),
                me.as_ref(),
                theme::AVATAR_SMALL,
                presence,
                theme::footer(),
            );
            (name, handle, avatar)
        };
        let target = Target::Me(inst.clone());
        let open = target.clone();
        let me = div()
            .id("me")
            .named(gpui_kit::Role::Button, format!("{name}, you"))
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .h(px(40.))
            .px(px(4.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            .hover_fill(self, theme::hover(), cx)
            .children(
                inst.as_ref()
                    .filter(|_| shared_space.is_some())
                    .and_then(|i| self.account_bar(i)),
            )
            .child(avatar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name))
                    .children(handle.map(|handle| {
                        div()
                            .truncate()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(handle)
                    })),
            )
            .when(shared_space.is_some(), |d| {
                d.child(icon(assets::SWITCH, 16., theme::text_tertiary()))
            })
            .child(self.popup_trigger())
            // A left click shows my profile card, as on anyone else (#16); signed out, it signs
            // in (or adds an account); in a server several accounts are in, it picks one. The
            // right click keeps the menu.
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    if let Some(space) = shared_space {
                        this.open_accounts_card(
                            crate::accounts::CardFor::Server(space),
                            window,
                            cx,
                        );
                        return;
                    }
                    if let Some(card) = this.my_profile_target(&open) {
                        this.open_profile(&card, event.position(), cx);
                        return;
                    }
                    match &open {
                        Target::Me(None) => this.open_add_instance(String::new(), window, cx),
                        Target::Me(Some(inst))
                            if matches!(
                                this.core.status(inst),
                                ConnStatus::LoggedOut | ConnStatus::Failed { .. }
                            ) =>
                        {
                            this.sign_in(inst, window, cx)
                        }
                        _ => this.open_menu_from_click(open.clone(), event.position(), window, cx),
                    }
                }),
            );
        let me = crate::ui::quiet_tab_stop(me, self, &"me".into(), cx);
        self.with_menu(me, target, cx).into_any_element()
    }

    /// My profile card's target for the user panel's `target`: on the open server, else
    /// without one. `None` before I am signed in.
    pub(super) fn my_profile_target(&self, target: &Target) -> Option<Target> {
        let Target::Me(Some(inst)) = target else {
            return None;
        };
        let me = self.core.store().instance(inst)?.me_id()?;
        let space = match &self.selected {
            Selected::Space(i, space) if i == inst => Some(*space),
            _ => None,
        };
        Some(Target::Member(inst.clone(), space, me))
    }
}
