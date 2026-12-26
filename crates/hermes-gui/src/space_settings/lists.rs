//! The Invites, Reports, Bans and Audit log tabs, and the role list's dragging.

use super::*;

impl Shell {
    /// "Loading…", an error, or the empty text for a REST list; `None` once there are rows.
    pub(super) fn list_placeholder<T>(
        &self,
        remote: &Remote<T>,
        empty: bool,
        empty_text: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let text = match remote {
            Remote::Idle | Remote::Loading => return Some(theme::skeleton("list", 4)),
            Remote::Failed(err) => format!("Could not load: {err}"),
            Remote::Ready(_) if empty => empty_text.to_owned(),
            Remote::Ready(_) => return None,
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(muted(text))
                .child(crate::ui::button(
                    self,
                    "list-refresh",
                    "Refresh",
                    ButtonKind::Secondary,
                    true,
                    |this, _, cx| {
                        if let Some(tab) = this.open_page().map(|p| p.tab) {
                            this.set_space_tab(tab, true, cx);
                        }
                    },
                    cx,
                ))
                .into_any_element(),
        )
    }

    pub(super) fn tab_invites(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let space = page.space;
        let inst = page.inst.clone();
        let manage = view::can_in_space(s, space, Permissions::MANAGE_INVITES);
        let create_inst = inst.clone();
        let create = view::can_in_space(s, space, Permissions::CREATE_INVITES).then(|| {
            crate::ui::button(
                self,
                "invite-create",
                "Create invite…",
                ButtonKind::Primary,
                true,
                move |this, window, cx| {
                    this.open_form_invite(create_inst.clone(), space, window, cx);
                },
                cx,
            )
            .into_any_element()
        });
        let text = Some("Anyone with a valid link can join.");
        let mut rows: Vec<AnyElement> = Vec::new();
        if !manage {
            rows.push(muted(
                "Seeing everyone's invites needs the Manage invites permission.",
            ));
            return page_body_with("Invites", create, text, rows);
        }
        let list = page.invites.ready();
        if let Some(p) = self.list_placeholder(
            &page.invites,
            list.is_some_and(Vec::is_empty),
            "No invites yet.",
            cx,
        ) {
            rows.push(p);
            return page_body_with("Invites", create, text, rows);
        }
        let mut entries: Vec<AnyElement> = Vec::new();
        let now = now_ms();
        for (n, invite) in list.into_iter().flatten().enumerate() {
            let uses = match invite.max_uses {
                Some(max) if max > 0 => format!("{} / {max} uses", invite.uses),
                _ => format!("{} uses", invite.uses),
            };
            let expires = match invite.expires_at {
                Some(at) if at <= now => "expired".to_owned(),
                Some(at) => format!(
                    "expires {}",
                    time::format(at, "%Y-%m-%d %H:%M", self.utc_offset)
                ),
                None => "never expires".to_owned(),
            };
            let creator = invite.creator_id.map_or_else(
                || "the server".to_owned(),
                |c| s.display_name(Some(space), c),
            );
            let (copy_inst, copy_code) = (inst.clone(), invite.code.clone());
            let (revoke_inst, revoke_code) = (inst.clone(), invite.code.clone());
            let row = space_settings_list_row(
                crate::ui::said(
                    div()
                        .font_family(theme::mono_font())
                        .text_size(theme::secondary_size())
                        .child(invite.code.clone()),
                    invite.code.clone(),
                ),
                muted(format!("{uses} · {expires} · by {creator}")),
            );
            entries.push(
                row.child(crate::ui::button(
                    self,
                    format!("invite-copy-{n}"),
                    self.copy_label(&format!("invite-copy-{}", invite.code), "Copy link"),
                    ButtonKind::Secondary,
                    true,
                    move |this, _, cx| {
                        if let Some(link) = this.core.invite_link(&copy_inst, &copy_code) {
                            this.copy_from(
                                format!("invite-copy-{copy_code}"),
                                link,
                                "Invite link",
                                cx,
                            );
                        }
                    },
                    cx,
                ))
                .child(crate::ui::button(
                    self,
                    format!("invite-revoke-{n}"),
                    "Revoke",
                    ButtonKind::Danger,
                    true,
                    move |this, _, cx| {
                        this.cancel_closing("confirm");
                        this.confirm = Some((
                            Target::Invite(revoke_inst.clone(), space, revoke_code.clone()),
                            Action::RevokeInvite,
                        ));
                        cx.notify();
                    },
                    cx,
                ))
                .into_any_element(),
            );
        }
        rows.push(group_card(entries).into_any_element());
        page_body_with("Invites", create, text, rows)
    }

    pub(super) fn tab_reports(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const TEXT: Option<&str> = Some(
            "Messages people reported. A report shows what the reporter chose to share: the server \
             cannot read encrypted messages.",
        );
        let mut rows: Vec<AnyElement> = Vec::new();
        let list = page.reports.ready();
        if let Some(p) = self.list_placeholder(
            &page.reports,
            list.is_some_and(Vec::is_empty),
            "Nothing has been reported.",
            cx,
        ) {
            rows.push(p);
            return page_body("Reports", TEXT, rows);
        }
        let mut entries: Vec<AnyElement> = Vec::new();
        for report in list.into_iter().flatten() {
            let (inst, space, id) = (page.inst.clone(), page.space, report.id);
            let jump_inst = page.inst.clone();
            let (channel, message) = (report.channel_id, report.message_id);
            let who = |user: Id| s.display_name(Some(space), user);
            let row = space_settings_list_row(
                crate::ui::said(
                    div().text_size(theme::secondary_size()).child(format!(
                        "{} about {}: {}",
                        who(report.reporter_id),
                        who(report.author_id),
                        report.reason
                    )),
                    format!(
                        "{} about {}: {}",
                        who(report.reporter_id),
                        who(report.author_id),
                        report.reason
                    ),
                ),
                muted(report.excerpt.clone()),
            );
            entries.push(
                row.child(crate::ui::button(
                    self,
                    format!("report-open-{id}"),
                    "Go to it",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.close_pages(cx);
                        this.jump_to(jump_inst.clone(), channel, message, window, cx);
                    },
                    cx,
                ))
                .child(crate::ui::button(
                    self,
                    format!("report-done-{id}"),
                    "Dealt with",
                    ButtonKind::Secondary,
                    true,
                    move |this, _, cx| {
                        let core = this.core.clone();
                        let inst = inst.clone();
                        this.run(
                            cx,
                            async move {
                                core.rest(&inst)?
                                    .resolve_report(space, id)
                                    .await
                                    .map_err(|e| e.to_string())
                            },
                            |this, result, _, cx| match result {
                                Ok(()) => this.set_space_tab(Tab::Reports, true, cx),
                                Err(err) => this.error(err, cx),
                            },
                        );
                    },
                    cx,
                ))
                .into_any_element(),
            );
        }
        rows.push(group_card(entries).into_any_element());
        page_body("Reports", TEXT, rows)
    }

    pub(super) fn tab_bans(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let inst = page.inst.clone();
        let space = page.space;
        const TEXT: Option<&str> = Some(
            "Banned people cannot rejoin with an invite. Ban someone from the Members tab or by \
             right-clicking them.",
        );
        let mut rows: Vec<AnyElement> = Vec::new();
        let list = page.bans.ready();
        if let Some(p) = self.list_placeholder(
            &page.bans,
            list.is_some_and(Vec::is_empty),
            "Nobody is banned.",
            cx,
        ) {
            rows.push(p);
            return page_body("Bans", TEXT, rows);
        }
        let mut entries: Vec<AnyElement> = Vec::new();
        for ban in list.into_iter().flatten() {
            let reason = ban
                .reason
                .clone()
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "no reason given".to_owned());
            let when = time::format(ban.created_at, "%Y-%m-%d", self.utc_offset);
            let by = (ban.banned_by)
                .map(|by| format!(" by {}", s.display_name(Some(space), by)))
                .unwrap_or_default();
            let end = match ban.expires_at {
                Some(end) => format!("ends {}", self.day_and_time(end)),
                None => "for good".to_owned(),
            };
            let user = ban.user.id;
            let unban_inst = inst.clone();
            let row = space_settings_list_row(
                crate::ui::said(
                    div().text_size(theme::secondary_size()).child(format!(
                        "{} (@{})",
                        ban.user.name(),
                        ban.user.username
                    )),
                    format!("{} (@{})", ban.user.name(), ban.user.username),
                ),
                muted(format!("{reason} · {when}{by} · {end}")),
            );
            entries.push(
                row.child(crate::ui::button(
                    self,
                    format!("unban-{user}"),
                    "Unban",
                    ButtonKind::Secondary,
                    true,
                    move |this, _, cx| {
                        let core = this.core.clone();
                        let inst = unban_inst.clone();
                        this.run(
                            cx,
                            async move {
                                core.rest(&inst)?.unban(space, user).await?;
                                Ok::<_, CoreError>(())
                            },
                            |this, result, _, cx| match result {
                                Ok(()) => this.set_space_tab(Tab::Bans, true, cx),
                                Err(err) => {
                                    this.error(format!("could not unban: {err}"), cx);
                                }
                            },
                        );
                    },
                    cx,
                ))
                .into_any_element(),
            );
        }
        rows.push(group_card(entries).into_any_element());
        page_body("Bans", TEXT, rows)
    }

    pub(super) fn tab_audit(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let refresh = crate::ui::button(
            self,
            "audit-refresh",
            "Refresh",
            ButtonKind::Secondary,
            true,
            |this, _, cx| this.set_space_tab(Tab::Audit, true, cx),
            cx,
        )
        .into_any_element();
        let list = page.audit.ready();
        if let Some(p) = self.list_placeholder(
            &page.audit,
            list.is_some_and(Vec::is_empty),
            "Nothing has been changed yet.",
            cx,
        ) {
            return page_body_with("Audit log", Some(refresh), None, vec![p]);
        }
        let entries: Vec<AnyElement> = list
            .into_iter()
            .flatten()
            .map(|entry| {
                let (text, details) = describe(s, page.space, entry);
                crate::settings::log_entry(
                    text,
                    details,
                    time::format(entry.created_at, "%Y-%m-%d %H:%M", self.utc_offset),
                )
            })
            .collect();
        let mut parts = vec![group_card(entries).into_any_element()];
        if page.audit_more {
            let before = list.and_then(|l| l.last()).map(|e| e.id);
            parts.push(centered(crate::ui::button(
                self,
                "audit-more",
                "Load older entries",
                ButtonKind::Secondary,
                true,
                move |this, _, cx| this.load_audit(before, cx),
                cx,
            )));
        }
        page_body_with("Audit log", Some(refresh), None, parts)
    }

    /// Lets a role row be dragged onto another of the roles' list.
    pub(super) fn with_list_drag(
        &self,
        element: gpui_kit::Stateful<gpui_kit::Div>,
        page: &SpacePage,
        kind: Kind,
        id: Id,
        name: String,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let item = Item {
            inst: page.inst.clone(),
            space: page.space,
            kind,
            id,
        };
        let (target, over) = (item.clone(), item.clone());
        element
            .on_drag(item, move |_, _, _, cx| cx.new(|_| Ghost(name.clone())))
            .drag_over::<Item>(move |style, dragged, _, _| {
                // Where it would land: tinted with the accent.
                if dragged.can_drop_on(&over) {
                    style.bg(theme::alpha(theme::accent(), 0.18))
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, dragged: &Item, _, cx| {
                if dragged.can_drop_on(&target) {
                    this.drop_role(dragged.clone(), target.clone(), cx);
                }
            }))
    }
}
