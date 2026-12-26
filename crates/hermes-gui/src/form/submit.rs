//! What submitting each form does.

use super::*;
use hermes_client_core::proto::api::UpdateAdminSettings;

/// The roles whose "Allow …" checkbox is ticked: checkbox `n` (field `3 + n`) is `roles[n]`.
pub(super) fn ticked_roles(form: &Form, roles: &[Id]) -> Vec<Id> {
    roles
        .iter()
        .enumerate()
        .filter(|(n, _)| form.checked(3 + n))
        .map(|(_, id)| *id)
        .collect()
}

/// The category picked in the edit form: option 0 is "None", option `n` is `categories[n - 1]`.
pub(super) fn chosen_category(selected: Option<usize>, categories: &[Id]) -> Option<Id> {
    selected
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| categories.get(n))
        .copied()
}

/// Text channel names are lowercase with dashes (`My Room` → `my-room`); voice channel names
/// keep their spelling.
pub fn channel_name(name: &str, voice: bool) -> String {
    if voice {
        return name.trim().to_owned();
    }
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_whitespace() || c == '-' {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out.trim_matches('-').to_owned()
}

/// Quiet hours as they are kept (`22:00`), or what is wrong with them. Both empty: none.
fn quiet_hours(from: &str, to: &str) -> Result<(String, String), String> {
    if from.trim().is_empty() && to.trim().is_empty() {
        return Ok(Default::default());
    }
    let read = |text: &str| {
        let minute = hermes_client_core::notify::minute_of_day(text).ok_or_else(|| {
            if text.trim().is_empty() {
                "Both times are needed, or none.".to_owned()
            } else {
                format!("\u{201c}{text}\u{201d} is not a time. Write it like 22:00 or 10pm.")
            }
        })?;
        Ok::<_, String>((minute, format!("{:02}:{:02}", minute / 60, minute % 60)))
    };
    let ((start, from), (end, to)) = (read(from)?, read(to)?);
    if start == end {
        return Err("The two times are the same, so nothing would be quiet.".into());
    }
    Ok((from, to))
}

#[cfg(test)]
#[test]
fn quiet_hours_are_kept_as_clock_times() {
    let kept = |from: &str, to: &str| Ok((from.to_owned(), to.to_owned()));
    assert_eq!(quiet_hours("10pm", "7"), kept("22:00", "07:00"));
    assert_eq!(quiet_hours(" ", ""), kept("", ""));
    assert!(quiet_hours("late", "7:00").is_err());
    assert!(quiet_hours("22:00", "").is_err());
    assert!(quiet_hours("7", "07:00").is_err());
}

impl Shell {
    pub(super) fn form_done(&mut self, result: Result<String, String>, cx: &mut Context<Self>) {
        let waits = self.form.as_ref().is_none_or(|f| f.busy);
        self.form_answer(waits, result, cx);
    }

    /// `mine`: the open form is the one this answers. A form closed while it was busy may be
    /// followed by another, which has nothing to do with the answer.
    fn form_answer(&mut self, mine: bool, result: Result<String, String>, cx: &mut Context<Self>) {
        match result {
            Ok(text) if !mine => {
                if !text.is_empty() {
                    self.info(text, cx);
                }
            }
            Err(err) if !mine => self.error(err, cx),
            Ok(text) => {
                self.close_later("form", |s| s.form = None, cx);
                if !text.is_empty() {
                    self.info(text, cx);
                }
            }
            Err(err) => {
                if let Some(form) = &mut self.form {
                    form.busy = false;
                    form.error = Some(err);
                } else {
                    self.error(err, cx);
                }
            }
        }
        cx.notify();
    }

    pub fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.take() else { return };
        if form.busy {
            self.cancel_closing("form");
            self.form = Some(form);
            return;
        }
        // Before, not after: some forms are done at once and close themselves.
        self.cancel_closing("form");
        self.form_serial += 1;
        let result = self.start_submit(&form, window, cx);
        self.form = Some(form);
        let form = self.form.as_mut().expect("just put back");
        match result {
            Ok(()) => {
                form.busy = true;
                form.serial = self.form_serial;
            }
            Err(problem) => form.error = Some(problem),
        }
        cx.notify();
    }

    fn submit_poll(
        &mut self,
        form: &Form,
        key: crate::shell::ChannelKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use hermes_client_core::proto::api::NewPoll;
        let question = form.required(0, "a question", cx)?;
        let options: Vec<String> = (open::POLL_FIRST_OPTION..form.fields.len())
            .map(|i| form.value(i, cx))
            .filter(|option| !option.is_empty())
            .collect();
        if options.len() < NewPoll::MIN_OPTIONS {
            return Err(format!(
                "Please enter at least {} options.",
                NewPoll::MIN_OPTIONS
            ));
        }
        if let Some(long) = options
            .iter()
            .find(|o| o.chars().count() > NewPoll::MAX_OPTION_CHARS)
        {
            let start: String = long.chars().take(20).collect();
            let max = NewPoll::MAX_OPTION_CHARS;
            return Err(format!("“{start}…” is too long: {max} characters at most."));
        }
        let length = form
            .selected_index(1)
            .and_then(|n| open::POLL_LENGTHS.get(n));
        let poll = NewPoll {
            count: u8::try_from(options.len()).unwrap_or(u8::MAX),
            options,
            multiple: form.checked(2),
            duration_secs: length.and_then(|(_, secs)| *secs),
        };
        self.send_poll(key, question, poll, window, cx)?;
        self.close_later("form", |s| s.form = None, cx);
        Ok(())
    }

    /// Starts the request of a submitted form, or says what to fix first. Each group of forms
    /// has its own function below.
    pub(super) fn start_submit(
        &mut self,
        form: &Form,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match form.purpose.clone() {
            Purpose::Poll(key) => self.submit_poll(form, key, window, cx),
            purpose @ (Purpose::JoinServer
            | Purpose::AddKnownServer
            | Purpose::PluginSetting { .. }
            | Purpose::CreateSpace(_)
            | Purpose::CreateInvite { .. }
            | Purpose::Nickname { .. }
            | Purpose::ServerSetting { .. }
            | Purpose::NewWebhook { .. }
            | Purpose::DeleteWebhook { .. }
            | Purpose::RenameEmoji { .. }
            | Purpose::RemoveEmoji { .. }
            | Purpose::ViewAsRoles { .. }) => self.submit_server_form(form, purpose, window, cx),
            purpose @ (Purpose::NewBot(_)
            | Purpose::EditBot { .. }
            | Purpose::NewBotKey { .. }
            | Purpose::DeleteBot { .. }
            | Purpose::AddBot { .. }
            | Purpose::AllowBot { .. }
            | Purpose::BotReads { .. }
            | Purpose::RemoveBot { .. }) => self.submit_bot_form(form, purpose, cx),
            purpose @ (Purpose::CreateCategory { .. } | Purpose::CreateChannel { .. }) => {
                self.submit_create_channel(form, purpose, cx)
            }
            Purpose::EditChannel {
                inst,
                channel,
                categories,
                parent,
            } => self.submit_edit_channel(form, inst, channel, &categories, parent, cx),
            purpose @ (Purpose::Ban { .. }
            | Purpose::Timeout { .. }
            | Purpose::Afk { .. }
            | Purpose::Describe { .. }
            | Purpose::AdminDeleteUser { .. }
            | Purpose::Report { .. }) => self.submit_moderation_form(form, purpose, cx),
            purpose @ (Purpose::RestoreAccount(_)
            | Purpose::LoginCode { .. }
            | Purpose::TwoFactorBegin(_)
            | Purpose::TwoFactorConfirm(_)
            | Purpose::TwoFactorDisable(_)
            | Purpose::Email(_)
            | Purpose::EmailCode(_)
            | Purpose::RemoveEmail(_)
            | Purpose::TestEmail(_)) => self.submit_sign_in_form(form, purpose, cx),
            purpose @ (Purpose::DeleteAccount(_)
            | Purpose::RenameDevice { .. }
            | Purpose::ChangePassword(_)
            | Purpose::EasySignIn(_)
            | Purpose::EasySignInOff(_)
            | Purpose::ChangeUsername(_)) => self.submit_account_form(form, purpose, cx),
            purpose @ (Purpose::JumpToDate { .. }
            | Purpose::QuickReactions
            | Purpose::QuietHours
            | Purpose::Keywords
            | Purpose::Note { .. }
            | Purpose::LocalName { .. }
            | Purpose::AddFriend) => self.submit_personal_form(form, purpose, cx),
        }
    }

    /// Joining a server, and the forms about a space: creating one, inviting to it, a nickname
    /// in it, and viewing it as some roles.
    fn submit_server_form(
        &mut self,
        form: &Form,
        purpose: Purpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        match purpose {
            Purpose::JoinServer => {
                let text = form.required(0, "an invite link", cx)?;
                let link = hermes_client_core::address::InviteLink::parse(&text)
                    .map_err(|e| e.to_string())?;
                // Several accounts there (#100): the one in use, else one that is connected.
                let on_host: Vec<InstanceId> = self
                    .config
                    .instances
                    .iter()
                    .filter(|e| e.url == link.host)
                    .map(|e| e.id.clone())
                    .collect();
                let account = self
                    .default_account()
                    .filter(|d| on_host.contains(d))
                    .or_else(|| {
                        on_host
                            .iter()
                            .find(|i| {
                                self.core.status(i)
                                    == hermes_client_core::gateway::ConnStatus::Connected
                            })
                            .cloned()
                    })
                    .or_else(|| on_host.first().cloned());
                match account {
                    Some(inst) => {
                        let code = link.code.clone();
                        self.form_call(cx, async move {
                            let joined = core.join_invite(&inst, &code).await?;
                            Ok(format!("Joined {}", joined.space.name))
                        });
                    }
                    // An address without an account here yet: adding it joins too.
                    None => {
                        self.close_later("form", |s| s.form = None, cx);
                        self.run(cx, async {}, move |this, (), window, cx| {
                            this.open_add_instance(text.clone(), window, cx);
                        });
                    }
                }
            }
            Purpose::AddKnownServer => {
                let server = hermes_client_core::servers::ServerEntry {
                    name: form.required(0, "a name", cx)?,
                    address: form.required(1, "an address", cx)?,
                };
                hermes_client_core::address::HostPort::parse(&server.address)
                    .map_err(|e| e.to_string())?;
                self.set_config(|c| c.servers.push(server), cx);
                self.form_done(Ok(String::new()), cx);
            }
            Purpose::PluginSetting { plugin, setting } => {
                self.plugin_setting_typed(&plugin, &setting, form.value(0, cx), cx)?;
                self.form_done(Ok(String::new()), cx);
            }
            Purpose::CreateSpace(inst) => {
                let name = form.required(0, "a name", cx)?;
                self.form_call(cx, async move {
                    let space = core.rest(&inst)?.create_space(&name).await?;
                    Ok(format!("Created {}", space.space.name))
                });
            }
            Purpose::ServerSetting { inst, key } => {
                let text = form.value(0, cx);
                let value = crate::settings::server_settings::parse_setting(key, &text)?;
                let change = UpdateAdminSettings {
                    values: [(key.to_owned(), value)].into(),
                    ..Default::default()
                };
                let from = inst.clone();
                self.run(
                    cx,
                    async move {
                        let saved = core.rest(&from)?.set_admin_settings(&change).await?;
                        Ok::<_, CoreError>(saved)
                    },
                    move |this, result, _, cx| match result {
                        Ok(settings) => {
                            this.server_settings_saved(&inst, settings, cx);
                            this.form_done(Ok("Saved".into()), cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::NewWebhook { inst, channel } => {
                let name = form.required(0, "a name", cx)?;
                let from = inst.clone();
                self.run(
                    cx,
                    async move {
                        let made = core.rest(&from)?.create_webhook(channel, &name).await?;
                        Ok::<_, CoreError>(made)
                    },
                    move |this, result, _, cx| match result {
                        Ok(made) => {
                            this.webhook_made(inst, made, cx);
                            this.form_done(Ok("Webhook made: copy its address".into()), cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::DeleteWebhook {
                inst,
                channel,
                webhook,
            } => {
                let from = inst.clone();
                self.run(
                    cx,
                    async move {
                        core.rest(&from)?.delete_webhook(channel, webhook).await?;
                        Ok::<_, CoreError>(())
                    },
                    move |this, result, _, cx| {
                        if result.is_ok() {
                            this.webhook_deleted(inst, channel, webhook, cx);
                        }
                        let said = result.map(|()| "Webhook deleted".to_owned());
                        this.form_done(said.map_err(|e| e.to_string()), cx);
                    },
                );
            }
            Purpose::RenameEmoji { inst, space, emoji } => {
                let typed = form.value(0, cx);
                let name = typed.trim().trim_matches(':').to_ascii_lowercase();
                if !hermes_client_core::proto::markup::is_emoji_name(&name) {
                    return Err("A name has 2 to 24 of a-z, 0-9 and _.".into());
                }
                self.form_call(cx, async move {
                    core.rest(&inst)?.rename_emoji(space, emoji, &name).await?;
                    Ok("Emoji renamed".to_owned())
                });
            }
            Purpose::RemoveEmoji { inst, space, emoji } => {
                self.form_call(cx, async move {
                    core.rest(&inst)?.delete_emoji(space, emoji).await?;
                    Ok("Emoji removed".to_owned())
                });
            }
            Purpose::Nickname { inst, space, user } => {
                let nick = form.value(0, cx);
                let me = self.core.store().instance(&inst).and_then(|s| s.me_id()) == Some(user);
                let req = UpdateMemberRequest {
                    nickname: Some((!nick.is_empty()).then_some(nick)),
                    role_ids: None,
                };
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .update_member(space, (!me).then_some(user), &req)
                        .await?;
                    Ok("Nickname changed".to_owned())
                });
            }
            Purpose::CreateInvite { inst, space } => {
                let req = CreateInviteRequest {
                    expires_in_secs: lookup(&INVITE_EXPIRY, form.selected(0)),
                    max_uses: lookup(&INVITE_USES, form.selected(1)).filter(|n| *n > 0),
                };
                let target = inst.clone();
                self.run(
                    cx,
                    async move {
                        let invite = core.rest(&target)?.create_invite(space, &req).await?;
                        Ok::<_, CoreError>(core.invite_link(&target, &invite.code))
                    },
                    move |this, result, _, cx| match result {
                        Ok(Some(link)) => {
                            this.close_later("form", |s| s.form = None, cx);
                            this.copy(link, "Invite link", cx);
                            this.invite_created(inst, space, cx);
                        }
                        Ok(None) => this.form_done(Err("no such account".into()), cx),
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::ViewAsRoles { inst, space, roles } => {
                let chosen: Vec<Id> = roles
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| form.checked(*i))
                    .map(|(_, id)| *id)
                    .collect();
                self.start_view_as(
                    inst,
                    space,
                    hermes_client_core::store::ViewAs::Roles(chosen),
                    window,
                    cx,
                );
                // Closes the form: what changed shows in the notice.
                self.form_call(cx, async { Ok(String::new()) });
            }
            _ => unreachable!("not a server form"),
        }
        Ok(())
    }

    /// Creating a category, or a text or voice channel (a private one sees only the roles
    /// ticked).
    fn submit_create_channel(
        &mut self,
        form: &Form,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        match purpose {
            Purpose::CreateCategory { inst, space } => {
                let name = form.required(0, "a name", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .create_channel(
                            space,
                            &CreateChannelRequest {
                                kind: ChannelKind::Category,
                                name: name.clone(),
                                parent_id: None,
                                topic: None,
                                bitrate: None,
                                user_limit: None,
                                overrides: Vec::new(),
                            },
                        )
                        .await?;
                    Ok(format!("Created category {name}"))
                });
            }
            Purpose::CreateChannel {
                inst,
                space,
                parent,
                roles,
            } => {
                let voice = form.selected(1) == "Voice";
                let name = channel_name(&form.required(0, "a name", cx)?, voice);
                let kind = match form.selected(1) {
                    "Voice" => ChannelKind::Voice,
                    "Feed" => ChannelKind::Feed,
                    _ => ChannelKind::Text,
                };
                let private = form.checked(2);
                // The roles ticked for a private channel: the checkboxes are the roles as the
                // form listed them, which roles added, removed or moved since cannot shift.
                let allowed = ticked_roles(form, &roles);
                let (none, view) = (Permissions::empty(), Permissions::VIEW_CHANNEL);
                let rule = |role_id, allow, deny| hermes_client_core::proto::models::Override {
                    role_id,
                    allow,
                    deny,
                };
                let mut overrides = Vec::new();
                if private {
                    // @everyone has the space's ID.
                    overrides.push(rule(space, none, view));
                    overrides.extend(allowed.into_iter().map(|role| rule(role, view, none)));
                }
                self.form_call(cx, async move {
                    let request = CreateChannelRequest {
                        kind,
                        name: name.clone(),
                        parent_id: parent,
                        topic: None,
                        bitrate: None,
                        user_limit: None,
                        overrides,
                    };
                    core.create_channel(&inst, space, &request).await?;
                    Ok(format!(
                        "Created {}{name}",
                        if kind == ChannelKind::Voice { "" } else { "#" }
                    ))
                });
            }
            _ => unreachable!("not a create-channel form"),
        }
        Ok(())
    }

    /// Saving a channel's settings: its name, topic, slow mode, voice limits and category.
    fn submit_edit_channel(
        &mut self,
        form: &Form,
        inst: InstanceId,
        channel: Id,
        categories: &[Id],
        parent: Option<Id>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        let kind = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.channel(channel))
                .map(|c| c.kind)
        };
        let kind = kind.ok_or("the channel is gone")?;
        let name = form.required(0, "a name", cx)?;
        let mut req = UpdateChannelRequest {
            name: Some(if kind.is_private() || kind == ChannelKind::Category {
                name
            } else {
                channel_name(&name, kind == ChannelKind::Voice)
            }),
            ..UpdateChannelRequest::default()
        };
        if matches!(
            kind,
            ChannelKind::Text | ChannelKind::Voice | ChannelKind::Feed
        ) {
            let topic = form.value(1, cx);
            req.topic = Some((!topic.is_empty()).then_some(topic));
            if kind != ChannelKind::Feed {
                req.slowmode_secs = lookup(&SLOWMODE, form.selected(2));
            }
        }
        if kind == ChannelKind::Voice {
            let limit: u32 = form
                .value(3, cx)
                .parse()
                .map_err(|_| "the user limit must be a number (0 = no limit)")?;
            req.user_limit = Some((limit > 0).then_some(limit));
            let kbit: u32 = form
                .value(4, cx)
                .parse()
                .map_err(|_| "the bitrate must be a number, like 64")?;
            if !(8..=510).contains(&kbit) {
                return Err("the bitrate must be between 8 and 510 kbit/s".into());
            }
            req.bitrate = Some(kbit * 1000);
        }
        if matches!(
            kind,
            ChannelKind::Text | ChannelKind::Voice | ChannelKind::Feed
        ) {
            let at = match kind {
                ChannelKind::Voice => 5,
                ChannelKind::Feed => 2,
                _ => 3,
            };
            // Sent only when it changed, so saving the topic does not move a channel
            // someone else moved meanwhile.
            let chosen = chosen_category(form.selected_index(at), categories);
            if chosen != parent {
                let gone = chosen.is_some_and(|id| {
                    !self
                        .categories_of(&inst, channel)
                        .iter()
                        .any(|(c, _)| *c == id)
                });
                if gone {
                    return Err("That category was deleted: pick another.".into());
                }
                req.parent_id = Some(chosen);
            }
        }
        self.form_call(cx, async move {
            core.rest(&inst)?.update_channel(channel, &req).await?;
            Ok("Saved".to_owned())
        });
        Ok(())
    }

    /// The moderation forms: banning someone, deleting a user as the admin, and reporting a
    /// message.
    fn submit_moderation_form(
        &mut self,
        form: &Form,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        match purpose {
            Purpose::Ban { inst, space, user } => {
                let reason = form.value(0, cx);
                let req = BanRequest {
                    reason: (!reason.is_empty()).then_some(reason),
                    delete_messages_hours: lookup(&BAN_DELETE, form.selected(1)).filter(|h| *h > 0),
                    duration_hours: lookup(&BAN_LENGTH, form.selected(2)).filter(|h| *h > 0),
                };
                self.form_call(cx, async move {
                    core.rest(&inst)?.ban(space, user, &req).await?;
                    Ok("Banned".to_owned())
                });
            }
            Purpose::Describe { key, upload } => {
                let text = form.value(0, cx);
                self.describe_upload(&key, upload, &text);
                self.close_later("form", |s| s.form = None, cx);
                cx.notify();
            }
            Purpose::Afk {
                inst,
                space,
                channels,
            } => {
                let channel = (form.selected_index(0))
                    .and_then(|at| at.checked_sub(1))
                    .and_then(|at| channels.get(at).copied());
                let minutes = lookup(&AFK_AFTER, form.selected(1)).unwrap_or(10);
                let afk = channel.map(|channel_id| hermes_client_core::proto::models::AfkChannel {
                    channel_id,
                    minutes,
                });
                let req = hermes_client_core::proto::api::UpdateSpaceRequest {
                    afk: Some(afk),
                    ..Default::default()
                };
                self.form_call(cx, async move {
                    core.rest(&inst)?.update_space(space, &req).await?;
                    Ok("Saved".to_owned())
                });
            }
            Purpose::Timeout { inst, space, user } => {
                let reason = form.value(0, cx);
                let reason = (!reason.is_empty()).then_some(reason);
                let length = form.selected(1).to_owned();
                let seconds = lookup(&TIMEOUT_LENGTH, &length).unwrap_or(TIMEOUT_LENGTH[0].1);
                self.form_call(cx, async move {
                    (core.rest(&inst)?)
                        .timeout(space, user, seconds, reason)
                        .await?;
                    Ok(format!("Timed out for {length}"))
                });
            }
            Purpose::AdminDeleteUser { inst, user, handle } => {
                let typed = form.value(0, cx);
                if typed.trim_start_matches('@').to_lowercase() != handle.to_lowercase() {
                    return Err(format!("Type {handle} to confirm."));
                }
                let now = form.checked(1);
                self.run(
                    cx,
                    async move {
                        core.rest(&inst)?.admin_delete_user(user, now).await?;
                        Ok::<_, CoreError>(())
                    },
                    move |this, result, _, cx| match result {
                        Ok(()) => {
                            this.form_done(Ok(format!("{handle} is deleted")), cx);
                            this.load_admin(cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::Report {
                inst,
                channel,
                message,
                excerpt,
            } => {
                let reason = form.required(0, "a reason", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?
                        .report(channel, message, reason, excerpt)
                        .await?;
                    Ok("Reported to the moderators".to_owned())
                });
            }
            _ => unreachable!("not a moderation form"),
        }
        Ok(())
    }

    /// Signing in: restoring a deleted account, the two-factor code at sign-in, and turning
    /// two-factor login on or off.
    fn submit_sign_in_form(
        &mut self,
        form: &Form,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        match purpose {
            Purpose::RestoreAccount(sign_in) => {
                let SignIn {
                    host,
                    username,
                    password,
                    invite,
                    first,
                } = sign_in.clone();
                self.run(
                    cx,
                    async move {
                        let inst = core
                            .sign_in(&host, &username, &password, None, true)
                            .await?;
                        if let Some(invite) = invite {
                            let _ = core.join_invite(&inst, &invite).await;
                        }
                        Ok::<_, CoreError>(inst)
                    },
                    move |this, result, window, cx| match result {
                        Ok(inst) => {
                            let address = this.core.server_address(&inst);
                            this.form_done(
                                Ok(format!("Account restored. Signed in to {address}")),
                                cx,
                            );
                            this.open_setup_keys(inst, first, window, cx);
                        }
                        Err(CoreError::Rest(hermes_client_core::rest::Error::Api(api)))
                            if api.code
                                == hermes_client_core::proto::ErrorCode::TwoFactorRequired =>
                        {
                            this.close_later("form", |s| s.form = None, cx);
                            this.open_form_login_code(sign_in, true, window, cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::LoginCode { sign_in, restore } => {
                let code = form.required(0, "the code", cx)?;
                let SignIn {
                    host,
                    username,
                    password,
                    invite,
                    first,
                } = sign_in;
                self.run(
                    cx,
                    async move {
                        let inst = core
                            .sign_in(&host, &username, &password, Some(&code), restore)
                            .await?;
                        if let Some(invite) = invite {
                            let _ = core.join_invite(&inst, &invite).await;
                        }
                        Ok::<_, CoreError>(inst)
                    },
                    move |this, result, window, cx| match result {
                        Ok(inst) => {
                            let address = this.core.server_address(&inst);
                            this.form_done(Ok(format!("Signed in to {address}")), cx);
                            this.open_setup_keys(inst, first, window, cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::TwoFactorBegin(inst) => {
                let password = form.raw(0, cx);
                if password.is_empty() {
                    return Err("Your password is needed.".into());
                }
                let next = inst.clone();
                self.run(
                    cx,
                    async move {
                        let secret = core.sign_in_secret(&inst, &password).await?;
                        core.rest(&inst)?
                            .two_factor_begin(secret)
                            .await
                            .map_err(CoreError::from)
                    },
                    move |this, result: Result<_, CoreError>, window, cx| match result {
                        Ok(begun) => {
                            this.close_later("form", |s| s.form = None, cx);
                            this.open_form_two_factor_confirm(next, begun.secret, window, cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::TwoFactorConfirm(inst) => {
                let code = form.required(0, "the code", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?.two_factor_confirm(code).await?;
                    Ok("Two-factor login is on".to_owned())
                });
            }
            Purpose::TwoFactorDisable(inst) => {
                let password = form.raw(0, cx);
                let code = form.required(1, "the code", cx)?;
                self.form_call(cx, async move {
                    let secret = core.sign_in_secret(&inst, &password).await?;
                    core.rest(&inst)?.two_factor_disable(secret, code).await?;
                    Ok("Two-factor login is off".to_owned())
                });
            }
            Purpose::Email(inst) => {
                let address = form.required(0, "an email address", cx)?;
                let password = form.raw(1, cx);
                if password.is_empty() {
                    return Err("Your password is needed.".into());
                }
                let (next, shown) = (inst.clone(), address.clone());
                self.run(
                    cx,
                    async move { core.set_email(&inst, &address, &password).await },
                    move |this, result: Result<_, CoreError>, window, cx| match result {
                        Ok(()) => {
                            this.close_later("form", |s| s.form = None, cx);
                            this.open_form_email_code(next, &shown, window, cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::EmailCode(inst) => {
                let code = form.required(0, "the code", cx)?;
                self.email_call(cx, "Your email address is confirmed", async move {
                    Ok(core.rest(&inst)?.confirm_email(code).await?)
                });
            }
            Purpose::RemoveEmail(inst) => {
                let password = form.raw(0, cx);
                self.email_call(cx, "Your email address is removed", async move {
                    core.remove_email(&inst, &password).await
                });
            }
            Purpose::TestEmail(inst) => {
                let address = form.required(0, "an email address", cx)?;
                self.form_call(cx, async move {
                    core.rest(&inst)?.admin_test_email(address).await?;
                    Ok("The test mail was sent".to_owned())
                });
            }
            _ => unreachable!("not a sign-in form"),
        }
        Ok(())
    }

    /// Changes my address, then shows what it is now.
    fn email_call(
        &mut self,
        cx: &mut Context<Self>,
        done: &'static str,
        call: impl Future<Output = Result<(), CoreError>> + Send + 'static,
    ) {
        self.run(cx, call, move |this, result, _, cx| {
            let ok = result.is_ok();
            this.form_done(
                result.map(|()| done.to_owned()).map_err(|e| e.to_string()),
                cx,
            );
            if ok {
                this.load_sessions(cx);
            }
        });
    }

    /// My account: deleting it, renaming a signed-in device, and changing the password or the
    /// username.
    fn submit_account_form(
        &mut self,
        form: &Form,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        match purpose {
            Purpose::DeleteAccount(inst) => {
                let password = form.raw(0, cx);
                if password.is_empty() {
                    return Err("Your password is needed.".into());
                }
                let delete_messages = form.checked(1);
                let done = match self.deletion_grace_days(&inst) {
                    0 => "Your account has been deleted".to_owned(),
                    days => format!(
                        "Your account will be deleted. Sign in within {days} days to restore it."
                    ),
                };
                self.form_call(cx, async move {
                    let secret = core.sign_in_secret(&inst, &password).await?;
                    core.rest(&inst)?
                        .delete_account(secret, delete_messages)
                        .await?;
                    core.remove_instance(&inst).await?;
                    Ok(done)
                });
            }
            Purpose::RenameDevice { inst, session } => {
                let name = form.value(0, cx);
                let patch = hermes_client_core::proto::api::SessionPatch {
                    label: Some((!name.is_empty()).then_some(name)),
                    device: None,
                };
                self.run(
                    cx,
                    async move {
                        core.rest(&inst)?.update_session(session, &patch).await?;
                        Ok::<(), CoreError>(())
                    },
                    |this, result, _, cx| {
                        let ok = result.is_ok();
                        this.form_done(
                            result
                                .map(|()| "Saved".to_owned())
                                .map_err(|e| e.to_string()),
                            cx,
                        );
                        if ok {
                            this.load_sessions(cx);
                        }
                    },
                );
            }
            Purpose::ChangePassword(inst) => {
                let (current, new, again) = (form.raw(0, cx), form.raw(1, cx), form.raw(2, cx));
                if current.is_empty() || new.is_empty() {
                    return Err("Please fill in both passwords.".into());
                }
                let someone_knew = form.checked(3);
                if new != again {
                    return Err("The new passwords are not the same.".into());
                }
                self.form_call(cx, async move {
                    core.change_password(&inst, &current, &new, someone_knew)
                        .await?;
                    Ok("Password changed; other devices were signed out".to_owned())
                });
            }
            Purpose::EasySignIn(inst) => {
                let password = form.raw(0, cx);
                if password.is_empty() {
                    return Err("Your password is needed.".into());
                }
                let account = inst.clone();
                self.run(
                    cx,
                    async move { core.turn_on_easy_sign_in(&inst, &password).await },
                    move |this, result, window, cx| match result {
                        Ok(()) => this.form_done(
                            Ok("Done: your password opens your messages on any device".to_owned()),
                            cx,
                        ),
                        // An older backup needs its recovery key once, to be taken over.
                        Err(CoreError::BackupExists) => {
                            this.close_later("form", |s| s.form = None, cx);
                            this.open_recovery_setup(account, window, cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::EasySignInOff(inst) => {
                self.form_call(cx, async move {
                    core.turn_off_easy_sign_in(&inst).await?;
                    Ok("Easy sign-in is off".to_owned())
                });
            }
            Purpose::ChangeUsername(inst) => {
                let username = form.required(0, "a username", cx)?;
                let current_password = form.raw(1, cx);
                if current_password.is_empty() {
                    return Err("Your password is needed to change the username.".into());
                }
                self.form_call(cx, async move {
                    let current_password = core.sign_in_secret(&inst, &current_password).await?;
                    let me = core
                        .rest(&inst)?
                        .change_username(&hermes_client_core::proto::api::ChangeUsernameRequest {
                            username,
                            current_password,
                        })
                        .await?;
                    Ok(format!("You are now {}", me.user.handle()))
                });
            }
            _ => unreachable!("not an account form"),
        }
        Ok(())
    }

    /// The forms for things of my own: jumping to a date, quick reactions, quiet hours,
    /// keywords, a note or a name of my own for someone, and adding a friend.
    fn submit_personal_form(
        &mut self,
        form: &Form,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match purpose {
            Purpose::JumpToDate { inst, channel } => {
                let text = form.value(0, cx);
                let Some((start, _)) = hermes_client_core::time::parse_day(&text, self.utc_offset)
                else {
                    return Err("Write the date as year-month-day, like 2026-11-19.".into());
                };
                self.jump_to_time(inst.clone(), channel, start, cx);
                let done = format!("Messages from {}", text.trim());
                self.form_call(cx, async move { Ok(done) });
            }
            Purpose::QuickReactions => {
                let value = form.value(0, cx);
                self.set_config(|c| c.buffer.quick_reactions = value, cx);
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::QuietHours => {
                let (from, to) = (form.value(0, cx), form.value(1, cx));
                let (from, to) = quiet_hours(&from, &to)?;
                self.set_config(
                    |c| {
                        c.notifications.quiet_from = from;
                        c.notifications.quiet_to = to;
                    },
                    cx,
                );
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::Keywords => {
                let value = form.value(0, cx);
                self.set_config(|c| c.notifications.keywords = value, cx);
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::Note { inst, user } => {
                let text = form.value(0, cx);
                self.core.set_note(&inst, user, &text);
                cx.notify();
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::LocalName { inst, user } => {
                let name = form.value(0, cx);
                self.core.set_local_name(&inst, user, &name);
                cx.notify();
                self.form_call(cx, async { Ok("Saved".to_owned()) });
            }
            Purpose::AddFriend => {
                let core = self.core.clone();
                let handle = form.required(0, "a name", cx)?;
                let ids = self.core.instance_ids();
                let inst = form
                    .selected_index(1)
                    .and_then(|n| ids.get(n))
                    .or_else(|| ids.first())
                    .cloned()
                    .unwrap_or_default();
                self.form_call(cx, async move {
                    let added = core.rest(&inst)?.add_friend(&handle).await?;
                    Ok(match added.kind {
                        hermes_client_core::proto::models::RelationshipKind::Friend => {
                            format!("You and {} are friends", added.user.name())
                        }
                        _ => format!("Friend request sent to {}", added.user.handle()),
                    })
                });
            }
            _ => unreachable!("not a personal form"),
        }
        Ok(())
    }

    pub(super) fn form_call(
        &self,
        cx: &mut Context<Self>,
        work: impl std::future::Future<Output = Result<String, CoreError>> + Send + 'static,
    ) {
        let serial = self.form_serial;
        self.run(cx, work, move |this, result, _, cx| {
            let mine = (this.form.as_ref()).is_none_or(|f| f.busy && f.serial == serial);
            this.form_answer(mine, result.map_err(|e| e.to_string()), cx);
        });
    }
}
