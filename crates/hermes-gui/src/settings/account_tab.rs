//! Account: the accounts and the Account tab.

use super::*;
use crate::ui::ButtonKind;

impl Shell {
    /// Every account (an instance signed in to), with signing in and out, going offline and
    /// removing it, and adding another: these left the menus (#17).
    pub(super) fn accounts_group(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::menu_entries::{Action as MenuAction, Target};
        use hermes_client_core::gateway::ConnStatus;
        let mut rows: Vec<AnyElement> = Vec::new();
        let several = self.several_accounts();
        for inst in self.core.instance_ids() {
            let status = self.core.status(&inst);
            let paused = self.core.is_paused(&inst);
            let username = self
                .config
                .instances
                .iter()
                .find(|e| e.id == inst)
                .map(|e| e.username.clone())
                .unwrap_or_default();
            let state = match &status {
                _ if paused => "Paused".to_owned(),
                ConnStatus::Connected => match self.core.own_presence(&inst) {
                    Some(own) => format!("{} (its own status)", presence_word(own)),
                    None => presence_word(self.core.presence()).to_owned(),
                },
                ConnStatus::Connecting | ConnStatus::Reconnecting { .. } => {
                    "Connecting…".to_owned()
                }
                ConnStatus::Offline => "Offline".to_owned(),
                ConnStatus::LoggedOut => "Signed out".to_owned(),
                ConnStatus::Failed { reason } => format!("Not connected: {reason}"),
            };
            let mut hint = format!(
                "@{username} · {} · {state}",
                self.core.server_address(&inst)
            );
            if self.core.is_account_muted(&inst) {
                hint.push_str(" · notifications muted");
            }
            let button = |label: &'static str, action: Option<MenuAction>, danger: bool| {
                let inst = inst.clone();
                crate::ui::button(
                    self,
                    format!("account-{inst}-{label}"),
                    label,
                    if danger {
                        ButtonKind::Danger
                    } else {
                        ButtonKind::Secondary
                    },
                    true,
                    move |this, window, cx| match action {
                        Some(action) => {
                            this.menu_action(Target::Instance(inst.clone()), action, window, cx)
                        }
                        None => this.sign_in(&inst, window, cx),
                    },
                    cx,
                )
            };
            let mut buttons = div().flex().flex_wrap().justify_end().gap(px(6.));
            buttons = match status {
                ConnStatus::LoggedOut => buttons.child(button("Sign in", None, false)),
                _ if self.core.is_paused(&inst) => {
                    buttons.child(button("Resume", Some(MenuAction::ResumeAccount), false))
                }
                _ => buttons.child(button("Pause", Some(MenuAction::PauseAccount), false)),
            };
            if status != ConnStatus::LoggedOut {
                buttons = buttons.child(button("Sign out", Some(MenuAction::LogOut), false));
            }
            buttons = buttons.child(button("Remove", Some(MenuAction::RemoveInstance), true));
            if status != ConnStatus::LoggedOut {
                buttons = buttons.child(self.account_more_button(&inst, cx));
            }
            rows.push(self.account_row(&inst, &status, &hint, several, buttons));
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .py(px(12.))
                    .child(muted("No accounts on this computer yet."))
                    .into_any_element(),
            );
        }
        note_part(
            "Add an account",
            "Sign in with a Hermes address, or paste an invite link.",
            "Accounts on this computer",
        );
        group_with(
            "Accounts on this computer",
            div()
                .flex()
                .gap(px(6.))
                .children(self.account_instance().map(|inst| {
                    crate::ui::button(
                        self,
                        "accounts-setup",
                        "Run Setup again",
                        ButtonKind::Secondary,
                        true,
                        move |this, window, cx| {
                            this.open_setup_keys(inst.clone(), true, window, cx);
                        },
                        cx,
                    )
                }))
                .child(crate::ui::button(
                    self,
                    "accounts-add",
                    "Add an account",
                    ButtonKind::Secondary,
                    true,
                    |this, window, cx| this.open_add_instance(String::new(), window, cx),
                    cx,
                ))
                .into_any_element(),
            rows,
        )
    }

    /// The servers of my own that Setup offers by name. Not in a portable folder: there the list
    /// does not count (`hermes_client_core::servers`).
    fn known_servers_group(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.core.paths().is_some_and(|p| p.portable) {
            return None;
        }
        let rows = (self.config.servers.iter().enumerate())
            .map(|(n, server)| {
                setting_fit(
                    &server.name,
                    &server.address,
                    crate::ui::button(
                        self,
                        format!("known-server-{n}"),
                        "Remove",
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| {
                            this.set_config(
                                |c| {
                                    if n < c.servers.len() {
                                        c.servers.remove(n);
                                    }
                                },
                                cx,
                            )
                        },
                        cx,
                    ),
                )
            })
            .collect();
        let add = crate::ui::button(
            self,
            "known-server-add",
            "Add a server",
            ButtonKind::Secondary,
            true,
            |this, window, cx| this.open_form_add_known_server(window, cx),
            cx,
        );
        Some(section_with(
            "Servers to pick from",
            "Your own, offered by name when you add an account.",
            Some(add.into_any_element()),
            rows,
        ))
    }

    /// One account on this computer (#100): its colour, my picture and status there, my name,
    /// and what it is (`hint`); its buttons on the right.
    fn account_row(
        &self,
        inst: &InstanceId,
        status: &hermes_client_core::gateway::ConnStatus,
        hint: &str,
        several: bool,
        buttons: gpui_kit::Div,
    ) -> AnyElement {
        use hermes_client_core::gateway::ConnStatus;
        let me = self.me_on(inst);
        let shown = match status {
            ConnStatus::Connected => {
                crate::shell::presence_status(self.core.account_presence(inst))
            }
            _ => hermes_client_core::proto::models::Status::Offline,
        };
        let name = self.core.account_name(inst);
        div()
            .relative()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(12.))
            .py(px(10.))
            .when(several, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .w(px(4.))
                        .h(px(32.))
                        .rounded(px(2.))
                        .bg(self.account_colour_always(inst)),
                )
            })
            .child(self.avatar_with_status_on(inst, me.as_ref(), 32., shown, theme::sidebar()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(160.))
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::body_size())
                            .font_weight(FontWeight::MEDIUM)
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::secondary_size())
                            .text_color(theme::text_tertiary())
                            .child(hint.to_owned()),
                    ),
            )
            .child(buttons)
            .into_any_element()
    }

    /// The account's `⋯`: its colour, muting it, a status of its own, reconnecting.
    fn account_more_button(&self, inst: &InstanceId, cx: &mut Context<Self>) -> AnyElement {
        let inst = inst.clone();
        let button = crate::ui::tip_button(
            self,
            SharedString::from(format!("account-more-{inst}")),
            crate::assets::DRAG,
            "More",
            cx,
        )
        .child(self.popup_trigger())
        .on_click(
            cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                let lines = this.account_more_lines(&inst);
                let trigger = this.popup_from(event.position()).trigger;
                this.open_lines(
                    crate::modal::PopupKey::Menu(crate::menu_entries::Target::Instance(
                        inst.clone(),
                    )),
                    lines,
                    event.position(),
                    trigger,
                    window,
                    cx,
                );
            }),
        );
        self.hug_target(button.into_any_element())
    }

    fn account_more_lines(&self, inst: &InstanceId) -> Vec<crate::menu::Line> {
        use crate::menu::Line;
        use std::rc::Rc;
        let current = self.config.account_colour(inst).unwrap_or(0);
        let colours = (0..hermes_client_core::config::ACCOUNT_COLOURS)
            .map(|n| {
                let inst = inst.clone();
                Line::Item {
                    label: crate::accounts::palette_name(n).into(),
                    checked: n == current,
                    danger: false,
                    dot: Some(crate::accounts::palette(n)),
                    run: Rc::new(move |this, _, cx| {
                        if let Err(err) = this.core.set_account_colour(&inst, n) {
                            this.error(err.to_string(), cx);
                        }
                        this.apply_config(cx);
                        cx.notify();
                    }),
                }
            })
            .collect();
        let muted = self.core.is_account_muted(inst);
        let mute_inst = inst.clone();
        let reconnect_inst = inst.clone();
        let mut lines = vec![
            Line::Submenu {
                label: "Colour".into(),
                lines: colours,
            },
            Line::Submenu {
                label: "Status for this account".into(),
                lines: crate::user_menu::own_presence_lines(inst, self.core.own_presence(inst)),
            },
            Line::Item {
                label: "Mute notifications".into(),
                checked: muted,
                danger: false,
                dot: None,
                run: Rc::new(move |this, window, cx| {
                    let action = if muted {
                        crate::menu_entries::Action::UnmuteAccount
                    } else {
                        crate::menu_entries::Action::MuteAccount
                    };
                    let target = crate::menu_entries::Target::Instance(mute_inst.clone());
                    this.run_action(target, action, window, cx);
                }),
            },
        ];
        if !self.core.is_paused(inst) {
            lines.push(Line::Separator);
            lines.push(Line::Item {
                label: "Reconnect".into(),
                checked: false,
                danger: false,
                dot: None,
                run: Rc::new(move |this, window, cx| {
                    let target = crate::menu_entries::Target::Instance(reconnect_inst.clone());
                    this.run_action(target, crate::menu_entries::Action::Reconnect, window, cx);
                }),
            });
        }
        lines
    }

    /// Which account the page is for, when there are several.
    pub(super) fn account_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let instances = self.core.instance_ids();
        if instances.len() < 2 {
            return None;
        }
        let selected = self.account_instance();
        // A few, each with who is signed in there: a radio list.
        let options = instances
            .iter()
            .map(|inst| {
                let username = self
                    .config
                    .instances
                    .iter()
                    .find(|e| &e.id == inst)
                    .map(|e| {
                        SharedString::from(format!(
                            "@{} · {}",
                            e.username,
                            self.core.server_address(inst)
                        ))
                    });
                (SharedString::from(self.core.account_name(inst)), username)
            })
            .collect();
        let chosen = instances.iter().position(|i| Some(i) == selected.as_ref());
        let pick = instances.clone();
        Some(group(
            "Showing",
            vec![setting_below(
                "Account",
                "Which account this page is for.",
                crate::ui::radio_list(
                    self,
                    "account-inst",
                    options,
                    chosen,
                    move |this, n, _, cx| {
                        if let Some(page) = &mut this.settings {
                            page.account_inst = pick.get(n).cloned();
                        }
                        if this.settings.as_ref().is_some_and(|p| p.tab == Tab::Bots) {
                            this.load_own_bots(cx);
                        } else {
                            this.load_sessions(cx);
                        }
                    },
                    cx,
                ),
            )],
        ))
    }

    pub(super) fn tab_account(&self, page: &SettingsPage, cx: &mut Context<Self>) -> AnyElement {
        let instances = self.core.instance_ids();
        if instances.is_empty() {
            return page_body("Account", None, vec![self.accounts_group(cx)]);
        }
        let selected = self.account_instance();
        let me = {
            let store = self.core.store();
            let s = selected.as_ref().and_then(|i| store.instance(i));
            s.and_then(|s| s.me.clone())
        };
        let mut groups = Vec::new();
        groups.extend(self.account_choice(cx));
        let Some(me) = me else {
            groups.push(group("Profile", vec![muted("Not signed in.")]));
            groups.push(self.accounts_group(cx));
            return page_body("Account", None, groups);
        };
        let inst = selected.clone().unwrap_or_default();
        groups.push(self.profile_card(&inst, &me, cx));
        groups.push(self.login_group(page, &inst, &me.user.handle(), cx));
        groups.push(self.devices_group(page, cx));
        groups.push(self.data_group(&inst, cx));
        groups.push(self.accounts_group(cx));
        groups.extend(self.known_servers_group(cx));
        page_body("Account", None, groups)
    }

    /// Who you are here: picture, names and status, and the way to change them.
    fn profile_card(
        &self,
        inst: &InstanceId,
        me: &hermes_client_core::proto::models::CurrentUser,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = me.user.name().to_owned();
        let profile_inst = inst.clone();
        let mut detail = format!("@{}", me.user.username);
        if me.instance_admin {
            detail.push_str(" · administrator");
        }
        let card = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(16.))
            .py(px(14.))
            .child(self.avatar(inst, Some(&me.user), 64.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(160.))
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::heading_size())
                            .font_weight(FontWeight::MEDIUM)
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::secondary_size())
                            .text_color(theme::text_secondary())
                            .child(detail),
                    )
                    .children(me.user.status_text.clone().filter(|s| !s.is_empty()).map(
                        |status| {
                            div()
                                .truncate()
                                .text_size(theme::secondary_size())
                                .text_color(theme::text_tertiary())
                                .child(status)
                        },
                    )),
            )
            .child(crate::ui::button(
                self,
                "account-profile",
                "Edit profile",
                ButtonKind::Primary,
                true,
                move |this, window, cx| {
                    let at = this.popup_from(window.mouse_position());
                    this.open_my_profile(profile_inst.clone(), at, cx);
                },
                cx,
            ))
            .into_any_element();
        group("Profile", vec![card])
    }

    /// Signing in: username, password, two-factor, connecting on start.
    fn login_group(
        &self,
        page: &SettingsPage,
        inst: &InstanceId,
        handle: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let username_inst = inst.clone();
        let copy_handle = handle.to_owned();
        let password_inst = inst.clone();
        let mut rows = vec![
            setting_fit(
                "Username",
                &format!("You are {handle}. Friends add you by this name."),
                div()
                    .flex()
                    .gap(px(8.))
                    .child(crate::ui::button(
                        self,
                        "account-username-copy",
                        self.copy_label("account-username-copy", "Copy"),
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| {
                            this.copy_from(
                                "account-username-copy",
                                copy_handle.clone(),
                                "Username",
                                cx,
                            );
                        },
                        cx,
                    ))
                    .child(crate::ui::button(
                        self,
                        "account-username",
                        "Change…",
                        ButtonKind::Secondary,
                        true,
                        move |this, window, cx| {
                            this.open_form_username(username_inst.clone(), window, cx);
                        },
                        cx,
                    )),
            ),
            setting_fit(
                "Password",
                "Changing it signs out your other devices.",
                crate::ui::button(
                    self,
                    "account-password",
                    "Change…",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.open_form_password(password_inst.clone(), window, cx);
                    },
                    cx,
                ),
            ),
        ];
        rows.extend(self.security_rows(page, inst, cx));
        group("Login", rows)
    }

    /// The devices signed in to this account, each with a way to sign it out.
    fn devices_group(&self, page: &SettingsPage, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        match &page.sessions {
            Remote::Idle | Remote::Loading => rows.push(theme::skeleton("devices", 3)),
            Remote::Failed(err) => rows.push(
                div()
                    .py(px(12.))
                    .text_size(theme::secondary_size())
                    .text_color(theme::danger())
                    .child(format!("Could not load: {err}"))
                    .into_any_element(),
            ),
            Remote::Ready(list) => {
                let now = hermes_client_core::now_ms();
                let clock = &self.config.buffer.timestamp_format;
                // The address this device was last seen from, to point out the others on it.
                let here = list
                    .iter()
                    .find(|s| s.current)
                    .and_then(|s| s.last_ip.clone());
                for s in list {
                    let id = s.id;
                    let rename = {
                        let inst = page.account_inst.clone();
                        let current = s.label.clone().unwrap_or_default();
                        crate::ui::button(
                            self,
                            format!("session-rename-{id}"),
                            "Rename",
                            ButtonKind::Secondary,
                            true,
                            move |this, window, cx| {
                                if let Some(inst) = inst.clone() {
                                    this.open_form_rename_device(
                                        inst,
                                        id,
                                        current.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            },
                            cx,
                        )
                    };
                    let sign_out: AnyElement = if s.current {
                        // A note, not a control: nothing to press here.
                        muted("This device")
                    } else {
                        crate::ui::button(
                            self,
                            format!("session-{id}"),
                            "Sign out",
                            ButtonKind::Secondary,
                            true,
                            move |this, _, cx| this.ask_revoke_sessions(vec![id], cx),
                            cx,
                        )
                        .into_any_element()
                    };
                    let mut about = vec![time::last_active(
                        now,
                        s.last_seen_at,
                        self.utc_offset,
                        clock,
                    )];
                    about.extend(s.device.client_version.clone());
                    about.extend(s.device.os.clone());
                    if !s.current && s.last_ip.is_some() && s.last_ip == here {
                        about.push("Same network as this device".into());
                    }
                    rows.push(setting_fit(
                        &device_title(s),
                        &about.join(" · "),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(rename)
                            .child(sign_out),
                    ));
                }
            }
        }
        let others: Vec<Id> = page
            .sessions
            .ready()
            .map(|l| l.iter().filter(|s| !s.current).map(|s| s.id).collect())
            .unwrap_or_default();
        let sign_out_others = if others.is_empty() {
            div().into_any_element()
        } else {
            crate::ui::button(
                self,
                "sessions-others",
                "Sign out all others",
                ButtonKind::Danger,
                true,
                move |this, _, cx| this.ask_revoke_sessions(others.clone(), cx),
                cx,
            )
            .into_any_element()
        };
        group_with("Signed-in devices", sign_out_others, rows)
    }
}

/// What a signed-in device is called: the name I gave it, else its computer's name, else what
/// it called itself when signing in.
fn device_title(s: &SessionInfo) -> String {
    s.label
        .clone()
        .or_else(|| s.device.hostname.clone())
        .unwrap_or_else(|| s.device_name.clone())
}

/// A status in words.
fn presence_word(presence: hermes_client_core::proto::models::PresenceStatus) -> &'static str {
    use hermes_client_core::proto::models::PresenceStatus as P;
    match presence {
        P::Online => "Online",
        P::Idle => "Idle",
        P::Dnd => "Do not disturb",
        P::Invisible => "Invisible",
    }
}
