//! The Overview tab: name, description, icon, and leaving or deleting the server.

use super::*;

impl Shell {
    pub(super) fn tab_overview(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = &s.spaces[&page.space];
        let (inst, space) = (page.inst.clone(), page.space);
        let editable = view::can_in_space(s, space, Permissions::MANAGE_SPACE);
        let is_owner = Some(st.space.owner_id) == s.me_id();

        // The icon on the left, with its buttons under it; the name and description beside it.
        let has_icon = st.space.icon.is_some();
        let marker = st.space.icon.as_ref().and_then(|file| {
            self.images
                .profile_marker(&inst, file, crate::images::AVATAR_PIXELS)
        });
        // Read from the image cache, not through the store again (it is held here).
        let picture =
            st.space
                .icon
                .as_ref()
                .and_then(|icon| match self.images.profile(&inst, icon.id) {
                    Some(crate::images::Img::Ready(image)) => Some(image.shown(self.animating())),
                    _ => None,
                });
        const ICON: f32 = 88.;
        let initial = st
            .space
            .name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        let icon_box = div()
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .size(px(ICON))
            .rounded(theme::radius_large())
            .bg(theme::accent_soft())
            .text_size(px(32.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::accent())
            .overflow_hidden()
            .children(marker)
            .child(match picture {
                Some(picture) => gpui_kit::img(picture)
                    .size(px(ICON))
                    .object_fit(gpui_kit::ObjectFit::Cover)
                    .id("space-icon-picture")
                    .into_any_element(),
                None => div().child(initial).into_any_element(),
            });
        let (pick_inst, remove_inst) = (inst.clone(), inst.clone());
        let icon_column = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .flex_shrink_0()
            .child(icon_box)
            .when(editable, |d| {
                d.child(crate::ui::button(
                    self,
                    "space-icon",
                    if has_icon { "Change" } else { "Upload" },
                    ButtonKind::Secondary,
                    true,
                    move |this, _, cx| {
                        this.pick_space_icon(pick_inst.clone(), space, cx);
                    },
                    cx,
                ))
                .when(has_icon, |d| {
                    d.child(crate::ui::button(
                        self,
                        "space-icon-remove",
                        "Remove",
                        ButtonKind::Secondary,
                        true,
                        move |this, _, cx| {
                            let req = UpdateSpaceRequest {
                                icon_id: Some(None),
                                ..UpdateSpaceRequest::default()
                            };
                            this.call_status(
                                &remove_inst,
                                "Icon removed",
                                move |r| async move { r.update_space(space, &req).await },
                                cx,
                            );
                        },
                        cx,
                    ))
                })
            });
        let fields = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(240.))
            .child(setting_below(
                "Server name",
                "",
                div().w_full().child(
                    crate::ui::TextField::new(&page.name)
                        .disabled(!editable)
                        .render(self, cx),
                ),
            ))
            .child(setting_below(
                "Description",
                "Shown on invite pages.",
                div().w_full().child(
                    crate::ui::TextField::new(&page.description)
                        .disabled(!editable)
                        .render(self, cx),
                ),
            ))
            // What the icon may be, under the fields rather than squeezed under the icon.
            .when(editable, |d| {
                d.child(muted(format!(
                    "Icon: {}",
                    crate::crop::CropFor::SpaceIcon(inst.clone(), space).rules()
                )))
            });
        let mut rows = vec![
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap(px(24.))
                .py(px(12.))
                .child(icon_column)
                .child(fields)
                .into_any_element(),
        ];
        if editable && page.overview_dirty {
            let save_key = (inst.clone(), space);
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(theme::secondary_size())
                            .text_color(theme::warning())
                            .child("You have unsaved changes."),
                    )
                    .child(crate::ui::button(
                        self,
                        "space-save",
                        "Save changes",
                        ButtonKind::Primary,
                        true,
                        move |this, _, cx| {
                            this.save_overview(save_key.clone(), cx);
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        let members = st.members.len();
        let channels = st
            .channels
            .values()
            .filter(|c| c.kind.has_messages())
            .count();
        let owner = s.display_name(Some(space), st.space.owner_id);
        let stat = |label: &'static str, value: String| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(120.))
                .gap(px(2.))
                .px(px(14.))
                .py(px(10.))
                .rounded(theme::radius_small())
                .bg(theme::background())
                .child(
                    div()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(label),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(theme::body_size())
                        .font_weight(FontWeight::MEDIUM)
                        .child(value),
                )
        };
        let mut about = vec![
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .py(px(12.))
                .child(stat("Owner", owner))
                .child(stat("Members", members.to_string()))
                .child(stat("Channels", channels.to_string()))
                .into_any_element(),
            setting_fit(
                "Server ID",
                "For bug reports and bots.",
                crate::ui::button(
                    self,
                    "space-copy-id",
                    self.copy_label("space-copy-id", "Copy"),
                    ButtonKind::Secondary,
                    true,
                    move |this, _, cx| {
                        this.copy_from("space-copy-id", space.to_string(), "Server ID", cx)
                    },
                    cx,
                ),
            ),
        ];
        if editable && s.has_feature(hermes_client_core::proto::compat::features::AFK_CHANNEL) {
            let now = match st.space.afk {
                Some(afk) => {
                    let name = (st.channels.get(&afk.channel_id))
                        .and_then(|c| c.name.clone())
                        .unwrap_or_else(|| "a channel you can't see".to_owned());
                    format!("People away for {} minutes go to {name}.", afk.minutes)
                }
                None => "Where people go who are away while in voice.".to_owned(),
            };
            let afk_inst = inst.clone();
            about.push(setting_fit(
                "AFK channel",
                &now,
                crate::ui::Button::new("space-afk", "Change")
                    .on_click(move |this, window, cx| {
                        this.open_form_afk(afk_inst.clone(), space, window, cx);
                    })
                    .render(self, cx),
            ));
        }
        if view::can_in_space(s, space, Permissions::CREATE_INVITES) {
            let invite_inst = inst.clone();
            about.push(setting_fit(
                "Invite people",
                "Creates a link that works for 7 days and copies it.",
                crate::ui::button(
                    self,
                    "space-invite",
                    "Copy invite link",
                    ButtonKind::Primary,
                    true,
                    move |this, window, cx| {
                        this.run_action(
                            Target::Space(invite_inst.clone(), space),
                            Action::InvitePeople,
                            window,
                            cx,
                        );
                    },
                    cx,
                ),
            ));
        }
        let danger_inst = inst.clone();
        let danger = if is_owner {
            setting_fit(
                "Delete server",
                "Deletes every channel and message for everyone. This cannot be undone. To keep \
                 the space, give it to someone else from the Members tab first.",
                crate::ui::button(
                    self,
                    "space-delete",
                    "Delete server",
                    ButtonKind::Danger,
                    true,
                    move |this, _, cx| {
                        this.cancel_closing("confirm");
                        this.confirm = Some((
                            Target::Space(danger_inst.clone(), space),
                            Action::DeleteSpace,
                        ));
                        cx.notify();
                    },
                    cx,
                ),
            )
        } else {
            setting_fit(
                "Leave server",
                "You will need a new invite to come back.",
                crate::ui::button(
                    self,
                    "space-leave",
                    "Leave server",
                    ButtonKind::Danger,
                    true,
                    move |this, _, cx| {
                        this.cancel_closing("confirm");
                        this.confirm = Some((
                            Target::Space(danger_inst.clone(), space),
                            Action::LeaveSpace,
                        ));
                        cx.notify();
                    },
                    cx,
                ),
            )
        };
        page_body(
            "Overview",
            (!editable).then_some("You need the Manage server permission to change these."),
            vec![
                group("Server profile", rows),
                group("About", about),
                group("Danger zone", vec![danger]),
            ],
        )
    }
}
