//! The Members tab: the member list and one member's roles, nickname and voice state.

use super::*;

impl Shell {
    pub(super) fn tab_members(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let space = page.space;
        if let Some(m) = page.member.and_then(|u| s.member(space, u)) {
            return self.member_detail(page, s, m, cx);
        }
        let st = &s.spaces[&space];
        let query = page.member_query.read(cx).value().to_string();
        let members = filter_members(s, space, &query);
        let total = members.len();
        let shown = total.min(page.member_limit);
        let rows: Vec<AnyElement> = members
            .into_iter()
            .take(shown)
            .map(|(name, m)| {
                let user = m.user.id;
                let name_color = hermes_client_core::view::role_color(s, space, user)
                    .map_or(theme::text(), theme::rgb_u32);
                let roles: Vec<&str> = st
                    .roles
                    .iter()
                    .filter(|r| !r.is_everyone() && m.role_ids.contains(&r.id))
                    .map(|r| r.name.as_str())
                    .collect();
                list_row(self, format!("settings-member-{user}"), false, cx)
                    .aria_label(name.clone())
                    .h(px(52.))
                    .child(self.avatar(&page.inst, Some(&m.user), 28.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_color(name_color).child(name))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::caption_size())
                                    .text_color(theme::text_tertiary())
                                    .child(format!("@{}", m.user.username)),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .max_w(px(220.))
                            .truncate()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(roles.join(", ")),
                    )
                    .child(opens())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(page) = this.open_page() {
                            page.member = Some(user);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let search = div()
            .w(px(240.))
            .max_w_full()
            .child(crate::ui::TextField::new(&page.member_query).render(self, cx))
            .into_any_element();
        let mut parts = vec![if rows.is_empty() {
            muted("Nobody matches.")
        } else {
            list_card(rows)
        }];
        if shown < total {
            parts.push(centered(crate::ui::button(
                self,
                "members-more",
                format!("Show {} more", (total - shown).min(MEMBER_PAGE)),
                ButtonKind::Secondary,
                true,
                |this, _, cx| {
                    if let Some(page) = this.open_page() {
                        page.member_limit += MEMBER_PAGE;
                    }
                    cx.notify();
                },
                cx,
            )));
        }
        page_body_with(
            "Members",
            Some(search),
            Some(&if shown < total {
                format!("{total} member{}, {shown} shown", plural(total))
            } else {
                format!("{total} member{}", plural(total))
            }),
            parts,
        )
    }

    pub(super) fn member_detail(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        m: &Member,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &s.spaces[&page.space];
        let space = page.space;
        let inst = page.inst.clone();
        let user = m.user.id;
        let me = s.me_id() == Some(user);
        let above = view::outranks(s, space, user);
        let owner = st.space.owner_id == user;
        let is_owner = Some(st.space.owner_id) == s.me_id();
        let can = |p| view::can_in_space(s, space, p);
        let title = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(self.avatar(&inst, Some(&m.user), 36.))
            .child(heading(s.display_name(Some(space), user)))
            .into_any_element();
        let mut col: Vec<AnyElement> = vec![
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(muted(format!(
                    "@{} · joined {}{}",
                    m.user.username,
                    time::format(m.joined_at, "%Y-%m-%d", self.utc_offset),
                    if owner { " · owner" } else { "" }
                )))
                .children(
                    m.user
                        .status_text
                        .as_deref()
                        .filter(|t| !t.is_empty())
                        .map(|status| muted(status.to_owned())),
                )
                .into_any_element(),
        ];
        let nick = if me {
            can(Permissions::CHANGE_NICKNAME) || can(Permissions::MANAGE_NICKNAMES)
        } else {
            above && can(Permissions::MANAGE_NICKNAMES)
        };
        let (dm_inst, nick_inst) = (inst.clone(), inst.clone());
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .when(!me, |d| {
                d.child(crate::ui::button(
                    self,
                    "member-dm",
                    "Message",
                    ButtonKind::Primary,
                    true,
                    move |this, window, cx| {
                        this.close_space_settings(cx);
                        this.message_user(dm_inst.clone(), user, window, cx);
                    },
                    cx,
                ))
            })
            .when(nick, |d| {
                d.child(crate::ui::button(
                    self,
                    "member-nick",
                    "Change nickname…",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.open_form_nickname(nick_inst.clone(), space, user, window, cx);
                    },
                    cx,
                ))
            })
            .into_any_element();

        let role_rows: Vec<AnyElement> = st
            .roles
            .iter()
            .filter(|r| !r.is_everyone())
            .map(|role| {
                let has = m.role_ids.contains(&role.id);
                let may = view::can_manage_role(s, space, role.id) && (me || above || is_owner);
                let id = role.id;
                // A chip per role, filled while they have it: all of them fit in a few lines.
                let chip = crate::ui::chip(
                    self,
                    SharedString::from(format!("member-role-{id}")),
                    role.name.clone(),
                    has,
                    cx,
                );
                if may {
                    chip.on_click(cx.listener(move |this, _, _, cx| {
                        this.set_member_role(user, id, !has, cx);
                    }))
                    .into_any_element()
                } else {
                    chip.opacity(0.5).cursor_not_allowed().into_any_element()
                }
            })
            .collect();
        col.push(group(
            "Roles",
            vec![if role_rows.is_empty() {
                div()
                    .py(px(12.))
                    .child(muted(
                        "This server has no roles yet. Create them in the Roles tab.",
                    ))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .py(px(12.))
                    .children(role_rows)
                    .into_any_element()
            }],
        ));

        // Voice moderation, while they are in a voice channel of this space.
        if let Some(vs) = s
            .voice_states
            .get(&user)
            .filter(|v| s.space_of(v.channel_id) == Some(space))
        {
            let channel = s
                .channel(vs.channel_id)
                .and_then(|c| c.name.clone())
                .unwrap_or_default();
            let (server_mute, server_deaf) = (vs.server_mute, vs.server_deaf);
            let voice = div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .when(can(Permissions::MUTE_MEMBERS), |d| {
                    d.child(crate::ui::button(
                        self,
                        "member-mute",
                        if server_mute {
                            "Server unmute"
                        } else {
                            "Server mute"
                        },
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| {
                            this.patch_voice(
                                user,
                                VoiceStatePatchRequest {
                                    server_mute: Some(!server_mute),
                                    ..VoiceStatePatchRequest::default()
                                },
                                if server_mute {
                                    "Server unmuted"
                                } else {
                                    "Server muted"
                                },
                                cx,
                            );
                        },
                        cx,
                    ))
                })
                .when(can(Permissions::DEAFEN_MEMBERS), |d| {
                    d.child(crate::ui::button(
                        self,
                        "member-deafen",
                        if server_deaf {
                            "Server undeafen"
                        } else {
                            "Server deafen"
                        },
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| {
                            this.patch_voice(
                                user,
                                VoiceStatePatchRequest {
                                    server_deaf: Some(!server_deaf),
                                    ..VoiceStatePatchRequest::default()
                                },
                                if server_deaf {
                                    "Server undeafened"
                                } else {
                                    "Server deafened"
                                },
                                cx,
                            );
                        },
                        cx,
                    ))
                })
                .when(can(Permissions::MOVE_MEMBERS), |d| {
                    d.child(crate::ui::button(
                        self,
                        "member-disconnect",
                        "Disconnect",
                        ButtonKind::Danger,
                        true,
                        move |this, _, cx| {
                            this.patch_voice(
                                user,
                                VoiceStatePatchRequest {
                                    channel_id: Some(None),
                                    ..VoiceStatePatchRequest::default()
                                },
                                "Disconnected from voice",
                                cx,
                            );
                        },
                        cx,
                    ))
                });
            col.push(group(
                &format!("In voice: {channel}"),
                vec![voice.py(px(12.)).into_any_element()],
            ));
        }

        // Kick, ban and transfer go in a danger zone at the bottom, away from everyday buttons.
        let mut danger: Vec<AnyElement> = Vec::new();
        let target = Target::Member(inst.clone(), Some(space), user);
        if above && can(Permissions::KICK_MEMBERS) {
            let kick = target.clone();
            danger.push(setting_fit(
                "Kick",
                "Removes them from the server; they can come back with a new invite.",
                crate::ui::button(
                    self,
                    "member-kick",
                    "Kick",
                    ButtonKind::Danger,
                    true,
                    move |this, _, cx| {
                        this.cancel_closing("confirm");
                        this.confirm = Some((kick.clone(), Action::Kick));
                        cx.notify();
                    },
                    cx,
                ),
            ));
        }
        if above && can(Permissions::BAN_MEMBERS) {
            let ban_inst = inst.clone();
            danger.push(setting_fit(
                "Ban",
                "Removes them and keeps them out.",
                crate::ui::button(
                    self,
                    "member-ban",
                    "Ban…",
                    ButtonKind::Danger,
                    true,
                    move |this, window, cx| {
                        this.open_form_ban(ban_inst.clone(), space, user, window, cx);
                    },
                    cx,
                ),
            ));
        }
        if is_owner && !me {
            danger.push(setting_fit(
                "Transfer ownership",
                "Makes them the owner of the space. You keep your roles but can no longer delete \
                 the space.",
                crate::ui::button(
                    self,
                    "member-transfer",
                    "Transfer…",
                    ButtonKind::Danger,
                    true,
                    move |this, _, cx| {
                        this.cancel_closing("confirm");
                        this.confirm = Some((target.clone(), Action::TransferOwnership));
                        cx.notify();
                    },
                    cx,
                ),
            ));
        }
        if !danger.is_empty() {
            col.push(group("Danger zone", danger));
        }
        item_page(
            self.back_line("Members", |page| page.member = None, cx),
            title,
            actions,
            col,
        )
    }
}
