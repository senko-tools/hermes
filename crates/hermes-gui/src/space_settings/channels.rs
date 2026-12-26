//! The Channels tab: the channel list and one channel's settings and permissions.

use super::*;

impl Shell {
    pub(super) fn tab_channels(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let space = page.space;
        if let Some(channel) = page.channel.and_then(|id| s.channel(id))
            && channel.space_id == Some(space)
        {
            return self.channel_detail(page, s, channel.id, cx);
        }
        let inst = page.inst.clone();
        let manage = view::can_in_space(s, space, Permissions::MANAGE_CHANNELS);
        let tree = view::channel_tree(s, space);
        // What each row is, for where a drop near it lands: a category is open when channels
        // follow it (this list never folds).
        {
            let mut shapes = self.sidebar_order.borrow_mut();
            shapes.clear();
            for (n, c) in tree.iter().enumerate() {
                let shape = match c.kind {
                    ChannelKind::Category => Shape::Category {
                        open: tree.get(n + 1).is_some_and(|next| next.depth > 0),
                    },
                    _ => Shape::Channel,
                };
                shapes.insert(c.id, (shape, c.depth > 0));
            }
        }
        let rows: Vec<AnyElement> = tree
            .into_iter()
            .map(|c| {
                let id = c.id;
                let glyph = match c.kind {
                    ChannelKind::Category => assets::CHEVRON_DOWN,
                    ChannelKind::Voice => assets::VOLUME,
                    ChannelKind::Feed => assets::FEED,
                    _ => assets::POUND,
                };
                let category = c.kind == ChannelKind::Category;
                let element = list_row(self, format!("settings-channel-{id}"), false, cx)
                    .aria_label(c.name.clone())
                    .h(px(36.))
                    .when(c.depth > 0, |d| d.pl(px(28.)))
                    .child(icon(glyph, 16., theme::text_tertiary()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(category, |d| {
                                d.text_size(theme::caption_size())
                                    .text_color(theme::category_text())
                            })
                            .child(if category {
                                c.name.to_uppercase()
                            } else {
                                c.name.clone()
                            }),
                    )
                    .child(opens())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_settings_channel(id, window, cx);
                    }));
                let element = if manage {
                    let item = Item {
                        inst: page.inst.clone(),
                        space,
                        kind: Kind::Channel,
                        id,
                    };
                    self.channel_drag(element, item, c.name.clone(), cx)
                } else {
                    element
                };
                self.with_menu(element, Target::Channel(inst.clone(), id), cx)
                    .into_any_element()
            })
            .collect();
        let actions = manage.then(|| {
            let (channel_inst, category_inst) = (inst.clone(), inst.clone());
            // Not `settings::wrap()`: that is as wide as its parent, and it squeezed the title
            // to a letter per line.
            div()
                .flex()
                .gap(px(8.))
                .child(crate::ui::button(
                    self,
                    "channel-create",
                    "+ Channel",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.open_form_create_channel(
                            channel_inst.clone(),
                            space,
                            None,
                            window,
                            cx,
                        );
                    },
                    cx,
                ))
                .child(crate::ui::button(
                    self,
                    "category-create",
                    "+ Category",
                    ButtonKind::Secondary,
                    true,
                    move |this, window, cx| {
                        this.open_form_create_category(category_inst.clone(), space, window, cx);
                    },
                    cx,
                ))
                .into_any_element()
        });
        let rows = if manage {
            // The whole list takes a dragged channel, gaps and the space under it too.
            let list = div()
                .id("settings-channel-list")
                .flex()
                .flex_col()
                .flex_grow(1.)
                .gap(px(1.))
                .children(rows)
                .child(self.channel_end_drop(
                    div().id("channel-list-end").flex_grow(1.).min_h(px(8.)),
                    cx,
                ));
            vec![
                self.channel_list_drop(list, inst.clone(), space, cx)
                    .into_any_element(),
            ]
        } else {
            rows
        };
        page_body_with(
            "Channels",
            actions,
            Some(if manage {
                "Drag channels to reorder them, or onto a category to move them into it. Open \
                 one to change what each role may do in it."
            } else {
                "Open a channel to see what each role may do in it. Changing them needs the \
                 Manage channels permission."
            }),
            vec![list_card(rows)],
        )
    }

    pub(super) fn channel_detail(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        id: Id,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(channel) = s.channel(id) else {
            return div().into_any_element();
        };
        let st = &s.spaces[&page.space];
        let space = page.space;
        let inst = page.inst.clone();
        // Reordering is checked space-wide on the server, editing and deleting in the channel.
        let manage = view::can_in_space(s, space, Permissions::MANAGE_CHANNELS);
        let manage_here = view::can(s, id, Permissions::MANAGE_CHANNELS);
        let category = channel.kind == ChannelKind::Category;
        let kind = match channel.kind {
            ChannelKind::Category => "Category",
            ChannelKind::Voice => "Voice channel",
            ChannelKind::Feed => "Feed channel, not encrypted",
            _ => "Text channel",
        };
        let glyph = match channel.kind {
            ChannelKind::Category => assets::CHEVRON_DOWN,
            ChannelKind::Voice => assets::VOLUME,
            ChannelKind::Feed => assets::FEED,
            _ => assets::POUND,
        };
        let title = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(icon(glyph, 20., theme::text_tertiary()))
            .child(heading(channel.name.clone().unwrap_or_default()))
            .into_any_element();
        let about = match channel.topic.as_deref() {
            Some(topic) if !topic.is_empty() => format!("{kind} · {topic}"),
            _ => kind.to_owned(),
        };
        let mut col: Vec<AnyElement> = Vec::new();
        let actions = if manage || manage_here {
            let (edit_inst, here_inst, delete_inst) = (inst.clone(), inst.clone(), inst.clone());
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .when(manage_here, |d| {
                    d.child(crate::ui::button(
                        self,
                        "channel-edit",
                        "Edit…",
                        ButtonKind::Secondary,
                        true,
                        move |this, window, cx| {
                            this.open_form_edit_channel(edit_inst.clone(), id, window, cx);
                        },
                        cx,
                    ))
                })
                .when(manage, |d| {
                    d.child(crate::ui::button(
                        self,
                        "channel-up",
                        "Move up",
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| this.move_channel_step(id, -1, cx),
                        cx,
                    ))
                    .child(crate::ui::button(
                        self,
                        "channel-down",
                        "Move down",
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| this.move_channel_step(id, 1, cx),
                        cx,
                    ))
                })
                .when(category && manage, |d| {
                    d.child(crate::ui::button(
                        self,
                        "channel-here",
                        "+ Channel here",
                        ButtonKind::Secondary,
                        true,
                        move |this, window, cx| {
                            this.open_form_create_channel(
                                here_inst.clone(),
                                space,
                                Some(id),
                                window,
                                cx,
                            );
                        },
                        cx,
                    ))
                })
                .when(manage_here, |d| {
                    d.child(crate::ui::button(
                        self,
                        "channel-delete",
                        if category {
                            "Delete category"
                        } else {
                            "Delete channel"
                        },
                        ButtonKind::Danger,
                        true,
                        move |this, _, cx| {
                            this.cancel_closing("confirm");
                            this.confirm = Some((
                                Target::Channel(delete_inst.clone(), id),
                                Action::DeleteChannel,
                            ));
                            cx.notify();
                        },
                        cx,
                    ))
                })
                .into_any_element()
        } else {
            div().into_any_element()
        };
        col.push(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(muted(about))
                .child(muted(if category {
                    "What each role may do in this category: \u{2715} denies, / follows the \
                     role's normal permissions, \u{2713} allows. Channels inside it keep their \
                     own settings."
                } else {
                    "What each role may do in this channel: \u{2715} denies it here, / follows \
                     the role's normal permissions, \u{2713} allows it here."
                }))
                .into_any_element(),
        );
        // Every role can be picked from the dropdown; the ones with overrides here are named
        // under it.
        let current = page.override_role;
        if channel.kind == ChannelKind::Feed && manage_here {
            col.push(self.webhook_section(page, s, id, cx));
        }
        let with_overrides: Vec<String> = st
            .roles
            .iter()
            .filter(|r| channel.overrides.iter().any(|o| o.role_id == r.id))
            .map(|r| r.name.clone())
            .collect();
        if let Some(role_id) = current.filter(|r| st.role(*r).is_some()) {
            let ov = channel.overrides.iter().find(|o| o.role_id == role_id);
            let role_name = st.role(role_id).map(|r| r.name.clone()).unwrap_or_default();
            let access = override_access(s, space, id, role_id);
            // Some toggles are off because they would allow or deny what I do not have.
            let mut limited = false;
            let clear_inst = inst.clone();
            let _ = &role_name;
            let picker = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .children(page.override_select.as_ref().map(|(state, _)| {
                    crate::ui::dropdown("Role", state, crate::ui::DropWidth::Medium)
                }))
                .when(access.is_some() && ov.is_some(), |d| {
                    d.child(crate::ui::button(
                        self,
                        "override-clear",
                        "Remove override",
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| {
                            this.call_status(
                                &clear_inst,
                                "Override removed",
                                move |r| async move { r.delete_override(id, role_id).await },
                                cx,
                            );
                        },
                        cx,
                    ))
                });
            col.push(group(
                "Permissions",
                vec![setting_fit(
                    "Role",
                    &if with_overrides.is_empty() {
                        "No role has overrides here yet.".to_owned()
                    } else {
                        format!("Overrides here: {}", with_overrides.join(", "))
                    },
                    picker,
                )],
            ));
            for permission_group in PermissionGroup::ALL {
                let entries: Vec<_> = CATALOG
                    .iter()
                    .filter(|i| i.group == permission_group && i.channel)
                    // Text channels do not use voice bits, voice channels no message bits.
                    .filter(|i| match channel.kind {
                        ChannelKind::Text | ChannelKind::Feed => i.group != PermissionGroup::Voice,
                        ChannelKind::Voice => i.group != PermissionGroup::Text,
                        _ => true,
                    })
                    .collect();
                if entries.is_empty() {
                    continue;
                }
                let rows = entries
                    .into_iter()
                    .map(|info| {
                        let state = Tri::of(ov, info.flag);
                        let flag = info.flag;
                        // Short: a cross, a slash and a tick (as the line above explains),
                        // so a long column of them does not run across the card.
                        const TRIS: [Tri; 3] = [Tri::Deny, Tri::Inherit, Tri::Allow];
                        let options = TRIS
                            .iter()
                            .map(|tri| {
                                let allowed = override_change_allowed(access, ov, flag, *tri);
                                limited |= access.is_some() && !allowed;
                                match tri {
                                    Tri::Deny => crate::ui::Segment::with(
                                        crate::ui::icon_preview(assets::CLOSE),
                                        "",
                                    ),
                                    Tri::Inherit => crate::ui::Segment::new("/"),
                                    Tri::Allow => crate::ui::Segment::with(
                                        crate::ui::icon_preview(assets::CHECK),
                                        "",
                                    ),
                                }
                                .enabled(allowed)
                            })
                            .collect();
                        setting_fit(
                            info.name,
                            info.description,
                            crate::ui::segmented(
                                self,
                                format!("override-{}", info.name),
                                options,
                                TRIS.iter().position(|t| *t == state),
                                true,
                                move |this, n, _, cx| this.set_override(flag, TRIS[n], cx),
                                cx,
                            ),
                        )
                    })
                    .collect();
                col.push(group(permission_group.title(), rows));
            }
            let have = s.channel_permissions(id);
            if !have.contains(Permissions::MANAGE_CHANNELS | Permissions::MANAGE_ROLES) {
                col.push(muted(
                    "Changing these needs both Manage channels and Manage roles.",
                ));
            } else if access.is_none() {
                col.push(muted(
                    "You can only change the overrides of @everyone, your own roles and roles \
                     below your highest one.",
                ));
            } else if limited {
                col.push(muted(
                    "You can only allow or deny permissions you have in this channel yourself.",
                ));
            }
        }
        item_page(
            self.back_line("Channels", |page| page.channel = None, cx),
            title,
            actions,
            col,
        )
    }
}
