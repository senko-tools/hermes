//! The Roles tab: the list of roles and the editor of one.

use super::*;
use crate::ui::Named as _;

impl Shell {
    pub(super) fn tab_roles(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &s.spaces[&page.space];
        if let Some(draft) = page.role.as_ref().filter(|d| st.role(d.id).is_some()) {
            return self.role_editor(page, s, draft, cx);
        }
        let space = page.space;
        let can_manage = view::can_in_space(s, space, Permissions::MANAGE_ROLES);
        // How many members have each role, in one pass over the members.
        let mut counts = std::collections::HashMap::<Id, usize>::new();
        for role in st.members.values().flat_map(|m| &m.role_ids) {
            *counts.entry(*role).or_default() += 1;
        }
        let rows: Vec<AnyElement> = st
            .roles
            .iter()
            .map(|role| {
                let count = if role.is_everyone() {
                    st.members.len()
                } else {
                    counts.get(&role.id).copied().unwrap_or_default()
                };
                let id = role.id;
                let draggable = !role.is_everyone() && view::can_manage_role(s, space, role.id);
                let element = list_row(self, format!("role-{id}"), false, cx)
                    .aria_label(format!("{}, {count} member{}", role.name, plural(count)))
                    .h(px(40.))
                    .child(div().w(px(14.)).flex_shrink_0().when(draggable, |d| {
                        d.child(icon(assets::DRAG, 14., theme::text_tertiary()))
                    }))
                    .child(
                        div()
                            .size(px(10.))
                            .flex_shrink_0()
                            .rounded(px(5.))
                            .bg(role.color.map_or(theme::text_tertiary(), theme::rgb_u32)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(role.name.clone()))
                    .child(
                        div()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(format!("{count} member{}", plural(count))),
                    )
                    .child(opens())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_role(id, window, cx);
                    }));
                let element = if draggable {
                    self.with_list_drag(element, page, Kind::Role, id, role.name.clone(), cx)
                } else {
                    element
                };
                self.with_menu(element, Target::Role(page.inst.clone(), space, id), cx)
                    .into_any_element()
            })
            .collect();
        let create = can_manage.then(|| {
            crate::ui::button(
                self,
                "role-create",
                "Create role",
                ButtonKind::Secondary,
                true,
                |this, _, cx| this.create_role(cx),
                cx,
            )
        });
        // Several roles at once (#96); one role or member is in its menu.
        let view_as = s.can_view_as(space).then(|| {
            let inst = page.inst.clone();
            crate::ui::button(
                self,
                "role-view-as",
                "View server as…",
                ButtonKind::Secondary,
                true,
                move |this, window, cx| {
                    this.open_form_view_as_roles(inst.clone(), space, window, cx);
                },
                cx,
            )
        });
        let actions = (create.is_some() || view_as.is_some()).then(|| {
            div()
                .flex()
                .gap(px(8.))
                .children(view_as)
                .children(create)
                .into_any_element()
        });
        page_body_with(
            "Roles",
            actions,
            Some(
                "Roles give members permissions: each of their roles' and @everyone's. Higher \
                 roles can manage lower ones; drag a role to change the order.",
            ),
            vec![list_card(rows)],
        )
    }

    pub(super) fn role_editor(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        draft: &RoleDraft,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &s.spaces[&page.space];
        let space = page.space;
        // Deleted by someone else while open: nothing to show until the page notices.
        let Some(role) = st.role(draft.id) else {
            return div().into_any_element();
        };
        let id = role.id;
        let everyone = role.is_everyone();
        let editable = view::can_manage_role(s, space, id);
        // You cannot grant what you do not have (the owner and administrators have everything).
        let mine = s.permissions(space, None);
        let mut col: Vec<AnyElement> = Vec::new();
        let title = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .size(px(12.))
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .bg(role.color.map_or(theme::text_tertiary(), theme::rgb_u32)),
            )
            .child(heading(if everyone {
                "@everyone".to_owned()
            } else {
                role.name.clone()
            }))
            .into_any_element();
        if everyone {
            col.push(muted("What every member can do."));
        }
        if !editable {
            col.push(
                div()
                    .text_size(theme::caption_size())
                    .text_color(theme::warning())
                    .child(
                        "You can only edit roles below your own highest role, with Manage roles.",
                    )
                    .into_any_element(),
            );
        }
        let mut role_rows: Vec<AnyElement> = Vec::new();
        if !everyone {
            let name_row = setting_below(
                "Name",
                "",
                div().w_full().child(
                    crate::ui::TextField::new(&draft.name)
                        .disabled(!editable)
                        .render(self, cx),
                ),
            );
            let color_text = draft.color.read(cx).value().to_string();
            let parsed = parse_color(&color_text);
            let color_input = draft.color.clone();
            let swatches = SWATCHES
                .into_iter()
                .enumerate()
                .map(|(n, color)| {
                    let chosen = parsed == Ok(Some(color));
                    let input = color_input.clone();
                    div()
                        .id(("swatch", n))
                        .named(
                            gpui_kit::Role::Button,
                            format!("Colour {}", color_hex(color)),
                        )
                        .map(|d| {
                            crate::ui::quiet_tab_stop(
                                d,
                                self,
                                &SharedString::from(format!("swatch-{n}")),
                                cx,
                            )
                        })
                        .aria_toggled(chosen.into())
                        .size(px(20.))
                        .rounded(px(10.))
                        .bg(theme::rgb_u32(color))
                        .border_2()
                        .border_color(if chosen {
                            theme::text()
                        } else {
                            gpui_kit::rgba(0)
                        })
                        .when(editable, |d| d.cursor_pointer())
                        .on_click(cx.listener(move |_, _, window, cx| {
                            if editable {
                                input.update(cx, |input, cx| {
                                    input.set_value(color_hex(color), window, cx);
                                });
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect::<Vec<_>>();
            role_rows.push(setting_pair(
                name_row,
                setting_below(
                    "Color",
                    if parse_color(&color_text).is_err() {
                        "Use six hex digits, like #3498DB."
                    } else {
                        "Names show in their highest colored role's color."
                    },
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            crate::ui::TextField::new(&draft.color)
                                .disabled(!editable)
                                .render(self, cx),
                        )
                        .child(div().flex().flex_wrap().gap(px(6.)).children(swatches)),
                ),
            ));
            role_rows.push(setting_fit(
                "Show separately",
                "Members with this role get their own group in the member list.",
                {
                    let on = draft.hoist;
                    crate::ui::switch(
                        self,
                        "role-hoist",
                        on,
                        editable,
                        move |this, _, cx| {
                            if let Some(d) = this.open_page().and_then(|p| p.role.as_mut()) {
                                d.hoist = !on;
                            }
                            cx.notify();
                        },
                        cx,
                    )
                    .aria_label("Show separately")
                },
            ));
            role_rows.push(setting_fit(
                "Mentionable",
                "Anyone can @mention this role.",
                {
                    let on = draft.mentionable;
                    crate::ui::switch(
                        self,
                        "role-mention",
                        on,
                        editable,
                        move |this, _, cx| {
                            if let Some(d) = this.open_page().and_then(|p| p.role.as_mut()) {
                                d.mentionable = !on;
                            }
                            cx.notify();
                        },
                        cx,
                    )
                    .aria_label("Mentionable")
                },
            ));
            if editable {
                role_rows.push(setting_fit(
                    "Position",
                    "Higher roles can manage lower ones.",
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(crate::ui::button(
                            self,
                            "role-up",
                            "Move up",
                            ButtonKind::Secondary,
                            true,
                            move |this, _, cx| this.move_role(id, -1, cx),
                            cx,
                        ))
                        .child(crate::ui::button(
                            self,
                            "role-down",
                            "Move down",
                            ButtonKind::Secondary,
                            true,
                            move |this, _, cx| this.move_role(id, 1, cx),
                            cx,
                        )),
                ));
            }
            col.push(group("Role", role_rows));
        }
        for permission_group in PermissionGroup::ALL {
            let rows: Vec<AnyElement> = CATALOG
                .iter()
                .filter(|i| i.group == permission_group)
                .map(|info| {
                    let on = draft.permissions.contains(info.flag);
                    let grantable = editable && (on || mine.contains(info.flag));
                    let flag = info.flag;
                    setting_fit(
                        info.name,
                        info.description,
                        crate::ui::switch(
                            self,
                            format!("perm-{}", info.name),
                            on,
                            grantable,
                            move |this, _, cx| {
                                if let Some(d) = this.open_page().and_then(|p| p.role.as_mut()) {
                                    d.permissions.set(flag, !on);
                                }
                                cx.notify();
                            },
                            cx,
                        )
                        .aria_label(info.name),
                    )
                })
                .collect();
            col.push(group(permission_group.title(), rows));
        }
        let draft_name = draft.name.read(cx).value().trim().to_owned();
        let color_ok = parse_color(&draft.color.read(cx).value());
        let dirty = draft_name != role.name
            || color_ok != Ok(role.color)
            || draft.hoist != role.hoist
            || draft.mentionable != role.mentionable
            || draft.permissions != role.permissions;
        let valid = !draft_name.is_empty() && color_ok.is_ok();
        let mut buttons = div().flex().flex_wrap().items_center().gap(px(8.));
        if editable && !everyone {
            let inst = page.inst.clone();
            buttons = buttons.child(crate::ui::button(
                self,
                "role-delete",
                "Delete role",
                ButtonKind::Danger,
                true,
                move |this, _, cx| {
                    this.confirm =
                        Some((Target::Role(inst.clone(), space, id), Action::DeleteRole));
                    cx.notify();
                },
                cx,
            ));
        }
        if editable && dirty {
            buttons = buttons
                .child(crate::ui::button(
                    self,
                    "role-reset",
                    "Reset",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| this.select_role(id, window, cx),
                    cx,
                ))
                .when(valid, |d| {
                    d.child(crate::ui::button(
                        self,
                        "role-save",
                        "Save changes",
                        ButtonKind::Primary,
                        true,
                        |this, _, cx| this.save_role(cx),
                        cx,
                    ))
                });
        }
        item_page(
            self.back_line("Roles", |page| page.role = None, cx),
            title,
            buttons.into_any_element(),
            col,
        )
    }
}
