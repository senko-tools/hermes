//! The message box: suggestions, editing, sending and slash commands.

use super::*;

impl Shell {
    pub(super) fn composer_changed(&mut self, key: &ChannelKey, cx: &mut Context<Self>) {
        let Some(view) = self.chats.get(key) else {
            return;
        };
        let text = view.input.read(cx).value().to_string();
        if !text.trim().is_empty() && !text.starts_with('/') && view.editing.is_none() {
            self.core.typing(&key.0, key.1);
        }
        self.refresh_suggestions(key, cx);
        self.keep_draft_soon(key, cx);
    }

    /// Autocomplete for the token at the cursor.
    pub(super) fn refresh_suggestions(&mut self, key: &ChannelKey, cx: &mut Context<Self>) {
        let Some(view) = self.chats.get(key) else {
            return;
        };
        let (text, cursor) = {
            let input = view.input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let mut suggestions = match token_before(&text, cursor) {
            Some((_, token)) => self
                .core
                .store()
                .instance(&key.0)
                .map(|s| view::complete(s, key.1, &token, MAX_SUGGESTIONS))
                .unwrap_or_default(),
            None => Vec::new(),
        };
        if let Some(typed) = text.strip_prefix('/')
            && cursor == text.len()
            && !typed.contains(char::is_whitespace)
        {
            let others = self.others_commands(key, typed);
            // Hermes' own come first, but leave room: a bare `/` alone would fill the list.
            let room = MAX_SUGGESTIONS - others.len().min(MAX_SUGGESTIONS / 2);
            suggestions.truncate(room);
            suggestions.extend(others);
            suggestions.truncate(MAX_SUGGESTIONS);
        }
        let Some(view) = self.chats.get_mut(key) else {
            return;
        };
        if suggestions != view.suggestions {
            view.suggestion = 0;
        }
        view.suggestions = suggestions;
        cx.notify();
    }

    /// The commands of plugins and bots that start with `typed`; Hermes' own of the same name win.
    fn others_commands(&self, key: &ChannelKey, typed: &str) -> Vec<Suggestion> {
        let typed = typed.to_lowercase();
        let plugins = self
            .plugin_commands()
            .into_iter()
            .filter(|(_, command)| command.name.starts_with(&typed))
            .map(|(_, command)| Suggestion {
                label: format!("/{}  {}", command.name, command.description),
                insert: format!("/{} ", command.name),
            });
        let store = self.core.store();
        let bots = store
            .instance(&key.0)
            .map(|s| bots::suggest(s, key.1, &typed))
            .unwrap_or_default();
        let mut taken: HashSet<String> = commands::COMMANDS
            .iter()
            .map(|(name, _)| format!("/{name} "))
            .collect();
        plugins
            .chain(bots)
            .filter(|s| taken.insert(s.insert.clone()))
            .collect()
    }

    /// Replaces the token before the cursor with suggestion `n`.
    pub fn accept_suggestion(
        &mut self,
        key: &ChannelKey,
        n: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.chats.get_mut(key) else {
            return;
        };
        let Some(insert) = view.suggestions.get(n).map(|s| s.insert.clone()) else {
            return;
        };
        view.suggestions.clear();
        let input = view.input.clone();
        input.update(cx, |input, cx| {
            let text = input.value().to_string();
            if let Some((start, _)) = token_before(&text, input.cursor()) {
                let end = input.cursor();
                let new = format!("{}{insert}{}", &text[..start], &text[end..]);
                let cursor = start + insert.len();
                input.set_value(new, window, cx);
                let position = input.text().offset_to_position(cursor);
                input.set_cursor_position(position, window, cx);
            }
        });
        cx.notify();
    }

    pub(super) fn composer_enter(
        &mut self,
        key: &ChannelKey,
        shift: bool,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let send = if self.config.buffer.enter_sends {
            !shift
        } else {
            shift || secondary
        };
        if send {
            // Sending trims the end, so a newline the box already put in for Shift+Enter (when
            // Enter doesn't send) is not sent.
            self.submit(key.clone(), window, cx);
        } else if !shift // The box inserts the newline for Shift+Enter itself.
            && let Some(view) = self.chats.get(key)
        {
            view.input
                .update(cx, |input, cx| input.insert("\n", window, cx));
        }
    }

    pub(crate) fn set_composer_text(
        &mut self,
        key: &ChannelKey,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.chats.get(key) {
            let text = text.to_owned();
            view.input.update(cx, |input, cx| {
                let end = text.len();
                input.set_value(text, window, cx);
                let position = input.text().offset_to_position(end);
                input.set_cursor_position(position, window, cx);
            });
            self.keep_draft_soon(key, cx);
        }
    }

    /// Inserts text at the cursor of a channel's message box and gives it the keyboard.
    pub fn insert_text(
        &mut self,
        key: &ChannelKey,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.chats.get(key) {
            let text = text.to_owned();
            view.input.update(cx, |input, cx| {
                input.insert(text, window, cx);
                input.focus(window, cx);
            });
        }
    }

    pub fn start_edit(
        &mut self,
        key: &ChannelKey,
        message: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Mentions are edited as typed: `@bob`, not `<@3>`.
        let content = {
            let store = self.core.store();
            store.instance(&key.0).and_then(|s| {
                let message = s.window(key.1)?.get(message)?;
                // People voted on what a poll says.
                (message.poll.is_none())
                    .then(|| view::readable_mentions(s, key.1, &message.content))
            })
        };
        let Some(content) = content else { return };
        self.edit_with(key, message, &content, window, cx);
    }

    /// Edits `message` with `content` in the box.
    fn edit_with(
        &mut self,
        key: &ChannelKey,
        message: Id,
        content: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.chats.get_mut(key) {
            let typed = view.input.read(cx).value().to_string();
            view.begin_edit(message, typed);
        }
        self.set_composer_text(key, content, window, cx);
        cx.notify();
    }

    /// Leaves an edit, if there is one: the draft from before is in the box again.
    pub(super) fn leave_edit(
        &mut self,
        key: &ChannelKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.chats.get_mut(key)
            && view.editing.is_some()
        {
            let draft = view.end_edit();
            self.set_composer_text(key, &draft, window, cx);
        }
    }

    /// Up in an empty box: edit my last message.
    pub fn edit_last(&mut self, key: &ChannelKey, window: &mut Window, cx: &mut Context<Self>) {
        let last = {
            let store = self.core.store();
            let s = store.instance(&key.0);
            let me = s.and_then(|s| s.me_id());
            s.and_then(|s| s.window(key.1)).and_then(|w| {
                w.messages
                    .iter()
                    .rev()
                    .find(|m| Some(m.author.id) == me && !m.deleted && m.poll.is_none())
                    .map(|m| m.id)
            })
        };
        if let Some(id) = last {
            self.start_edit(key, id, window, cx);
        }
    }

    /// Escape in the message box: closes the popup, else leaves reply/edit mode, else marks read.
    pub fn composer_cancel(
        &mut self,
        key: &ChannelKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.chats.get_mut(key) else {
            return;
        };
        if !view.suggestions.is_empty() {
            view.suggestions.clear();
        } else if view.editing.is_some() {
            self.leave_edit(key, window, cx);
        } else if view.reply_to.is_some() {
            view.reply_to = None;
        } else if self.thread_pane().as_ref() == Some(key) {
            self.close_thread(cx);
        } else {
            self.run_action(
                Target::Channel(key.0.clone(), key.1),
                Action::MarkRead,
                window,
                cx,
            );
        }
        cx.notify();
    }

    /// Sends the draft (or saves the edit, or runs a slash command).
    pub(super) fn submit(&mut self, key: ChannelKey, window: &mut Window, cx: &mut Context<Self>) {
        let (inst, channel) = key.clone();
        let Some(view) = self.chats.get(&key) else {
            return;
        };
        let text = view.input.read(cx).value().trim_end().to_owned();
        // `@bob` and `#general` as typed become real mentions.
        let resolve = |this: &Self, text: String| {
            let store = this.core.store();
            match store.instance(&inst) {
                Some(s) => view::resolve_mentions(s, channel, &text),
                None => text,
            }
        };
        let too_long = |this: &Self, text: &str| {
            let store = this.core.store();
            store.instance(&inst).and_then(|s| s.message_refusal(text))
        };
        if let Some(message) = view.editing {
            let typed = text.clone();
            let text = resolve(self, text);
            // The text may go while files are left: they then are the message.
            let has_files = || {
                let store = self.core.store();
                store
                    .instance(&inst)
                    .and_then(|s| s.window(channel)?.get(message))
                    .is_some_and(|m| !m.attachments.is_empty())
            };
            if text.trim().is_empty() && !has_files() {
                self.error("A message cannot be empty; delete it instead.", cx);
                return;
            }
            if let Some(refusal) = too_long(self, &text) {
                self.info(refusal, cx);
                return;
            }
            self.leave_edit(&key, window, cx);
            let core = self.core.clone();
            self.run(
                cx,
                async move { core.edit_message(&inst, channel, message, &text).await },
                move |this, result, window, cx| {
                    if let Err(err) = result {
                        this.error(format!("could not edit: {err}"), cx);
                        // What was typed is not lost, unless another edit has the box by now.
                        if this.chats.get(&key).is_some_and(|v| v.editing.is_none()) {
                            this.edit_with(&key, message, &typed, window, cx);
                        }
                    }
                },
            );
            return;
        }
        let Some(attachments) = view.ready_attachments() else {
            if let Some(view) = self.chats.get_mut(&key) {
                view.send_when_ready = true;
            }
            cx.notify();
            return;
        };
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        let command = if text.trim().is_empty() {
            SlashCommand::Send(String::new())
        } else {
            match commands::parse(&text) {
                Ok(c) => c,
                Err(err) => {
                    // Hermes' own commands win; the rest may be a plugin's.
                    if let commands::CommandError::Unknown(name) = &err {
                        let name = name.to_lowercase();
                        let args = text.split_once(char::is_whitespace).map_or("", |(_, a)| a);
                        if self.run_plugin_command(None, &name, args.trim(), cx) {
                            self.set_composer_text(&key, "", window, cx);
                            return;
                        }
                        if self.use_bot_command(&key, &name, args.trim(), &text, window, cx) {
                            return;
                        }
                    }
                    self.error(err.to_string(), cx);
                    return;
                }
            }
        };
        if let Some(refusal) = command
            .message_text()
            .and_then(|content| too_long(self, &resolve(self, content)))
        {
            self.info(refusal, cx);
            return;
        }
        let reply_to = view.reply_to;
        // Files and what it answers stay for the message a command was typed before.
        if command.message_text().is_some()
            && let Some(view) = self.chats.get_mut(&key)
        {
            view.clear_mode();
        }
        self.set_composer_text(&key, "", window, cx);
        if let Some(content) = command.message_text() {
            let content = resolve(self, content);
            let draft = Draft {
                content,
                reply_to,
                attachments,
                poll: None,
            };
            if self.plugins_change_messages() {
                let text = draft.content.clone();
                let to = key.clone();
                self.change_message(
                    &key,
                    text,
                    move |this, content, window, cx| {
                        let refusal = {
                            let store = this.core.store();
                            store
                                .instance(&to.0)
                                .and_then(|s| s.message_refusal(&content))
                        };
                        let empty = content.trim().is_empty() && draft.attachments.is_empty();
                        // Nothing written is lost: it goes back into the box.
                        if let Some(refusal) = refusal {
                            this.info(refusal, cx);
                            this.give_back(&to, content, window, cx);
                        } else if !empty {
                            this.send_draft(&to, Draft { content, ..draft }, window, cx);
                        }
                    },
                    cx,
                );
            } else {
                self.send_draft(&key, draft, window, cx);
            }
            return;
        }
        self.run_slash_command(inst, channel, command, window, cx);
    }

    /// `/name` as a bot's command: true when it was one, even if what was typed after it is
    /// wrong (then it stays in the box).
    fn use_bot_command(
        &mut self,
        key: &ChannelKey,
        name: &str,
        args: &str,
        typed: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let asked = {
            let store = self.core.store();
            let Some(s) = store.instance(&key.0) else {
                return false;
            };
            match bots::find_command(s, key.1, name) {
                Ok(None) => return false,
                Ok(Some((bot, command))) => bots::options_for(s, key.1, command, args)
                    .map(|options| (bot.user.id, command.name.clone(), options)),
                Err(err) => Err(err),
            }
        };
        let (bot, name, options) = match asked {
            Ok(asked) => asked,
            Err(why) => {
                self.info(why, cx);
                return true;
            }
        };
        self.set_composer_text(key, "", window, cx);
        let (core, to, line) = (self.core.clone(), key.clone(), typed.trim().to_owned());
        let sent = line.clone();
        self.run(
            cx,
            async move {
                core.use_command(&to.0, to.1, bot, &name, options, &sent)
                    .await
                    .map_err(|err| (to, err))
            },
            move |this, result, window, cx| {
                if let Err((to, err)) = result {
                    this.bot_error(&to.0, &err, cx);
                    this.give_back(&to, line, window, cx);
                }
            },
        );
        true
    }

    fn send_draft(
        &mut self,
        key: &ChannelKey,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = self.core.send_message(&key.0, key.1, draft) {
            self.error(err.to_string(), cx);
        }
        self.sync_rows(key);
        // Sending glides to the newest message.
        if let Some(view) = self.chats.get(key) {
            crate::smooth_scroll::glide_to_end(view.list.clone(), window, cx);
        }
    }

    pub(super) fn run_slash_command(
        &mut self,
        inst: InstanceId,
        channel: Id,
        command: SlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let space = self
            .core
            .store()
            .instance(&inst)
            .and_then(|s| s.space_of(channel));
        match command {
            SlashCommand::Send(_) | SlashCommand::Me(_) => {}
            SlashCommand::Join(name) => {
                let found = self
                    .core
                    .store()
                    .instance(&inst)
                    .and_then(|s| view::find_voice_channel(s, Some(channel), &name));
                match found {
                    Some(room) => self.join_voice(inst, room, cx),
                    None => self.error(format!("No voice channel {name:?} here"), cx),
                }
            }
            SlashCommand::Leave => self.leave_voice(cx),
            SlashCommand::Mute => self.toggle_mute(cx),
            SlashCommand::Deafen => self.toggle_deafen(cx),
            SlashCommand::Status(status) => {
                self.core.set_presence(status);
                self.info(format!("Status: {status:?}"), cx);
            }
            SlashCommand::Nick(nick) => {
                let Some(space) = space else {
                    self.error("Nicknames are per server; open a server channel.", cx);
                    return;
                };
                let core = self.core.clone();
                self.run_status(cx, async move {
                    let req = hermes_client_core::proto::api::UpdateMemberRequest {
                        nickname: Some(nick),
                        role_ids: None,
                    };
                    let rest = core.rest(&inst)?;
                    rest.update_member(space, None, &req).await?;
                    Ok("Nickname changed".to_owned())
                });
            }
            SlashCommand::Dm(name) => {
                let wanted = name.trim().trim_start_matches('@').to_lowercase();
                let user = self.core.store().instance(&inst).and_then(|s| {
                    let me = s.me_id();
                    s.users
                        .values()
                        .filter(|u| Some(u.id) != me)
                        .find(|u| u.username == wanted)
                        .or_else(|| {
                            s.users
                                .values()
                                .filter(|u| Some(u.id) != me)
                                .find(|u| u.name().to_lowercase() == wanted)
                        })
                        .map(|u| u.id)
                });
                match user {
                    Some(user) => self.message_user(inst, user, window, cx),
                    None => self.error(format!("No user {name:?} known here"), cx),
                }
            }
            SlashCommand::Invite => match space {
                Some(space) => {
                    self.run_action(Target::Space(inst, space), Action::InvitePeople, window, cx);
                }
                None => self.error("Invites are for servers; open a server channel.", cx),
            },
        }
    }

    // ---- files --------------------------------------------------------------------------------
}
