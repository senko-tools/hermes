//! Each form, opened with its fields filled in.

use super::*;

/// How long a poll can be open, in seconds.
pub(super) const POLL_LENGTHS: [(&str, Option<u32>); 4] = [
    ("1 hour", Some(60 * 60)),
    ("1 day", Some(24 * 60 * 60)),
    ("1 week", Some(7 * 24 * 60 * 60)),
    ("No end", None),
];
/// Where the options start among a poll form's fields.
pub(super) const POLL_FIRST_OPTION: usize = 3;

impl Shell {
    pub fn open_form_create_space(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::CreateSpace(inst), "Create a server", "Create")
            .text("A server is a home for your group, with its own channels, roles and members.");
        self.close_later("form", |s| s.form = None, cx);
        let built = Self::fields(form, window, cx).text("Name", "e.g. Friends", "");
        self.finish(built);
    }

    /// Join a server with an invite someone sent: on the account it is for, or adding that
    /// account first.
    pub fn open_form_join_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = Form::new(Purpose::JoinServer, "Join a server", "Join")
            .text("Paste the invite link someone sent you.");
        self.close_later("form", |s| s.form = None, cx);
        let built = Self::fields(form, window, cx).text("Invite link", "https://…/invite/…", "");
        self.finish(built);
    }

    /// A server of one's own for the list Setup offers.
    pub fn open_form_add_known_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = Form::new(Purpose::AddKnownServer, "Add a server to the list", "Add")
            .text("You can pick it by name when you add an account.");
        self.close_later("form", |s| s.form = None, cx);
        let built = Self::fields(form, window, cx)
            .text("Name", "e.g. Friends", "")
            .text("Address", "chat.example.com", "");
        self.finish(built);
    }

    /// A text or number setting of a plugin.
    pub fn open_form_plugin_setting(
        &mut self,
        plugin: String,
        setting: hermes_plugins::manifest::Setting,
        value: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let label = setting.label.clone();
        let form = Form::new(
            Purpose::PluginSetting {
                plugin,
                setting: setting.clone(),
            },
            label.clone(),
            "Save",
        )
        .text(setting.hint);
        self.close_later("form", |s| s.form = None, cx);
        let built = Self::fields(form, window, cx).text(&label, "", now);
        self.finish(built);
    }

    pub fn open_form_create_channel(
        &mut self,
        inst: InstanceId,
        space: Id,
        parent: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roles: Vec<(Id, String)> = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space))
                .map(|st| {
                    st.roles
                        .iter()
                        .filter(|r| !r.is_everyone())
                        .map(|r| (r.id, r.name.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let feeds = (self.core.store().instance(&inst))
            .is_some_and(|s| s.has_feature(hermes_client_core::proto::compat::features::WEBHOOKS));
        let form = Form::new(
            Purpose::CreateChannel {
                inst,
                space,
                parent,
                roles: roles.iter().map(|(id, _)| *id).collect(),
            },
            "Create a channel",
            "Create",
        );
        let mut fields = Self::fields(form, window, cx)
            .text("Name", "e.g. general", "")
            .choice(
                "Kind",
                if feeds {
                    "In a feed only webhooks post, like news from other programs. It is never \
                     encrypted."
                } else {
                    ""
                },
                if feeds {
                    &["Text", "Voice", "Feed"]
                } else {
                    &["Text", "Voice"]
                },
                "Text",
            )
            .check(
                "Private channel",
                "Only the roles you tick below (and administrators) can see it.",
                false,
            );
        fields.form.gate = Some(2);
        for (_, role) in roles {
            fields = fields.check(&format!("Allow {role}"), "", false);
        }
        self.finish(fields);
    }

    pub fn open_form_create_category(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::CreateCategory { inst, space },
            "Create a category",
            "Create",
        )
        .text("Categories group channels in the sidebar. Drag channels onto it afterwards.");
        let fields = Self::fields(form, window, cx).text("Name", "e.g. Games", "");
        self.finish(fields);
    }

    /// The categories of the space `channel` is in: `(id, name)`, in their order.
    pub(super) fn categories_of(&self, inst: &str, channel: Id) -> Vec<(Id, String)> {
        let store = self.core.store();
        let Some(s) = store.instance(inst) else {
            return Vec::new();
        };
        let Some(space) = s.space_of(channel) else {
            return Vec::new();
        };
        hermes_client_core::view::channel_tree(s, space)
            .into_iter()
            .filter(|c| c.kind == ChannelKind::Category)
            .map(|c| (c.id, c.name))
            .collect()
    }

    pub fn open_form_edit_channel(
        &mut self,
        inst: InstanceId,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.channel(channel).cloned())
        };
        let Some(c) = c else { return };
        let max_slowmode = self.limits(&inst).max_slowmode_secs;
        let title = match c.kind {
            ChannelKind::Category => "Edit category",
            ChannelKind::GroupDm => "Rename group",
            _ => "Edit channel",
        };
        let categories = if matches!(
            c.kind,
            ChannelKind::Text | ChannelKind::Voice | ChannelKind::Feed
        ) {
            self.categories_of(&inst, channel)
        } else {
            Vec::new()
        };
        let form = Form::new(
            Purpose::EditChannel {
                inst: inst.clone(),
                channel,
                categories: categories.iter().map(|(id, _)| *id).collect(),
                // As the choice shows it: a category I cannot see shows as "None", and leaving
                // that as it is must not take the channel out of it.
                parent: c
                    .parent_id
                    .filter(|p| categories.iter().any(|(id, _)| id == p)),
            },
            title,
            "Save",
        );
        let mut fields =
            Self::fields(form, window, cx).text("Name", "", c.name.clone().unwrap_or_default());
        if c.kind == ChannelKind::Feed {
            fields = fields.text(
                "Topic",
                "What is this channel about?",
                c.topic.clone().unwrap_or_default(),
            );
        }
        if matches!(c.kind, ChannelKind::Text | ChannelKind::Voice) {
            let slow = SLOWMODE
                .iter()
                .find(|(_, v)| *v == c.slowmode_secs)
                .map_or("Off", |(l, _)| *l);
            fields = fields
                .text(
                    "Topic",
                    "What is this channel about?",
                    c.topic.clone().unwrap_or_default(),
                )
                .choice(
                    "Slow mode",
                    "How long members wait between messages.",
                    &labels_up_to(&SLOWMODE, max_slowmode.max(c.slowmode_secs)),
                    slow,
                );
        }
        if c.kind == ChannelKind::Voice {
            fields = fields
                .text_hint(
                    "User limit",
                    "People with Move members can always join.",
                    "0 = no limit",
                    c.user_limit.unwrap_or(0).to_string(),
                )
                .text(
                    "Bitrate (kbit/s)",
                    "64",
                    c.bitrate
                        .map_or_else(|| "64".to_owned(), |b| (b / 1000).to_string()),
                );
        }
        if matches!(
            c.kind,
            ChannelKind::Text | ChannelKind::Voice | ChannelKind::Feed
        ) {
            // Option 0 is "None", then the categories.
            let current = categories
                .iter()
                .position(|(id, _)| Some(*id) == c.parent_id)
                .map_or(0, |i| i + 1);
            let mut options = vec![NO_CATEGORY];
            options.extend(categories.iter().map(|(_, name)| name.as_str()));
            fields = fields.choice_at("Category", "The group it shows under.", &options, current);
        }
        self.finish(fields);
    }

    pub fn open_form_ban(
        &mut self,
        inst: InstanceId,
        space: Id,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = {
            let store = self.core.store();
            store
                .instance(&inst)
                .map(|s| s.display_name(Some(space), user))
                .unwrap_or_default()
        };
        let form = Form::new(
            Purpose::Ban { inst, space, user },
            format!("Ban {name}?"),
            "Ban",
        )
        .text("They are removed from the server and cannot rejoin until unbanned.")
        .danger();
        let fields = Self::fields(form, window, cx)
            .text("Reason (optional)", "Shown in the ban list", "")
            .choice(
                "Delete their recent messages",
                "",
                &labels(&BAN_DELETE),
                BAN_DELETE[0].0,
            )
            .choice("How long", "", &labels(&BAN_LENGTH), BAN_LENGTH[0].0);
        self.finish(fields);
    }

    pub fn open_form_timeout(
        &mut self,
        inst: InstanceId,
        space: Id,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = (self.core.store().instance(&inst))
            .map(|s| s.display_name(Some(space), user))
            .unwrap_or_default();
        let form = Form::new(
            Purpose::Timeout { inst, space, user },
            format!("Time out {name}"),
            "Time out",
        )
        .text("Until it ends they can read and listen, but not write, react or speak.");
        let fields = Self::fields(form, window, cx)
            .text("Reason (optional)", "Shown in the audit log", "")
            .choice(
                "How long",
                "",
                &labels(&TIMEOUT_LENGTH),
                TIMEOUT_LENGTH[0].0,
            );
        self.finish(fields);
    }

    pub fn open_form_describe(
        &mut self,
        key: crate::shell::ChannelKey,
        upload: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = (self.chats.get(&key))
            .and_then(|v| v.uploads.iter().find(|u| u.local == upload))
            .and_then(|u| match &u.state {
                crate::channel::UploadState::Ready(a) => a.sealed.as_ref()?.alt.clone(),
                _ => None,
            })
            .unwrap_or_default();
        let form = Form::new(
            Purpose::Describe { key, upload },
            "Describe the picture",
            "Save",
        )
        .text("For people who can't see it, or when it doesn't load. It is encrypted, too.");
        let fields =
            Self::fields(form, window, cx).text("What it shows", "e.g. A cat on a keyboard", now);
        self.finish(fields);
    }

    pub fn open_form_afk(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (channels, now) = {
            let store = self.core.store();
            let Some(st) = store.instance(&inst).and_then(|s| s.spaces.get(&space)) else {
                return;
            };
            let mut channels: Vec<_> = (st.channels.values())
                .filter(|c| c.kind == ChannelKind::Voice)
                .map(|c| (c.position, c.id, c.name.clone().unwrap_or_default()))
                .collect();
            channels.sort();
            (channels, st.space.afk)
        };
        let names: Vec<&str> = ["None"]
            .into_iter()
            .chain(channels.iter().map(|(.., name)| name.as_str()))
            .collect();
        let chosen = now
            .and_then(|afk| channels.iter().position(|(_, id, _)| *id == afk.channel_id))
            .map_or(0, |at| at + 1);
        let after = (AFK_AFTER.iter())
            .find(|(_, minutes)| now.is_some_and(|afk| afk.minutes == *minutes))
            .unwrap_or(&AFK_AFTER[1]);
        let form = Form::new(
            Purpose::Afk {
                inst,
                space,
                channels: channels.iter().map(|(_, id, _)| *id).collect(),
            },
            "AFK channel",
            "Save",
        )
        .text(
            "Someone in voice who neither touches their computer nor says anything is taken to \
             this channel. Not while they share their screen.",
        );
        let fields = Self::fields(form, window, cx)
            .choice_at("Channel", "", &names, chosen)
            .choice("After", "", &labels(&AFK_AFTER), after.0);
        self.finish(fields);
    }

    pub fn open_form_nickname(
        &mut self,
        inst: InstanceId,
        space: Id,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.member(space, user))
                .and_then(|m| m.nickname.clone())
                .unwrap_or_default()
        };
        let form = Form::new(
            Purpose::Nickname { inst, space, user },
            "Change nickname",
            "Save",
        )
        .text("A nickname is only used in this server. Leave it empty to remove it.");
        let fields = Self::fields(form, window, cx).text("Nickname", "", current);
        self.finish(fields);
    }

    pub fn open_form_poll(
        &mut self,
        key: crate::shell::ChannelKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let encrypted = {
            let store = self.core.store();
            store
                .instance(&key.0)
                .is_some_and(|s| s.channel_encrypted(key.1))
        };
        let form = Form::new(Purpose::Poll(key), "Make a poll", "Send").text(if encrypted {
            "The question and options are encrypted. The server counts the votes, so it knows who \
             chose which option, but not what the options say. Others see only the numbers."
        } else {
            "Others see only how many chose each option. The server also knows who chose what."
        });
        let ends = POLL_LENGTHS.map(|(name, _)| name);
        let fields = Self::fields(form, window, cx)
            .text("Question", "What do you want to ask?", "")
            .choice_at("Open for", "You can end it earlier.", &ends, 1)
            .check("Several answers", "People can choose more than one.", false)
            .text("Option 1", "", "")
            .text("Option 2", "", "");
        self.finish(fields);
    }

    /// The options of a poll form: another empty one appears once the last is filled in.
    pub(super) fn grow_poll_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        let options = form.fields.len().saturating_sub(POLL_FIRST_OPTION);
        if !matches!(form.purpose, Purpose::Poll(_))
            || options >= hermes_client_core::proto::api::NewPoll::MAX_OPTIONS
            || form.value(form.fields.len() - 1, cx).is_empty()
        {
            return;
        }
        if let Some(form) = self.form.take() {
            let label = format!("Option {}", options + 1);
            let fields = Self::fields(form, window, cx).text(&label, "", "");
            self.form = Some(fields.form);
            cx.notify();
        }
    }

    fn emoji_name(&self, inst: &str, space: Id, emoji: Id) -> String {
        let store = self.core.store();
        store
            .instance(inst)
            .and_then(|s| s.spaces.get(&space))
            .and_then(|s| s.emojis.iter().find(|e| e.id == emoji))
            .map(|e| e.name.clone())
            .unwrap_or_default()
    }

    /// One setting of the server, as text ([`crate::settings::server_settings`]).
    #[allow(clippy::too_many_arguments)]
    pub fn open_form_setting(
        &mut self,
        inst: InstanceId,
        key: &'static str,
        name: &str,
        text: String,
        now: &str,
        danger: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::ServerSetting { inst, key }, name, "Save").text(text);
        let form = if danger { form.danger() } else { form };
        let fields = Self::fields(form, window, cx).text(name, "", now);
        self.finish(fields);
    }

    pub fn open_form_new_webhook(
        &mut self,
        inst: InstanceId,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::NewWebhook { inst, channel },
            "New webhook",
            "Create",
        )
        .text(
            "You get an address for the other program. What it posts is not end-to-end encrypted: \
             the server can read it.",
        );
        let fields = Self::fields(form, window, cx).text("Name", "e.g. Builds", "");
        self.finish(fields);
    }

    pub fn open_form_delete_webhook(
        &mut self,
        inst: InstanceId,
        channel: Id,
        webhook: Id,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let purpose = Purpose::DeleteWebhook {
            inst,
            channel,
            webhook,
        };
        let form = Form::new(purpose, "Delete webhook", "Delete").text(format!(
            "The address of {name} stops working for good. What it posted stays."
        ));
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub fn open_form_rename_emoji(
        &mut self,
        inst: InstanceId,
        space: Id,
        emoji: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.emoji_name(&inst, space, emoji);
        let form = Form::new(
            Purpose::RenameEmoji { inst, space, emoji },
            "Rename emoji",
            "Save",
        )
        .text("2 to 24 of a-z, 0-9 and _. Messages already sent keep the name they have.");
        let fields = Self::fields(form, window, cx).text("Name", "", current);
        self.finish(fields);
    }

    pub fn open_form_remove_emoji(
        &mut self,
        inst: InstanceId,
        space: Id,
        emoji: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.emoji_name(&inst, space, emoji);
        let form = Form::new(
            Purpose::RemoveEmoji { inst, space, emoji },
            "Remove emoji",
            "Remove",
        )
        .text(format!(
            "Messages and reactions with :{name}: show its name instead of the picture."
        ));
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub fn open_form_jump_to_date(
        &mut self,
        inst: InstanceId,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (now, offset) = (hermes_client_core::now_ms(), self.utc_offset);
        let today = hermes_client_core::time::format(now, "%Y-%m-%d", offset);
        let page = hermes_client_core::time::month_of(now, offset);
        let form = Form::new(
            Purpose::JumpToDate { inst, channel },
            "Jump to a date",
            "Go",
        )
        .text("The channel shows its messages from the start of that day.");
        let fields = Self::fields(form, window, cx).date("Date", today, page);
        self.finish(fields);
    }

    pub fn open_form_invite(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let limits = self.limits(&inst);
        let form = Form::new(
            Purpose::CreateInvite { inst, space },
            "Create an invite link",
            "Create and copy",
        );
        let offered = labels_up_to(&INVITE_EXPIRY, limits.invite_max_secs);
        // The server's own default when it is offered, else the longest offered below it.
        let default = INVITE_EXPIRY
            .iter()
            .filter(|(l, v)| *v != 0 && *v <= limits.invite_default_secs && offered.contains(l))
            .max_by_key(|(_, v)| *v)
            .map_or("Never", |(l, _)| *l);
        let fields = Self::fields(form, window, cx)
            .choice("Expires after", "", &offered, default)
            .choice("Max uses", "", &labels(&INVITE_USES), "No limit");
        self.finish(fields);
    }

    pub fn open_form_username(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.me.as_ref().map(|m| m.user.username.clone()))
                .unwrap_or_default()
        };
        let form = Form::new(Purpose::ChangeUsername(inst), "Change username", "Change").text(
            "Your display name stays as it is. The # number stays too, unless someone with the \
                 new name already has it.",
        );
        let fields = Self::fields(form, window, cx)
            .text("New username", "letters a-z, digits, _ and .", current)
            .password("Current password");
        self.finish(fields);
    }

    /// Asks for `name#1234`; with several instances, also which of them.
    pub fn open_form_add_friend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let instances = self.core.instance_ids();
        if instances.is_empty() {
            self.error("Add an account first", cx);
            return;
        }
        let form = Form::new(Purpose::AddFriend, "Add a friend", "Send request")
            .text("Ask them for their whole name: it is on their user panel, like name#1234.");
        let mut fields = Self::fields(form, window, cx).text("Name", "name#1234", "");
        if instances.len() > 1 {
            // Each account as its name and server (#100); the one in use first chosen.
            let labels: Vec<String> = instances
                .iter()
                .map(|i| self.core.account_label(i))
                .collect();
            let options: Vec<&str> = labels.iter().map(String::as_str).collect();
            let chosen = self
                .default_account()
                .and_then(|d| instances.iter().position(|i| *i == d))
                .unwrap_or(0);
            fields = fields.choice_at("As", "", &options, chosen);
        }
        self.finish(fields);
    }

    pub fn open_form_password(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::ChangePassword(inst), "Change password", "Change").text(
            "Your other devices are signed out afterwards. Sign in there with the new password.",
        );
        let fields = Self::fields(form, window, cx)
            .password("Current password")
            .password("New password")
            .password("New password again")
            .check(
                "Someone may know my old password",
                "Also replaces the keys they could have opened with it. The people you write to \
                 see a new device.",
                false,
            );
        self.finish(fields);
    }

    /// Typing my password once: turns easy sign-in on, or opens my messages on this device.
    pub fn open_form_easy_sign_in(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let status = self.core.key_status(&inst);
        let (title, text) = if status.easy {
            (
                "Open your messages here",
                "Your password opens the sealed copy of your keys, so older messages can be read \
                 on this device.",
            )
        } else {
            (
                "Turn on easy sign-in",
                "Your password will then be all you need to read your messages on a new device. \
                 Your server keeps your keys sealed: it can't open them, and it is no longer sent \
                 your password. A weak password would be the weak spot, so pick a good one.",
            )
        };
        let form = Form::new(Purpose::EasySignIn(inst), title, "Continue").text(text);
        let fields = Self::fields(form, window, cx).password("Your password");
        self.finish(fields);
    }

    pub fn open_form_easy_sign_in_off(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = if self.core.key_status(&inst).recovery {
            "A new device will then need your recovery key, or another device of yours, to read \
             older messages. Other devices ask for the recovery key once."
        } else {
            "You have no recovery key, so the copy of your keys is deleted from the server. If you \
             lose your devices, your older messages are gone for good. Set up a recovery key first \
             to be safe."
        };
        let form = Form::new(
            Purpose::EasySignInOff(inst),
            "Turn off easy sign-in",
            "Turn off",
        )
        .danger()
        .text(text);
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub fn open_form_quick_reactions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.config.buffer.quick_reactions.clone();
        let form = Form::new(Purpose::QuickReactions, "Quick reactions", "Save")
            .text("The reactions offered first, separated by spaces.");
        let fields = Self::fields(form, window, cx).text("Reactions", "", current);
        self.finish(fields);
    }

    pub fn open_form_quiet_hours(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (from, to) = (
            self.config.notifications.quiet_from.clone(),
            self.config.notifications.quiet_to.clone(),
        );
        let form = Form::new(Purpose::QuietHours, "Quiet hours", "Save")
            .text("No notifications between these times, like 22:00 and 07:00. Empty: none.");
        let fields = Self::fields(form, window, cx)
            .text("From", "22:00", from)
            .text("Until", "07:00", to);
        self.finish(fields);
    }

    pub fn open_form_keywords(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.config.notifications.keywords.clone();
        let form = Form::new(Purpose::Keywords, "Words that notify me", "Save")
            .text("Messages with these words notify like a mention. Separate them with spaces.");
        let fields = Self::fields(form, window, cx).text("Words", "", current);
        self.finish(fields);
    }

    pub fn open_form_note(
        &mut self,
        inst: InstanceId,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.core.note(&inst, user).unwrap_or_default();
        let form = Form::new(Purpose::Note { inst, user }, "Personal note", "Save")
            .text("Only you see this, and only on this device.");
        let fields = Self::fields(form, window, cx).text("Note", "", current);
        self.finish(fields);
    }

    pub fn open_form_rename_device(
        &mut self,
        inst: InstanceId,
        session: Id,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::RenameDevice { inst, session },
            "Name this device",
            "Save",
        )
        .text("Only you see it, in this list. Empty goes back to what the device says it is.");
        let fields = Self::fields(form, window, cx).text("Name", "Work laptop", current);
        self.finish(fields);
    }

    pub fn open_form_local_name(
        &mut self,
        inst: InstanceId,
        user: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.core.local_name(&inst, user).unwrap_or_default();
        let form = Form::new(
            Purpose::LocalName { inst, user },
            "Name them for me",
            "Save",
        )
        .text("Shown instead of their name, only to you. Empty goes back to theirs.");
        let fields = Self::fields(form, window, cx).text("Name", "", current);
        self.finish(fields);
    }

    pub fn open_form_login_code(
        &mut self,
        sign_in: SignIn,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let purpose = Purpose::LoginCode { sign_in, restore };
        let form = Form::new(purpose, "Two-factor login", "Sign in")
            .text("Enter the six digits your authenticator shows for this account.");
        let fields = Self::fields(form, window, cx).text("Code", "123456", "");
        self.finish(fields);
    }

    /// Asks whether to bring back an account that waits to be deleted on `deletes_at`.
    pub fn open_form_restore_account(
        &mut self,
        sign_in: SignIn,
        deletes_at: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let date = hermes_client_core::time::short_date(deletes_at, self.utc_offset);
        let purpose = Purpose::RestoreAccount(sign_in);
        let form = Form::new(purpose, "Restore your account?", "Restore").text(format!(
            "This account is scheduled for deletion on {date}. Restoring it brings back your \
             servers, roles and friends."
        ));
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub fn open_form_two_factor_begin(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::TwoFactorBegin(inst),
            "Two-factor login",
            "Continue",
        )
        .text("Signing in will also need a code from an authenticator app.");
        let fields = Self::fields(form, window, cx).password("Your password");
        self.finish(fields);
    }

    pub(super) fn open_form_two_factor_confirm(
        &mut self,
        inst: InstanceId,
        secret: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::TwoFactorConfirm(inst),
            "Add it to your authenticator",
            "Turn on",
        )
        .text(format!(
            "Add an account by hand with this key, then enter the code it shows. If you lose \
                 the authenticator, an administrator has to turn this off for you.\n\n{secret}"
        ));
        let fields = Self::fields(form, window, cx).text("Code", "123456", "");
        self.finish(fields);
    }

    pub fn open_form_two_factor_disable(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::TwoFactorDisable(inst),
            "Turn off two-factor login",
            "Turn off",
        )
        .danger();
        let fields = Self::fields(form, window, cx)
            .password("Your password")
            .text("Code from your authenticator", "123456", "");
        self.finish(fields);
    }

    /// A new address for my account.
    pub fn open_form_email(
        &mut self,
        inst: InstanceId,
        now: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::Email(inst), "Email address", "Send code").text(
            "Only for a new password when you forgot yours, and to tell you of new sign-ins. The \
             people who run this server can see it, nobody else. It does not open your messages.",
        );
        let fields = Self::fields(form, window, cx)
            .text("Email address", "you@example.com", now)
            .password("Your password");
        self.finish(fields);
    }

    pub(super) fn open_form_email_code(
        &mut self,
        inst: InstanceId,
        address: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::EmailCode(inst), "Check your mail", "Confirm").text(format!(
            "A code is on its way to {address}. It can take a minute, and it may be in the spam \
             folder."
        ));
        let fields = Self::fields(form, window, cx).text("Code", "ABCD-EFGH-JKLM", "");
        self.finish(fields);
    }

    pub fn open_form_remove_email(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::RemoveEmail(inst),
            "Remove your email address",
            "Remove",
        )
        .danger()
        .text("If you forget your password, only an administrator can then give you a new one.");
        let fields = Self::fields(form, window, cx).password("Your password");
        self.finish(fields);
    }

    pub fn open_form_test_email(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::TestEmail(inst), "Send a test mail", "Send").text(
            "To an address of yours. Look whether it arrives, and that it is not in the spam \
             folder.",
        );
        let fields = Self::fields(form, window, cx).text("Email address", "you@example.com", "");
        self.finish(fields);
    }

    pub fn open_form_delete_account(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match self.deletion_grace_days(&inst) {
            0 => "This cannot be undone. Your name, picture and devices go, and you leave every \
                  server. Servers you own have to be given away or deleted first."
                .to_owned(),
            days => format!(
                "You are signed out everywhere and others see a deactivated account. You can \
                 restore it by signing in within {}; after that it is gone for good. Servers \
                 you own have to be given away or deleted first.",
                if days == 1 {
                    "a day".to_owned()
                } else {
                    format!("{days} days")
                }
            ),
        };
        let form = Form::new(
            Purpose::DeleteAccount(inst),
            "Delete your account?",
            "Delete account",
        )
        .text(text)
        .danger();
        let fields = Self::fields(form, window, cx)
            .password("Your password")
            .check("Also delete all my messages", "", false);
        self.finish(fields);
    }

    /// Picks the roles to view a server as; `@everyone` is always counted.
    pub fn open_form_view_as_roles(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roles: Vec<(Id, String)> = {
            let store = self.core.store();
            store
                .instance(&inst)
                .and_then(|s| s.spaces.get(&space))
                .map(|st| {
                    st.roles
                        .iter()
                        .filter(|r| !r.is_everyone())
                        .map(|r| (r.id, r.name.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let form = Form::new(
            Purpose::ViewAsRoles {
                inst,
                space,
                roles: roles.iter().map(|(id, _)| *id).collect(),
            },
            "View server as",
            "View",
        )
        .text(if roles.is_empty() {
            "See the server as someone with only @everyone sees it: it has no other roles yet. \
             Only this window changes, and nothing can be changed until you stop."
        } else {
            "See the server as someone with the roles ticked below (and @everyone) sees it. \
             Only this window changes, and nothing can be changed until you stop."
        });
        let mut fields = Self::fields(form, window, cx);
        for (_, name) in &roles {
            fields = fields.check(name, "", false);
        }
        self.finish(fields);
    }

    /// `messages_go`: the server's config deletes the account's messages too.
    pub fn open_form_admin_delete_user(
        &mut self,
        inst: InstanceId,
        user: Id,
        handle: String,
        messages_go: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let days = self.deletion_grace_days(&inst);
        let messages = if messages_go {
            "Their messages are deleted too."
        } else {
            "Their messages stay, under a nameless account."
        };
        let text = if days == 0 {
            format!("This cannot be undone. {messages}")
        } else {
            format!(
                "They are signed out everywhere and can restore the account by signing in \
                 within {days} days, unless you delete it now. {messages}"
            )
        };
        let form = Form::new(
            Purpose::AdminDeleteUser {
                inst,
                user,
                handle: handle.clone(),
            },
            format!("Delete {handle}?"),
            "Delete account",
        )
        .text(text)
        .danger();
        let mut fields =
            Self::fields(form, window, cx).text("Type their name to confirm", &handle, "");
        if days > 0 {
            fields = fields.check("Delete now, without the grace period", "", false);
        }
        self.finish(fields);
    }

    pub fn open_form_report(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        excerpt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::Report {
                inst,
                channel,
                message,
                excerpt,
            },
            "Report this message",
            "Report",
        )
        .text("The moderators see your reason and the words of this message, even if it is encrypted.");
        let fields = Self::fields(form, window, cx).text("What is wrong with it?", "", "");
        self.finish(fields);
    }
}
