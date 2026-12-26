//! A person's menu actions: volume, voice moderation, moving, and status lines.

use super::*;

/// A status for `inst` alone (#100), the one it has ticked, and the way back to the shared one.
pub(crate) fn own_presence_lines(inst: &InstanceId, own: Option<PresenceStatus>) -> Vec<Line> {
    let mut lines: Vec<Line> = [
        (PresenceStatus::Online, Status::Online, "Online"),
        (PresenceStatus::Idle, Status::Idle, "Idle"),
        (PresenceStatus::Dnd, Status::Dnd, "Do Not Disturb"),
        (PresenceStatus::Invisible, Status::Offline, "Invisible"),
    ]
    .into_iter()
    .map(|(status, dot, label)| {
        let inst = inst.clone();
        Line::Item {
            label: label.into(),
            checked: own == Some(status),
            danger: false,
            dot: Some(theme::status(dot)),
            run: Rc::new(move |this, _, cx| {
                if let Err(err) = this.core.set_own_presence(&inst, Some(status)) {
                    this.error(err.to_string(), cx);
                }
                cx.notify();
            }),
        }
    })
    .collect();
    if own.is_some() {
        let inst = inst.clone();
        lines.push(Line::Separator);
        lines.push(Line::Item {
            label: "Use the shared status".into(),
            checked: false,
            danger: false,
            dot: None,
            run: Rc::new(move |this, _, cx| {
                if let Err(err) = this.core.set_own_presence(&inst, None) {
                    this.error(err.to_string(), cx);
                }
                cx.notify();
            }),
        });
    }
    lines
}

/// The menu of my presence dot: each status with its colour, the current one ticked.
pub(super) fn presence_lines(current: PresenceStatus) -> Vec<Line> {
    [
        (PresenceStatus::Online, Status::Online, "Online"),
        (PresenceStatus::Idle, Status::Idle, "Idle"),
        (PresenceStatus::Dnd, Status::Dnd, "Do Not Disturb"),
        (PresenceStatus::Invisible, Status::Offline, "Invisible"),
    ]
    .into_iter()
    .map(|(status, dot, label)| Line::Item {
        label: label.into(),
        checked: current == status,
        danger: false,
        dot: Some(theme::status(dot)),
        run: Rc::new(move |this, _, cx| {
            this.core.set_presence(status);
            cx.notify();
        }),
    })
    .collect()
}

impl Shell {
    /// The person's entries of a member menu. `false` if `action` is not one of them.
    pub fn run_member_action(
        &mut self,
        target: &Target,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Target::Member(inst, space, user) = target.clone() else {
            return false;
        };
        let voice = |muted: Option<bool>, deafened: Option<bool>| VoiceStatePatchRequest {
            server_mute: muted,
            server_deaf: deafened,
            channel_id: None,
        };
        match action {
            Action::Mention => {
                let username = self
                    .core
                    .store()
                    .instance(&inst)
                    .and_then(|s| s.user(user).map(|u| u.username.clone()));
                let open = self.active_chat().filter(|(i, _)| *i == inst);
                match (username, open) {
                    (Some(name), Some(key)) => {
                        self.insert_text(&key, &format!("@{name} "), window, cx);
                    }
                    _ => self.info("Open a channel first to mention someone", cx),
                }
            }
            Action::Profile => {
                let at = self.menu_from;
                self.show_profile(inst, space, user, at, cx);
            }
            Action::Volume => {
                let at = self.menu_from;
                self.open_volume_menu(inst, user, at, window, cx);
            }
            Action::MuteForMe | Action::UnmuteForMe => {
                self.core
                    .set_user_muted(&inst, user, action == Action::MuteForMe);
                cx.notify();
            }
            Action::HideCamera => {
                self.hidden_cameras.insert((inst, user));
                cx.notify();
            }
            Action::ShowCamera => {
                self.hidden_cameras.remove(&(inst, user));
                cx.notify();
            }
            Action::ServerMute => self.patch_member_voice(&inst, user, voice(Some(true), None), cx),
            Action::ServerUnmute => {
                self.patch_member_voice(&inst, user, voice(Some(false), None), cx);
            }
            Action::ServerDeafen => {
                self.patch_member_voice(&inst, user, voice(None, Some(true)), cx);
            }
            Action::ServerUndeafen => {
                self.patch_member_voice(&inst, user, voice(None, Some(false)), cx);
            }
            Action::DisconnectVoice => {
                let req = VoiceStatePatchRequest {
                    channel_id: Some(None),
                    ..VoiceStatePatchRequest::default()
                };
                self.patch_member_voice(&inst, user, req, cx);
            }
            _ => return false,
        }
        true
    }

    /// Changes someone's voice state in the server of the voice channel they are in.
    pub(super) fn patch_member_voice(
        &mut self,
        inst: &InstanceId,
        user: Id,
        req: VoiceStatePatchRequest,
        cx: &mut Context<Self>,
    ) {
        let space = {
            let store = self.core.store();
            store.instance(inst).and_then(|s| {
                let state = s.voice_states.get(&user)?;
                s.space_of(state.channel_id)
            })
        };
        let Some(space) = space else {
            self.error("They are not in a voice channel any more.", cx);
            return;
        };
        let ok = match (req.server_mute, req.server_deaf, req.channel_id) {
            (Some(true), ..) => "Muted for everyone",
            (Some(false), ..) => "Unmuted",
            (_, Some(true), _) => "Deafened",
            (_, Some(false), _) => "Undeafened",
            (_, _, Some(None)) => "Disconnected",
            _ => "Moved",
        };
        self.call_status(
            inst,
            ok,
            move |r| async move { r.update_voice_state(space, user, &req).await },
            cx,
        );
    }

    /// The "Move to" submenu of a member menu: the other voice channels of their server.
    pub(crate) fn move_lines(&self, target: &Target) -> Vec<Line> {
        let Target::Member(inst, _, user) = target else {
            return Vec::new();
        };
        let user = *user;
        let store = self.core.store();
        let Some(s) = store.instance(inst) else {
            return Vec::new();
        };
        let Some(current) = s.voice_states.get(&user).map(|v| v.channel_id) else {
            return Vec::new();
        };
        let Some(space) = s.space_of(current) else {
            return Vec::new();
        };
        view::channel_tree(s, space)
            .into_iter()
            .filter(|c| c.kind == ChannelKind::Voice && c.id != current)
            .map(|c| {
                let (inst, channel) = (inst.clone(), c.id);
                run_line(c.name.clone(), move |this, _, cx| {
                    let req = VoiceStatePatchRequest {
                        channel_id: Some(Some(channel)),
                        ..VoiceStatePatchRequest::default()
                    };
                    this.patch_member_voice(&inst, user, req, cx);
                })
            })
            .collect()
    }
}
