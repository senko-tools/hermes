//! The settings page of the plugins.

use super::*;
use crate::settings::{group, group_with, muted, page_body, setting_below, setting_fit};
use crate::theme::{self, px};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, div};
use hermes_client_core::view;
use hermes_plugins::manifest::{Kind, Setting};

const TEMPLATE: [(&str, &str); 3] = [
    (
        "metadata.json",
        include_str!("../../../hermes-plugins/template/metadata.json"),
    ),
    (
        "main.luau",
        include_str!("../../../hermes-plugins/template/main.luau"),
    ),
    (
        "types/hermes.d.luau",
        include_str!("../../../hermes-plugins/template/types/hermes.d.luau"),
    ),
];

impl Shell {
    fn plugins_folder(&self) -> Option<PathBuf> {
        Some(self.plugins.dir.as_ref()?.join(FOLDER))
    }

    fn open_plugins_folder(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.plugins_folder() else {
            return;
        };
        let opened = std::fs::create_dir_all(&dir).and_then(|()| crate::open::path(&dir));
        if let Err(err) = opened {
            self.error(format!("could not open {}: {err}", dir.display()), cx);
        }
    }

    /// A small plugin that works, to start from.
    fn new_plugin(&mut self, cx: &mut Context<Self>) {
        let Some(all) = self.plugins_folder() else {
            return;
        };
        let Some(n) = (1..100).find(|n| !all.join(format!("my-plugin-{n}")).exists()) else {
            return;
        };
        let dir = all.join(format!("my-plugin-{n}"));
        let written = TEMPLATE.iter().try_for_each(|(name, text)| {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, text.replace("my-plugin", &format!("my-plugin-{n}")))
        });
        match written.and_then(|()| crate::open::path(&dir)) {
            Ok(()) => self.success("A new plugin is in your plugins folder", cx),
            Err(err) => self.error(format!("could not write {}: {err}", dir.display()), cx),
        }
        self.find_plugins(cx);
    }

    fn switch_plugin(&mut self, plugin: Plugin, cx: &mut Context<Self>) {
        let id = plugin.manifest.id.clone();
        if self.plugins.grants.may_run(&plugin) {
            self.stop_plugin(&id, cx);
            self.plugins.trouble.remove(&id);
            self.save_grants(|g| g.change(&id, |grant| grant.on = false), cx);
            return;
        }
        // Allowed before, and nothing changed: no need to ask again.
        let same = self.plugins.grants.get(&id).is_some_and(|g| {
            g.fingerprint == plugin.fingerprint && self.plugins.grants.covers(&plugin.manifest)
        });
        if same {
            self.save_grants(|g| g.change(&id, |grant| grant.on = true), cx);
            self.plugins.failures.remove(&id);
            self.start_plugin(plugin, cx);
            self.plugins_changed(cx);
        } else {
            self.ask_plugin(plugin, cx);
        }
    }

    pub(crate) fn tab_plugins(&self, cx: &mut Context<Self>) -> AnyElement {
        let actions = div()
            .flex()
            .gap(px(8.))
            .child(
                crate::ui::Button::new("plugins-look", "Look again")
                    .on_click(|this, _, cx| this.find_plugins(cx))
                    .render(self, cx),
            )
            .child(
                crate::ui::Button::new("plugins-folder", "Open folder")
                    .on_click(|this, _, cx| this.open_plugins_folder(cx))
                    .render(self, cx),
            )
            .into_any_element();
        let mut rows: Vec<AnyElement> = self
            .plugins
            .found
            .iter()
            .map(|found| match &found.plugin {
                Ok(plugin) => self.plugin_row(plugin, cx),
                Err(why) => setting_fit(
                    &found.dir.file_name().unwrap_or_default().to_string_lossy(),
                    why,
                    muted("Can't be used"),
                ),
            })
            .collect();
        if rows.is_empty() {
            rows.push(
                div()
                    .p(px(12.))
                    .child(muted(
                        "None yet. Put a plugin's folder into the plugins folder, then look again.",
                    ))
                    .into_any_element(),
            );
        }
        let mut groups = vec![group_with("Your plugins", actions, rows)];
        let open = self.plugins.details.as_ref().and_then(|id| {
            self.plugins
                .found
                .iter()
                .filter_map(|f| f.plugin.as_ref().ok())
                .find(|p| p.manifest.id == *id)
        });
        if let Some(plugin) = open {
            groups.extend(self.plugin_details(plugin, cx));
        }
        groups.push(group(
            "Make your own",
            vec![
                setting_fit(
                    "New plugin",
                    "A small one that works, with everything explained.",
                    crate::ui::Button::new("plugin-new", "Create")
                        .on_click(|this, _, cx| this.new_plugin(cx))
                        .render(self, cx),
                ),
                setting_fit(
                    "Plugin guide",
                    "What plugins can do, with recipes.",
                    crate::ui::Button::new("plugin-guide", "Open")
                        .on_click(|this, _, cx| this.open_guide("plugins.md", cx))
                        .render(self, cx),
                ),
            ],
        ));
        page_body(
            "Plugins",
            Some(
                "Small additions other people make. Each is off until you allow what it can do, \
                 and never gets your password, keys or files.",
            ),
            groups,
        )
    }

    fn plugin_row(&self, plugin: &Plugin, cx: &mut Context<Self>) -> AnyElement {
        let manifest = &plugin.manifest;
        let on = self.plugins.grants.may_run(plugin);
        let hint = match self.plugins.trouble.get(&manifest.id) {
            Some(trouble) => trouble.clone(),
            None => manifest.description.clone(),
        };
        let shown = self.plugins.details.as_ref() == Some(&manifest.id);
        let id = manifest.id.clone();
        let copy = plugin.clone();
        setting_fit(
            &format!("{} {}", manifest.name, manifest.version),
            &hint,
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    crate::ui::Button::new(
                        format!("plugin-details-{id}"),
                        if shown { "Hide" } else { "Details" },
                    )
                    .on_click(move |this, _, cx| {
                        this.plugins.details = (!shown).then(|| id.clone());
                        cx.notify();
                    })
                    .render(self, cx),
                )
                .child(
                    crate::ui::switch(
                        self,
                        format!("plugin-on-{}", manifest.id),
                        on,
                        true,
                        move |this, _, cx| this.switch_plugin(copy.clone(), cx),
                        cx,
                    )
                    .aria_label(manifest.name.clone()),
                ),
        )
    }

    fn plugin_details(&self, plugin: &Plugin, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let manifest = &plugin.manifest;
        let id = &manifest.id;
        let mut groups = Vec::new();
        let mut about: Vec<AnyElement> = manifest
            .permissions
            .iter()
            .map(|(permission, ask)| {
                let what = match ask.sites.is_empty() {
                    true => permission.says().to_owned(),
                    false => format!("{}: {}", permission.says(), ask.sites.join(", ")),
                };
                setting_fit(&what, &ask.why, div())
            })
            .collect();
        for (plugin, panel, title) in self.plugin_panels() {
            if plugin == *id {
                about.push(setting_fit(
                    &title,
                    "A panel; Ctrl+K finds it too.",
                    crate::ui::Button::new(format!("plugin-panel-{panel}"), "Open")
                        .on_click(move |this, window, cx| {
                            this.open_plugin_panel(plugin.clone(), panel.clone(), window, cx);
                        })
                        .render(self, cx),
                ));
            }
        }
        let forget = id.clone();
        about.push(setting_fit(
            "Forget it",
            "Turns it off and deletes its settings and its own data. The folder stays.",
            crate::ui::Button::new("plugin-forget", "Forget")
                .danger()
                .on_click(move |this, _, cx| {
                    if let Some(live) = this.plugins.live.get_mut(&forget) {
                        live.unsaved = None;
                    }
                    this.stop_plugin(&forget, cx);
                    this.plugins.trouble.remove(&forget);
                    this.plugins.logs.remove(&forget);
                    this.save_grants(|g| g.forget(&forget), cx);
                })
                .render(self, cx),
        ));
        groups.push(group(&manifest.name, about));
        if manifest.permissions.keys().any(|p| p.needs_chats()) {
            groups.push(self.plugin_chats(id, cx));
        }
        if !manifest.settings.is_empty() {
            let values = self.plugins.grants.settings(manifest);
            let rows = manifest
                .settings
                .iter()
                .map(|s| self.plugin_setting(id, s, &values[&s.key], cx))
                .collect();
            groups.push(group(&format!("Settings of {}", manifest.name), rows));
        }
        if self.config.general.developer_mode
            && let Some(log) = self.plugins.logs.get(id)
        {
            let lines: Vec<String> = log.iter().rev().take(30).rev().cloned().collect();
            groups.push(group(
                "Log",
                vec![
                    div()
                        .p(px(12.))
                        .text_size(theme::secondary_size())
                        .font_family(theme::mono_font())
                        .children(lines.into_iter().map(|line| div().child(line)))
                        .into_any_element(),
                ],
            ));
        }
        groups
    }

    fn plugin_chats(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let pick = id.to_owned();
        let button = crate::ui::Button::new("plugin-pick", "Pick a chat")
            .on_click(move |this, window, cx| this.open_plugin_pick(pick.clone(), window, cx))
            .render(self, cx)
            .into_any_element();
        let picked = self.plugins.grants.get(id).map(|g| &g.chats);
        let mut rows: Vec<AnyElement> = picked
            .into_iter()
            .flatten()
            .map(|chat| {
                let name = chat_of(chat).and_then(|(inst, channel)| {
                    let store = self.core.store();
                    let s = store.instance(&inst)?;
                    s.channel(channel).map(|c| view::channel_title(s, c))
                });
                let (id, gone) = (id.to_owned(), chat.clone());
                setting_fit(
                    &name.unwrap_or_else(|| "A chat that is not here now".into()),
                    "",
                    crate::ui::Button::new(format!("plugin-unpick-{chat}"), "Remove")
                        .on_click(move |this, _, cx| {
                            this.save_grants(
                                |g| {
                                    g.change(&id, |grant| {
                                        grant.chats.remove(&gone);
                                    })
                                },
                                cx,
                            );
                            this.plugins_changed(cx);
                        })
                        .render(self, cx),
                )
            })
            .collect();
        if rows.is_empty() {
            rows.push(
                div()
                    .p(px(12.))
                    .child(muted("None: it can't read or send anything yet."))
                    .into_any_element(),
            );
        }
        group_with("Chats it works in", button, rows)
    }

    /// `chat` was picked for the plugin.
    pub(crate) fn plugin_picked(
        &mut self,
        id: &str,
        inst: &InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) {
        let chat = chat_name(inst, channel);
        self.save_grants(
            |g| {
                g.change(id, |grant| {
                    grant.chats.insert(chat);
                })
            },
            cx,
        );
        self.plugins_changed(cx);
    }

    fn plugin_setting(
        &self,
        id: &str,
        setting: &Setting,
        value: &Value,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (plugin, key) = (id.to_owned(), setting.key.clone());
        let element = format!("plugin-setting-{key}");
        match setting.kind {
            Kind::Switch => {
                let on = value.as_bool().unwrap_or_default();
                setting_fit(
                    &setting.label,
                    &setting.hint,
                    crate::ui::switch(
                        self,
                        element,
                        on,
                        true,
                        move |this, _, cx| {
                            this.set_plugin_setting(&plugin, &key, (!on).into(), cx);
                        },
                        cx,
                    )
                    .aria_label(setting.label.clone()),
                )
            }
            Kind::Choice => {
                let options = setting.options.clone();
                let chosen = options.iter().position(|o| value == o);
                let shown = options.iter().map(|o| (o.clone().into(), None)).collect();
                setting_below(
                    &setting.label,
                    &setting.hint,
                    crate::ui::radio_list(
                        self,
                        element,
                        shown,
                        chosen,
                        move |this, n, _, cx| {
                            this.set_plugin_setting(&plugin, &key, options[n].clone().into(), cx);
                        },
                        cx,
                    ),
                )
            }
            Kind::Text | Kind::Number => {
                let now = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                let hint = match (setting.hint.is_empty(), now.is_empty()) {
                    (true, true) => "Empty".to_owned(),
                    (true, false) => now,
                    (false, true) => setting.hint.clone(),
                    (false, false) => format!("{} Now: {now}", setting.hint),
                };
                let setting = setting.clone();
                let value = value.clone();
                setting_fit(
                    &setting.label.clone(),
                    &hint,
                    crate::ui::Button::new(element, "Change")
                        .on_click(move |this, window, cx| {
                            this.open_form_plugin_setting(
                                plugin.clone(),
                                setting.clone(),
                                &value,
                                window,
                                cx,
                            );
                        })
                        .render(self, cx),
                )
            }
        }
    }

    /// What was typed for a text or number setting.
    pub(crate) fn plugin_setting_typed(
        &mut self,
        id: &str,
        setting: &Setting,
        text: String,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let value = match setting.kind {
            Kind::Number => text
                .replace(',', ".")
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| match n.fract() == 0. && n.abs() < 1e15 {
                    true => Value::from(n as i64),
                    false => Value::from(n),
                })
                .ok_or("Please enter a number.")?,
            _ => Value::String(text),
        };
        if !setting.takes(&value) {
            return Err("That is too long.".into());
        }
        self.set_plugin_setting(id, &setting.key, value, cx);
        Ok(())
    }
}
