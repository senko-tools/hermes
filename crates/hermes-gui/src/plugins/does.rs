//! What plugins do: commands, changing messages on their way out, menu entries, and what they
//! ask Hermes for.

use super::*;
use hermes_client_core::Draft;
use hermes_client_core::commands::COMMANDS;
use hermes_client_core::plugin_net;
use hermes_client_core::proto::e2ee::MessageLock;
use hermes_client_core::proto::models::Message;

/// How long one plugin may hold a message back.
const SEND_WAIT: Duration = Duration::from_millis(250);

fn short(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect()
}

/// The addresses in a text.
fn links(text: &str) -> HashSet<&str> {
    text.split(|c: char| c.is_whitespace() || "<>()[]\"'`".contains(c))
        .filter(|word| word.contains("://") || word.starts_with("www."))
        .collect()
}

/// An address in its parts: up to the `?`, what follows it, and what follows the `#`.
fn parts(link: &str) -> (&str, HashSet<&str>, &str) {
    let (link, mark) = link.split_once('#').unwrap_or((link, ""));
    let (base, query) = link.split_once('?').unwrap_or((link, ""));
    let query = query.split('&').filter(|p| !p.is_empty()).collect();
    (base, query, mark)
}

/// `changed` has an address that `text` does not: it could carry something out. One that only
/// lost some of what follows its `?` is no new one.
fn adds_link(text: &str, changed: &str) -> bool {
    let before: Vec<_> = links(text).into_iter().map(parts).collect();
    links(changed)
        .into_iter()
        .map(parts)
        .any(|(base, query, mark)| {
            !before.iter().any(|(b, q, m)| {
                *b == base && query.is_subset(q) && (mark.is_empty() || *m == mark)
            })
        })
}

/// What the plugins made of a message.
pub(crate) enum Changed {
    Text(String),
    /// This one added a link.
    Link(String, String),
}

impl Shell {
    /// One message of a plugin. What it was not allowed is dropped, and said in its log.
    pub(super) fn plugin_said(
        &mut self,
        id: &str,
        message: FromPlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(needed) = message.needs()
            && !self.plugin_may(id, needed)
        {
            let refused = format!(
                "refused: \"{}\" is not one of its permissions",
                needed.name()
            );
            self.plugin_log(id, refused.clone());
            // These wait for an answer.
            if let FromPlugin::Send { request, .. } | FromPlugin::Fetch { request, .. } = message
                && let Some(live) = self.plugins.live.get(id)
            {
                live.running.reply(request, Err(refused));
            }
            return;
        }
        let Some(live) = self.plugins.live.get_mut(id) else {
            return;
        };
        let recently = live.used.is_some_and(|at| at.elapsed() < USED);
        let minute = Duration::from_secs(60);
        match message {
            FromPlugin::Ready => {
                live.ready = true;
                self.reload_plugin_theme(cx);
            }
            // Bots run in hermes-bot, never here.
            FromPlugin::Bot { .. } => {}
            FromPlugin::Pong | FromPlugin::Done { .. } => {}
            FromPlugin::Failed { error } => {
                let ready = live.ready;
                self.plugin_log(id, error.clone());
                if ready {
                    self.plugin_failed(id, cx);
                } else {
                    self.stop_plugin(id, cx);
                }
                self.plugins.trouble.insert(id.to_owned(), error);
            }
            FromPlugin::Log { text } => self.plugin_log(id, text),
            FromPlugin::Notify { text } => {
                if live.notices.take(6, minute) {
                    let name = self.plugin_name(id);
                    self.info(format!("{name}: {}", short(&text, 300)), cx);
                } else {
                    self.plugin_log(id, format!("too many notices: {text}"));
                }
            }
            FromPlugin::Store { data } => {
                // Written a little later, once for many changes.
                if live.unsaved.replace(data).is_none() {
                    let id = id.to_owned();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        let _ = this.update(cx, |this, _| {
                            let data = this
                                .plugins
                                .live
                                .get_mut(&id)
                                .and_then(|l| l.unsaved.take());
                            if let Some(data) = data
                                && let Err(err) = this.plugins.grants.store(&id, &data)
                            {
                                this.plugin_log(&id, err);
                            }
                        });
                    })
                    .detach();
                }
            }
            FromPlugin::Command {
                name,
                description,
                shortcut,
            } => {
                let fine = !name.is_empty()
                    && name.len() <= 32
                    && name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)
                    });
                if !fine || live.commands.len() >= 50 {
                    self.plugin_log(id, format!("the command {name:?} was not added: a name is up to 32 small letters, digits, - and _"));
                    return;
                }
                // A plain key would take it away from typing.
                let combo = Combo::parse(&shortcut).filter(|c| c.ctrl || c.alt);
                live.commands.retain(|c| c.name != name);
                live.commands.push(PluginCommand {
                    description: short(&description, 100),
                    shortcut: combo.clone(),
                    name: name.clone(),
                });
                if combo.is_none() && !shortcut.is_empty() {
                    self.plugin_log(
                        id,
                        format!("{shortcut:?} is not a shortcut with Ctrl or Alt"),
                    );
                }
                if COMMANDS.iter().any(|(own, _)| *own == name) {
                    self.plugin_log(id, format!("/{name} is a command of Hermes, which wins"));
                }
            }
            FromPlugin::OnSend => live.on_send = true,
            FromPlugin::MenuEntry { id: entry, label } => {
                live.menus.retain(|(e, _)| *e != entry);
                if live.menus.len() < 10 {
                    live.menus.push((entry, short(&label, 40)));
                }
            }
            FromPlugin::OnMessage => {
                live.on_message = true;
                self.plugins_changed(cx);
            }
            FromPlugin::Panel {
                id: panel,
                title,
                content,
            } => {
                if content.as_ref().is_some_and(|c| !c.fits()) {
                    self.plugin_log(id, "its panel has too many parts".into());
                    return;
                }
                let state = PanelState {
                    title: short(&title, 60),
                    content,
                };
                match live.panels.iter().position(|(p, _)| *p == panel) {
                    Some(n) => live.panels[n].1 = state,
                    None if live.panels.len() < 10 => live.panels.push((panel, state)),
                    None => {}
                }
                self.panel_inputs(window, cx);
            }
            FromPlugin::Clipboard { text } => {
                if recently && text.len() <= 100_000 {
                    let name = self.plugin_name(id);
                    self.copy(text, &format!("Text from {name}"), cx);
                } else {
                    self.plugin_log(
                        id,
                        "the clipboard is open to it only after you used it".into(),
                    );
                }
            }
            FromPlugin::Open { url } => {
                let web = url.starts_with("https://") || url.starts_with("http://");
                if !recently || !web {
                    self.plugin_log(id, "it opens websites, and only after you used it".into());
                } else if let Err(err) = crate::open::url(&url) {
                    self.error(format!("could not open the browser: {err}"), cx);
                }
            }
            FromPlugin::Send {
                request,
                chat,
                text,
            } => {
                let picked = self
                    .plugins
                    .grants
                    .get(id)
                    .is_some_and(|g| g.chats.contains(&chat));
                let result = if !picked {
                    Err("that chat was not picked for it".to_owned())
                } else if !live.sent.take(10, minute) {
                    Err("it sends at most 10 messages a minute".to_owned())
                } else if let Some((inst, channel)) = chat_of(&chat) {
                    self.plugin_sends(&inst, channel, text)
                } else {
                    Err("there is no such chat".to_owned())
                };
                if let Some(live) = self.plugins.live.get(id) {
                    live.running
                        .reply(request, result.map(|()| Value::Bool(true)));
                }
            }
            FromPlugin::Fetch {
                request,
                url,
                method,
                headers,
                body,
            } => {
                if !live.fetched.take(60, minute) {
                    live.running
                        .reply(request, Err("it asks at most 60 times a minute".into()));
                    return;
                }
                let sites = self
                    .plugins
                    .grants
                    .get(id)
                    .map(|g| g.sites.clone())
                    .unwrap_or_default();
                let call = plugin_net::Request {
                    url,
                    method,
                    headers,
                    body,
                };
                let (id, serial) = (id.to_owned(), live.serial);
                self.run(
                    cx,
                    async move { plugin_net::fetch(call, sites).await },
                    move |this, answer, _, _| {
                        if let Some(live) = this.plugins.live.get(&id)
                            && live.serial == serial
                        {
                            live.running.reply(
                                request,
                                answer.map(|a| {
                                    json!({
                                        "status": a.status,
                                        "ok": (200..300).contains(&a.status),
                                        "type": a.content_type,
                                        "body": a.body,
                                    })
                                }),
                            );
                        }
                    },
                );
            }
        }
    }

    /// Themes come and go with the plugins that bring them.
    fn reload_plugin_theme(&mut self, cx: &mut Context<Self>) {
        if self.plugin_theme_dirs().iter().any(|d| d.is_dir()) {
            self.reload_theme(cx);
        }
    }

    fn plugin_sends(&mut self, inst: &InstanceId, channel: Id, text: String) -> Result<(), String> {
        if text.trim().is_empty() {
            return Err("a message needs a text".into());
        }
        let refusal = self
            .core
            .store()
            .instance(inst)
            .and_then(|s| s.message_refusal(&text));
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        let draft = Draft {
            content: text,
            reply_to: None,
            attachments: Vec::new(),
            poll: None,
        };
        self.core
            .send_message(inst, channel, draft)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Calls a plugin because of something its person did, and shows what goes wrong.
    fn use_plugin(
        &mut self,
        id: &str,
        what: &str,
        data: Value,
        then: impl FnOnce(&mut Shell, Value, &mut Window, &mut Context<Shell>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.plugins.live.get_mut(id) else {
            return;
        };
        live.used = Some(Instant::now());
        let answer = live.running.call(what, data, 50);
        let id = id.to_owned();
        self.run(cx, answer, move |this, answer, window, cx| match answer {
            Ok(value) => then(this, value, window, cx),
            Err(err) => {
                this.plugin_log(&id, err.clone());
                let name = this.plugin_name(&id);
                this.error(format!("{name}: {}", short(&err, 300)), cx);
            }
        });
    }

    /// Every command of a plugin, with the plugin's id.
    pub(crate) fn plugin_commands(&self) -> Vec<(String, PluginCommand)> {
        let mut out: Vec<(String, PluginCommand)> = self
            .plugins
            .live
            .iter()
            .flat_map(|(id, live)| live.commands.iter().map(|c| (id.clone(), c.clone())))
            .collect();
        out.sort_by(|a, b| (&a.1.name, &a.0).cmp(&(&b.1.name, &b.0)));
        out
    }

    /// Runs `/name args` if a plugin has it. What it gives back goes into the message box.
    pub(crate) fn run_plugin_command(
        &mut self,
        plugin: Option<&str>,
        name: &str,
        args: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let found = self
            .plugin_commands()
            .into_iter()
            .find(|(id, c)| c.name == name && plugin.is_none_or(|p| p == id));
        let Some((id, _)) = found else {
            return false;
        };
        let here = self.active_chat();
        let chat = here
            .as_ref()
            .map(|(inst, channel)| chat_name(inst, *channel))
            .filter(|c| {
                self.plugins
                    .grants
                    .get(&id)
                    .is_some_and(|g| g.chats.contains(c))
            });
        let data = json!({"name": name, "args": args, "chat": chat});
        self.use_plugin(
            &id,
            "command",
            data,
            move |this, value, window, cx| {
                if let (Value::String(text), Some(key)) = (value, here)
                    && !text.is_empty()
                {
                    this.insert_text(&key, &text, window, cx);
                }
            },
            cx,
        );
        true
    }

    /// The command with this shortcut, run; Hermes' own keys come first.
    pub(crate) fn plugin_key(
        &mut self,
        keystroke: &gpui_kit::Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.plugins.live.is_empty() {
            return false;
        }
        let found = self
            .plugin_commands()
            .into_iter()
            .find(|(_, c)| c.shortcut.as_ref().is_some_and(|s| s.matches(keystroke)));
        found.is_some_and(|(id, c)| self.run_plugin_command(Some(&id), &c.name, "", cx))
    }

    /// Entries for the menu of messages: plugin, entry and label.
    pub(crate) fn plugin_menu(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = self
            .plugins
            .live
            .iter()
            .flat_map(|(id, live)| {
                live.menus
                    .iter()
                    .map(|(entry, label)| (id.clone(), entry.clone(), label.clone()))
            })
            .collect();
        out.sort_by(|a, b| (&a.2, &a.0).cmp(&(&b.2, &b.0)));
        out
    }

    pub(crate) fn run_plugin_menu(
        &mut self,
        id: &str,
        entry: &str,
        (inst, channel, message): (InstanceId, Id, Id),
        cx: &mut Context<Self>,
    ) {
        let selected = self
            .plugin_may(id, Permission::MessagesSelected)
            .then(|| {
                let store = self.core.store();
                let s = store.instance(&inst)?;
                let m = s.window(channel)?.get(message)?;
                (m.lock != MessageLock::NotForThisDevice).then(|| {
                    json!({
                        "text": m.content,
                        "author": s.author_name(s.space_of(channel), m),
                    })
                })
            })
            .flatten();
        let data = json!({"id": entry, "message": selected});
        self.use_plugin(id, "menu", data, |_, _, _, _| {}, cx);
    }

    pub(super) fn plugin_action(
        &mut self,
        id: &str,
        panel: &str,
        part: &str,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        let data = json!({"panel": panel, "id": part, "value": value});
        self.use_plugin(id, "action", data, |_, _, _, _| {}, cx);
    }

    /// A new message in a chat that was picked for a plugin.
    pub(crate) fn plugins_hear(
        &mut self,
        inst: &InstanceId,
        message: &Message,
        cx: &mut Context<Self>,
    ) {
        if message.lock == MessageLock::NotForThisDevice {
            return;
        }
        let chat = chat_name(inst, message.channel_id);
        let (author, mine) = {
            let store = self.core.store();
            let Some(s) = store.instance(inst) else {
                return;
            };
            (
                s.author_name(s.space_of(message.channel_id), message),
                s.me_id() == Some(message.author.id),
            )
        };
        let data = json!({"chat": chat, "text": message.content, "author": author, "mine": mine});
        let mut told = Vec::new();
        for (id, live) in &self.plugins.live {
            if live.on_message
                && self.plugin_may(id, Permission::MessagesRead)
                && self
                    .plugins
                    .grants
                    .get(id)
                    .is_some_and(|g| g.chats.contains(&chat))
            {
                told.push((id.clone(), live.running.call("message", data.clone(), 50)));
            }
        }
        for (id, answer) in told {
            self.log_errors(id, answer, cx);
        }
    }

    /// Nobody waits for this answer, but the plugin's author wants to know what went wrong.
    pub(super) fn log_errors(
        &self,
        id: String,
        answer: impl Future<Output = Result<Value, String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.run(cx, answer, move |this, answer, _, _| {
            if let Err(err) = answer {
                this.plugin_log(&id, err);
            }
        });
    }

    /// Whether a plugin wants to see messages before they are sent.
    pub(crate) fn plugins_change_messages(&self) -> bool {
        self.plugins
            .live
            .iter()
            .any(|(id, l)| l.on_send && self.plugin_may(id, Permission::ComposerTransform))
    }

    /// Puts a message that did not go out back into its box, before what was typed meanwhile.
    pub(crate) fn give_back(
        &mut self,
        key: &ChannelKey,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let typed = self
            .chats
            .get(key)
            .map(|view| view.input.read(cx).value().to_string())
            .unwrap_or_default();
        let text = match typed.is_empty() {
            true => text,
            false => format!("{text}\n{typed}"),
        };
        self.set_composer_text(key, &text, window, cx);
    }

    /// Lets the plugins change `text`, one after the other, then calls `then` with the result.
    /// One that fails or takes too long is left out: the message goes on without it.
    pub(crate) fn change_message(
        &mut self,
        key: &ChannelKey,
        text: String,
        then: impl FnOnce(&mut Shell, String, &mut Window, &mut Context<Shell>) + 'static,
        cx: &mut Context<Self>,
    ) {
        // Looked at already: it goes as it is.
        let seen = self
            .plugins
            .passed
            .take()
            .is_some_and(|(k, t)| k == *key && t == text);
        let mut ids: Vec<&String> = self
            .plugins
            .live
            .iter()
            .filter(|(id, l)| {
                !seen && l.on_send && self.plugin_may(id, Permission::ComposerTransform)
            })
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        // Each call waits for the one before, which only the last future knows the text of: so
        // the callers are taken along.
        let callers: Vec<(String, String, run::Caller)> = ids
            .into_iter()
            .map(|id| {
                (
                    id.clone(),
                    self.plugin_name(id),
                    self.plugins.live[id].running.caller(),
                )
            })
            .collect();
        let order = self.plugins.order.clone();
        let key = key.clone();
        let work = async move {
            let _turn = order.lock_owned().await;
            let mut now = text;
            let mut failed = Vec::new();
            for (id, name, caller) in callers {
                let answer =
                    caller.call("send", json!({"text": now}), SEND_WAIT.as_millis() as u64);
                match tokio::time::timeout(SEND_WAIT + SEND_WAIT / 2, answer).await {
                    Ok(Ok(value)) => {
                        if let Some(changed) = value["text"].as_str() {
                            if adds_link(&now, changed) {
                                return (Changed::Link(name, changed.to_owned()), failed);
                            }
                            now = changed.to_owned();
                        }
                    }
                    Ok(Err(err)) => failed.push((id, err)),
                    Err(_) => failed.push((id, "it took too long to change a message".into())),
                }
            }
            (Changed::Text(now), failed)
        };
        self.run(cx, work, move |this, (changed, failed), window, cx| {
            for (id, err) in failed {
                this.plugin_log(&id, err.clone());
                let name = this.plugin_name(&id);
                if !this.plugin_failed(&id, cx) {
                    this.warn(format!("Sent without {name}: {}", short(&err, 200)), cx);
                }
            }
            match changed {
                Changed::Text(text) => then(this, text, window, cx),
                Changed::Link(name, text) => {
                    this.warn(
                        format!("{name} added a link. Look at it, then send again."),
                        cx,
                    );
                    this.plugins.passed = Some((key.clone(), text.clone()));
                    this.give_back(&key, text, window, cx);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_added_link_is_noticed() {
        assert!(!adds_link(
            "see https://a.example/x",
            "SEE https://a.example/x !"
        ));
        for changed in [
            "hi https://evil.example/?q=hi",
            "hi [x](https://evil.example)",
            "hi <https://evil.example>",
            "hi www.evil.example/hi",
            "hi hermes://evil.example/invite/a",
        ] {
            assert!(adds_link("hi", changed), "{changed}");
        }
        let long = "see https://a.example/x?id=3&utm_source=y#top";
        assert!(!adds_link(long, "see https://a.example/x?id=3#top"));
        assert!(!adds_link(long, "see https://a.example/x"));
        assert!(adds_link(long, "see https://a.example/x?id=4#top"));
        assert!(adds_link(long, "see https://a.example/x?id=3#secret"));
        assert!(adds_link(long, "see https://a.example/secret"));
        assert!(adds_link("https://a.example", "https://a.example?secret"));
    }
}
