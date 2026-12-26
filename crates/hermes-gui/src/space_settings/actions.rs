//! What the page changes: the overview, roles, overrides, channel order, member roles.

use super::*;

impl Shell {
    /// An invite was made from the form: the list shows it.
    pub fn invite_created(&mut self, inst: InstanceId, space: Id, cx: &mut Context<Self>) {
        if self.open_space_page == Some((inst, space)) {
            self.set_space_tab(Tab::Invites, true, cx);
        }
    }

    pub(super) fn save_overview(&mut self, key: (InstanceId, Id), cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some(page) = self.space_pages.get(&key) else {
            return;
        };
        let name = page.name.read(cx).value().trim().to_owned();
        let description = page.description.read(cx).value().trim().to_owned();
        // Only the fields edited since they were filled in, so saving one does not undo
        // someone else's change to the other.
        let (loaded_name, loaded_description) = &page.overview_loaded;
        let req = UpdateSpaceRequest {
            name: (name != loaded_name.trim()).then(|| name.clone()),
            description: (description != loaded_description.trim())
                .then(|| (!description.is_empty()).then(|| description.clone())),
            icon_id: None,
            afk: None,
        };
        let core = self.core.clone();
        let (inst, space) = key.clone();
        self.run(
            cx,
            async move {
                core.rest(&inst)?.update_space(space, &req).await?;
                Ok::<_, CoreError>(())
            },
            move |this, result, _, cx| match result {
                Ok(()) => {
                    if let Some(page) = this.space_pages.get_mut(&key) {
                        page.overview_dirty = false;
                        page.overview_loaded = (name, description);
                    }
                    this.success("Server saved", cx);
                }
                Err(err) => this.error(format!("could not save: {err}"), cx),
            },
        );
    }

    pub(super) fn pick_space_icon(&mut self, inst: InstanceId, space: Id, cx: &mut Context<Self>) {
        self.pick_picture(crate::crop::CropFor::SpaceIcon(inst, space), cx);
    }

    /// Starts editing `role` from the store.
    pub fn select_role(&mut self, role: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let found = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space)?.role(role).cloned())
        };
        let Some(found) = found else {
            return;
        };
        let field = |value: String,
                     placeholder: &'static str,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(placeholder);
                input.set_value(value, window, cx);
                input
            })
        };
        let name = field(found.name.clone(), "Role name", window, cx);
        let color = field(
            found.color.map(color_hex).unwrap_or_default(),
            "#RRGGBB or empty",
            window,
            cx,
        );
        let events = vec![
            cx.subscribe_in(&name, window, |this, _, event, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.save_role(cx),
                _ => {}
            }),
            cx.subscribe_in(&color, window, |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        if let Some(page) = self.open_page() {
            page.role = Some(RoleDraft {
                id: found.id,
                name,
                color,
                hoist: found.hoist,
                mentionable: found.mentionable,
                permissions: found.permissions,
                _inputs: events,
            });
        }
        cx.notify();
    }

    pub(super) fn create_role(&mut self, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let req = CreateRoleRequest {
                    name: "new role".into(),
                    color: None,
                    hoist: None,
                    mentionable: None,
                    permissions: None,
                };
                let role = core.rest(&inst)?.create_role(space, &req).await?;
                Ok::<_, CoreError>(role.id)
            },
            |this, result, window, cx| match result {
                Ok(role) => {
                    this.select_role(role, window, cx);
                    this.info("Role created: give it a name and permissions", cx);
                }
                Err(err) => this.error(format!("could not create the role: {err}"), cx),
            },
        );
    }

    /// The PATCH for what changed against the stored role; `Err` if the color does not parse.
    pub(super) fn role_changes(
        &self,
        draft: &RoleDraft,
        role: &Role,
        cx: &Context<Self>,
    ) -> Result<UpdateRoleRequest, ()> {
        let color = parse_color(&draft.color.read(cx).value())?;
        let name = draft.name.read(cx).value().trim().to_owned();
        Ok(UpdateRoleRequest {
            name: (name != role.name && !role.is_everyone()).then_some(name),
            color: (color != role.color).then_some(color),
            hoist: (draft.hoist != role.hoist).then_some(draft.hoist),
            mentionable: (draft.mentionable != role.mentionable).then_some(draft.mentionable),
            permissions: (draft.permissions != role.permissions).then_some(draft.permissions),
        })
    }

    pub(super) fn save_role(&mut self, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some(key) = self.open_space_page.clone() else {
            return;
        };
        let (inst, space) = key.clone();
        let Some(draft) = self.space_pages.get(&key).and_then(|p| p.role.as_ref()) else {
            return;
        };
        let id = draft.id;
        let role = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space)?.role(id).cloned())
        };
        let Some(req) = role.and_then(|r| self.role_changes(draft, &r, cx).ok()) else {
            self.error("the color must be six hex digits, like #3498DB", cx);
            return;
        };
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let role = core.rest(&inst)?.update_role(space, id, &req).await?;
                Ok::<_, CoreError>(role.name)
            },
            |this, result, _, cx| match result {
                Ok(name) => this.success(format!("Role {name} saved"), cx),
                Err(err) => this.error(format!("could not save the role: {err}"), cx),
            },
        );
    }

    pub(super) fn move_role(&mut self, role: Id, delta: isize, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let moves = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space))
                .map(|st| {
                    let list: Vec<_> = st.roles.iter().filter(|r| !r.is_everyone()).collect();
                    let i = list.iter().position(|r| r.id == role);
                    let j = i.and_then(|i| i.checked_add_signed(delta));
                    match (i, j.and_then(|j| list.get(j))) {
                        (Some(_), Some(onto)) => reorder_roles(&st.roles, role, onto.id),
                        _ => Vec::new(),
                    }
                })
                .unwrap_or_default()
        };
        self.send_role_order(&inst, space, moves, cx);
    }

    pub(super) fn send_role_order(
        &self,
        inst: &InstanceId,
        space: Id,
        moves: Vec<RolePosition>,
        cx: &mut Context<Self>,
    ) {
        // Its callers refuse while previewing (`settings_refused`).
        if moves.is_empty() {
            return;
        }
        self.call_status(
            inst,
            "Roles reordered",
            move |r| async move { r.reorder_roles(space, &moves).await },
            cx,
        );
    }

    /// A role was dropped on another.
    pub fn drop_role(&mut self, dragged: Item, target: Item, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let moves = {
            let store = self.core.store();
            store.instance(&dragged.inst).and_then(|s| {
                if !view::can_manage_role(s, dragged.space, dragged.id) {
                    return None;
                }
                s.spaces
                    .get(&dragged.space)
                    .map(|st| reorder_roles(&st.roles, dragged.id, target.id))
            })
        };
        self.send_role_order(&dragged.inst, dragged.space, moves.unwrap_or_default(), cx);
    }

    pub fn select_settings_channel(
        &mut self,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let (first, roles) = {
            let store = self.core.store();
            let s = store.instance(&inst);
            let first = s
                .and_then(|s| s.channel(channel))
                .and_then(|c| c.overrides.first().map(|o| o.role_id));
            let roles: Vec<(Id, String)> = s
                .and_then(|s| s.spaces.get(&space))
                .map(|st| st.roles.iter().map(|r| (r.id, r.name.clone())).collect())
                .unwrap_or_default();
            (first, roles)
        };
        let current = first.unwrap_or(space);
        // The roles whose overrides can be shown; which have some is said under it, so it
        // stays right as overrides come and go.
        let choices: Vec<DeviceChoice> = roles
            .iter()
            .map(|(id, name)| DeviceChoice {
                value: id.to_string(),
                name: SharedString::from(name.clone()),
            })
            .collect();
        let selected = roles.iter().position(|(id, _)| *id == current).unwrap_or(0);
        let state = cx.new(|cx| {
            SelectState::new(
                choices,
                Some(gpui_kit::component::IndexPath::new(selected)),
                window,
                cx,
            )
        });
        let events = cx.subscribe(
            &state,
            |this, _, event: &SelectEvent<Vec<DeviceChoice>>, cx| {
                if let SelectEvent::Confirm(Some(value)) = event
                    && let Ok(role) = value.parse::<u64>()
                {
                    if let Some(page) = this.open_page() {
                        page.override_role = Some(Id::from(role));
                    }
                    cx.notify();
                }
            },
        );
        if let Some(page) = self.open_page() {
            page.channel = Some(channel);
            page.override_role = Some(current);
            page.override_select = Some((state, events));
        }
        let feed = {
            let store = self.core.store();
            let s = store.instance(&inst);
            s.is_some_and(|s| {
                s.is_feed(channel) && view::can(s, channel, Permissions::MANAGE_CHANNELS)
            })
        };
        if feed {
            self.load_webhooks(inst, channel, cx);
        }
        cx.notify();
    }

    pub(super) fn set_override(&mut self, flag: Permissions, tri: Tri, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some(key) = self.open_space_page.clone() else {
            return;
        };
        let Some((channel, role)) = self
            .space_pages
            .get(&key)
            .and_then(|p| Some((p.channel?, p.override_role?)))
        else {
            return;
        };
        let inst = key.0;
        let current = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.channel(channel))
                .and_then(|c| c.overrides.iter().find(|o| o.role_id == role).copied())
        };
        let (allow, deny) = current.map_or_else(Default::default, |o| (o.allow, o.deny));
        let (allow, deny) = tri.apply(allow, deny, flag);
        if allow.is_empty() && deny.is_empty() {
            self.call_status(
                &inst,
                "Permission reset",
                move |r| async move { r.delete_override(channel, role).await },
                cx,
            );
            return;
        }
        let req = OverrideRequest { allow, deny };
        let text = match tri {
            Tri::Allow => "Allowed",
            Tri::Deny => "Denied",
            Tri::Inherit => "Permission reset",
        };
        self.call_status(
            &inst,
            text,
            move |r| async move { r.set_override(channel, role, &req).await },
            cx,
        );
    }

    pub(super) fn move_channel_step(&mut self, channel: Id, delta: i32, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let moves = {
            let store = self.core.store();
            store
                .instance(&inst)
                .map(|s| view::step_channel(s, space, channel, delta))
                .unwrap_or_default()
        };
        if moves.is_empty() {
            return;
        }
        self.call_status(
            &inst,
            "Channel moved",
            move |r| async move { r.reorder_channels(space, &moves).await },
            cx,
        );
    }

    pub(super) fn set_member_role(&mut self, user: Id, role: Id, on: bool, cx: &mut Context<Self>) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        let roles = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.member(space, user))
                .map(|m| m.role_ids.clone())
        };
        let Some(mut roles) = roles else {
            return;
        };
        roles.retain(|r| *r != role);
        if on {
            roles.push(role);
        }
        let req = UpdateMemberRequest {
            nickname: None,
            role_ids: Some(roles),
        };
        self.call_status(
            &inst,
            if on { "Role given" } else { "Role taken away" },
            move |r| async move { r.update_member(space, Some(user), &req).await },
            cx,
        );
    }

    pub(super) fn patch_voice(
        &mut self,
        user: Id,
        req: VoiceStatePatchRequest,
        ok: &str,
        cx: &mut Context<Self>,
    ) {
        if self.settings_refused(cx) {
            return;
        }
        let Some((inst, space)) = self.open_space_page.clone() else {
            return;
        };
        self.call_status(
            &inst,
            ok,
            move |r| async move { r.update_voice_state(space, user, &req).await },
            cx,
        );
    }

    /// Menu actions that open or act on the space settings. `false` if this is not one.
    pub fn run_space_action(
        &mut self,
        target: &Target,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (target.clone(), action) {
            (Target::Space(inst, space), Action::SpaceInfo) => {
                self.open_space_info(inst, space, cx);
            }
            (Target::Space(inst, space), Action::SpaceSettings) => {
                self.open_space_settings(inst, space, Tab::Overview, window, cx);
            }
            (Target::Channel(inst, channel), Action::ChannelPermissions) => {
                let space = self
                    .core
                    .store()
                    .instance(&inst)
                    .and_then(|s| s.space_of(channel));
                if let Some(space) = space {
                    self.open_space_settings(inst, space, Tab::Channels, window, cx);
                    self.select_settings_channel(channel, window, cx);
                }
            }
            (Target::Member(inst, Some(space), user), Action::ManageRoles) => {
                self.open_space_settings(inst, space, Tab::Members, window, cx);
                if let Some(page) = self.open_page() {
                    page.member = Some(user);
                }
            }
            (Target::Role(inst, space, role), Action::ViewServerAs) => {
                // `@everyone` alone is an empty list: it is always counted.
                let roles = if role == space { vec![] } else { vec![role] };
                self.start_view_as(inst, space, ViewAs::Roles(roles), window, cx);
            }
            (Target::Member(inst, Some(space), user), Action::ViewServerAs) => {
                self.start_view_as(inst, space, ViewAs::Member(user), window, cx);
            }
            (Target::Space(inst, space), Action::StopViewingAs) => {
                self.stop_view_as(inst, space, cx);
            }
            (Target::Role(inst, space, role), Action::EditRole) => {
                self.open_space_settings(inst, space, Tab::Roles, window, cx);
                self.select_role(role, window, cx);
            }
            (Target::Role(inst, space, role), Action::DeleteRole) => {
                if let Some(page) = self.space_pages.get_mut(&(inst.clone(), space))
                    && page.role.as_ref().is_some_and(|r| r.id == role)
                {
                    page.role = None;
                }
                self.call_status(
                    &inst,
                    "Role deleted",
                    move |r| async move { r.delete_role(space, role).await },
                    cx,
                );
            }
            (Target::Invite(inst, _, code), Action::CopyInviteLink) => {
                if let Some(link) = self.core.invite_link(&inst, &code) {
                    self.copy(link, "Invite link", cx);
                }
            }
            (Target::Invite(inst, space, code), Action::RevokeInvite) => {
                let core = self.core.clone();
                let target = inst.clone();
                self.run(
                    cx,
                    async move {
                        core.rest(&target)?.delete_invite(&code).await?;
                        Ok::<_, CoreError>(())
                    },
                    move |this, result, _, cx| match result {
                        Ok(()) => this.invite_created(inst, space, cx),
                        Err(err) => this.error(format!("could not revoke: {err}"), cx),
                    },
                );
            }
            _ => return false,
        }
        true
    }
}
