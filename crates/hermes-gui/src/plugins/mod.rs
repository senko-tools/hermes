//! Plugins in the app: which are there, which run, and what they may do. Everything a plugin
//! asks for passes [`Shell::plugin_said`], which checks it against what was allowed; the
//! plugin's own process ([`hermes_plugins`]) has no other way out.

mod consent;
mod does;
mod panel;
mod tab;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::InputState;
use gpui_kit::{AppContext as _, Context, Entity, Subscription, Window};
use hermes_client_core::InstanceId;
use hermes_client_core::proto::id::Id;
use hermes_plugins::folder::{self, Found, Plugin};
use hermes_plugins::grants::Grants;
use hermes_plugins::manifest::Permission;
use hermes_plugins::protocol::{FromPlugin, Node};
use hermes_plugins::run::{self, Event, Running};
use serde_json::{Value, json};

use crate::keybinds::Combo;
use crate::shell::{ChannelKey, Shell};

pub use consent::DIALOG;
pub use panel::PANEL;

/// The folder beside `config.toml`.
pub const FOLDER: &str = "plugins";
/// Starts without any plugin, to get rid of one that makes trouble.
pub static SAFE_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A plugin that failed this often is turned off.
const MAX_FAILURES: u32 = 3;
const LOG_LINES: usize = 200;
/// How long after using a plugin it may open a link or use the clipboard.
const USED: Duration = Duration::from_secs(30);

/// A command a plugin added.
#[derive(Debug, Clone)]
pub struct PluginCommand {
    pub name: String,
    pub description: String,
    shortcut: Option<Combo>,
}

struct PanelState {
    title: String,
    content: Option<Node>,
}

/// At most so many in a while.
#[derive(Default)]
struct Rate(VecDeque<Instant>);

impl Rate {
    fn take(&mut self, most: usize, within: Duration) -> bool {
        while self.0.front().is_some_and(|at| at.elapsed() > within) {
            self.0.pop_front();
        }
        let free = self.0.len() < most;
        if free {
            self.0.push_back(Instant::now());
        }
        free
    }
}

/// A running plugin.
struct Live {
    running: Running,
    plugin: Plugin,
    /// Which start it is: news of an earlier one don't count.
    serial: u64,
    ready: bool,
    commands: Vec<PluginCommand>,
    menus: Vec<(String, String)>,
    on_send: bool,
    on_message: bool,
    panels: Vec<(String, PanelState)>,
    used: Option<Instant>,
    notices: Rate,
    sent: Rate,
    fetched: Rate,
    /// What it stored and is not on the disk yet.
    unsaved: Option<Value>,
}

/// The question before a plugin is turned on.
struct Asking {
    plugin: Plugin,
    /// It was on already and its files changed.
    changed: bool,
    since: Instant,
}

#[derive(Default)]
pub struct Plugins {
    /// The config folder.
    dir: Option<PathBuf>,
    grants: Grants,
    /// `grants` were read: not before anything asks for plugins.
    loaded: bool,
    found: Vec<Found>,
    live: HashMap<String, Live>,
    serial: u64,
    logs: HashMap<String, VecDeque<String>>,
    /// Why one does not run.
    trouble: HashMap<String, String>,
    failures: HashMap<String, u32>,
    asking: Option<Asking>,
    /// The panel shown: plugin and panel.
    panel: Option<(String, String)>,
    inputs: HashMap<String, (Entity<InputState>, Subscription)>,
    /// The plugin whose details the settings show.
    details: Option<String>,
    /// A message a plugin added a link to, shown before it goes out: it passes as it is.
    passed: Option<(ChannelKey, String)>,
    /// Messages leave in the order they were written, however long a plugin takes.
    order: Arc<tokio::sync::Mutex<()>>,
    watcher: Option<notify::RecommendedWatcher>,
}

/// How a chat is named to a plugin.
fn chat_name(inst: &InstanceId, channel: Id) -> String {
    format!("{inst} {channel}")
}

fn chat_of(name: &str) -> Option<(InstanceId, Id)> {
    let (inst, channel) = name.rsplit_once(' ')?;
    Some((inst.to_owned(), channel.parse().ok()?))
}

impl Shell {
    /// After the first frame; without a `plugins` folder it does nothing at all.
    pub fn start_plugins(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.core.paths().map(|p| p.dir.clone()) else {
            return;
        };
        self.plugins.dir = Some(dir.clone());
        if !dir.join(FOLDER).is_dir() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.find_plugins(cx);
            });
        })
        .detach();
    }

    /// Looks through the folder again and starts and stops what has to be.
    pub(crate) fn find_plugins(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.plugins.dir.clone() else {
            return;
        };
        if !self.plugins.loaded {
            self.plugins.grants = Grants::load(&dir);
            self.plugins.loaded = true;
        }
        self.watch_plugins(cx);
        let dir = dir.join(FOLDER);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { folder::find(&dir) })
                .await;
            let _ = this.update(cx, |this, cx| this.plugins_found(found, cx));
        })
        .detach();
    }

    fn plugins_found(&mut self, found: Vec<Found>, cx: &mut Context<Self>) {
        self.plugins.found = found;
        let there: Vec<Plugin> = self
            .plugins
            .found
            .iter()
            .filter_map(|f| f.plugin.clone().ok())
            .collect();
        let gone: Vec<String> = self
            .plugins
            .live
            .keys()
            .filter(|id| !there.iter().any(|p| p.manifest.id == **id))
            .cloned()
            .collect();
        for id in gone {
            self.stop_plugin(&id, cx);
        }
        for plugin in there {
            let id = plugin.manifest.id.clone();
            // While writing one, saving it is enough, unless it wants more than before.
            if self.config.general.developer_mode
                && self.plugins.grants.changed(&plugin)
                && self.plugins.grants.covers(&plugin.manifest)
            {
                self.save_grants(|g| g.allow(&plugin), cx);
                self.plugins.failures.remove(&id);
            }
            let same = self
                .plugins
                .live
                .get(&id)
                .is_some_and(|l| l.plugin.fingerprint == plugin.fingerprint);
            if same {
                continue;
            }
            self.stop_plugin(&id, cx);
            if self.plugins.grants.changed(&plugin) {
                self.plugins.trouble.insert(
                    id,
                    "Its files changed. Turn it on again to allow it.".into(),
                );
            } else if self.plugins.grants.may_run(&plugin) {
                self.start_plugin(plugin, cx);
            }
        }
        self.plugins_changed(cx);
    }

    /// While plugins are being written, saving a file starts them again.
    fn watch_plugins(&mut self, cx: &mut Context<Self>) {
        use notify::Watcher as _;
        if !self.config.general.developer_mode || self.plugins.watcher.is_some() {
            return;
        }
        let Some(dir) = self.plugins.dir.as_ref().map(|d| d.join(FOLDER)) else {
            return;
        };
        if !dir.is_dir() {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok_and(|e| !e.kind.is_access()) {
                let _ = tx.try_send(());
            }
        })
        .and_then(|mut w| {
            w.watch(&dir, notify::RecursiveMode::Recursive)?;
            Ok(w)
        });
        match watcher {
            Ok(watcher) => self.plugins.watcher = Some(watcher),
            Err(err) => {
                tracing::warn!("plugins are not reloaded on saving: {err}");
                return;
            }
        }
        cx.spawn(async move |this, cx| {
            while rx.recv().await.is_some() {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                while rx.try_recv().is_ok() {}
                if this.update(cx, |this, cx| this.find_plugins(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn start_plugin(&mut self, plugin: Plugin, cx: &mut Context<Self>) {
        let id = plugin.manifest.id.clone();
        if SAFE_MODE.load(std::sync::atomic::Ordering::Relaxed) {
            self.plugins
                .trouble
                .insert(id, "Hermes was started with --safe-mode.".into());
            return;
        }
        if plugin.manifest.program.is_some() {
            if !self.config.plugins.allow_unsafe {
                self.plugins.trouble.insert(
                    id,
                    "It is a program of its own, which config.toml does not allow \
                     ([plugins] allow_unsafe)."
                        .into(),
                );
                return;
            }
            // It runs from the disk, not from what was read: look once more.
            if folder::read(&plugin.dir).ok().map(|p| p.fingerprint)
                != Some(plugin.fingerprint.clone())
            {
                self.plugins
                    .trouble
                    .insert(id, "Its files are changing right now.".into());
                return;
            }
        }
        let started =
            std::env::current_exe().and_then(|exe| run::start(&plugin, &exe, &self.plugins.grants));
        let (running, mut events) = match started {
            Ok(started) => started,
            Err(err) => {
                tracing::warn!(%id, "a plugin could not be started: {err}");
                self.plugins
                    .trouble
                    .insert(id, format!("It could not be started: {err}"));
                return;
            }
        };
        tracing::info!(%id, version = %plugin.manifest.version, "plugin started");
        self.plugins.trouble.remove(&id);
        self.plugins.serial += 1;
        let serial = self.plugins.serial;
        self.plugins.live.insert(
            id.clone(),
            Live {
                running,
                plugin,
                serial,
                ready: false,
                commands: Vec::new(),
                menus: Vec::new(),
                on_send: false,
                on_message: false,
                panels: Vec::new(),
                used: None,
                notices: Rate::default(),
                sent: Rate::default(),
                fetched: Rate::default(),
                unsaved: None,
            },
        );
        let window = self.window;
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                let done = cx.update_window(window, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        let ours = this
                            .plugins
                            .live
                            .get(&id)
                            .is_some_and(|l| l.serial == serial);
                        if !ours {
                            return;
                        }
                        match event {
                            Event::Said(message) => this.plugin_said(&id, message, window, cx),
                            Event::Ended(why) => this.plugin_ended(&id, why, cx),
                        }
                        cx.notify();
                    })
                });
                if !matches!(done, Ok(Ok(()))) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Ends it and forgets what it added.
    fn stop_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(mut live) = self.plugins.live.remove(id) else {
            return;
        };
        if let Some(data) = live.unsaved.take()
            && let Err(err) = self.plugins.grants.store(id, &data)
        {
            self.plugin_log(id, err);
        }
        if self.plugins.panel.as_ref().is_some_and(|(p, _)| p == id) {
            self.plugins.panel = None;
            self.plugins.inputs.clear();
        }
        self.plugins_changed(cx);
    }

    /// It ended without being asked to.
    fn plugin_ended(&mut self, id: &str, why: Option<String>, cx: &mut Context<Self>) {
        let Some(live) = self.plugins.live.get(id) else {
            return;
        };
        let (plugin, ready) = (live.plugin.clone(), live.ready);
        self.stop_plugin(id, cx);
        let why = why.unwrap_or_else(|| "it ended by itself".into());
        self.plugin_log(id, format!("stopped: {why}"));
        self.plugins.trouble.entry(id.to_owned()).or_insert(why);
        // What fails while starting fails again.
        if self.plugin_failed(id, cx) || !ready {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, cx| {
                let id = &plugin.manifest.id;
                if !this.plugins.live.contains_key(id) && this.plugins.grants.may_run(&plugin) {
                    this.start_plugin(plugin, cx);
                }
            });
        })
        .detach();
    }

    /// Counts a failure; `true` if it was one too many and the plugin is off now.
    fn plugin_failed(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let failures = self.plugins.failures.entry(id.to_owned()).or_default();
        *failures += 1;
        if *failures < MAX_FAILURES {
            return false;
        }
        let name = self.plugin_name(id);
        self.stop_plugin(id, cx);
        self.save_grants(|g| g.change(id, |grant| grant.on = false), cx);
        self.warn(
            format!("The plugin {name} failed {MAX_FAILURES} times and is off now"),
            cx,
        );
        true
    }

    fn save_grants(
        &mut self,
        change: impl FnOnce(&mut Grants) -> std::io::Result<()>,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = change(&mut self.plugins.grants) {
            self.error(
                format!("what plugins are allowed could not be saved: {err}"),
                cx,
            );
        }
    }

    /// The name it gives itself, for notices.
    fn plugin_name(&self, id: &str) -> String {
        self.plugins
            .found
            .iter()
            .filter_map(|f| f.plugin.as_ref().ok())
            .find(|p| p.manifest.id == id)
            .map_or_else(|| id.to_owned(), |p| p.manifest.name.clone())
    }

    fn plugin_log(&mut self, id: &str, text: String) {
        tracing::debug!(%id, "plugin: {text}");
        let log = self.plugins.logs.entry(id.to_owned()).or_default();
        if log.len() >= LOG_LINES {
            log.pop_front();
        }
        log.push_back(text);
    }

    /// What runs or is allowed changed: the core hears which chats to report.
    fn plugins_changed(&mut self, cx: &mut Context<Self>) {
        let mut chats = HashSet::new();
        for (id, live) in &self.plugins.live {
            if live.on_message
                && let Some(grant) = self.plugins.grants.get(id)
            {
                chats.extend(grant.chats.iter().filter_map(|c| chat_of(c)));
            }
        }
        self.core.follow_chats(chats);
        cx.notify();
    }

    /// Its settings as they are now, told to the plugin.
    fn set_plugin_setting(&mut self, id: &str, key: &str, value: Value, cx: &mut Context<Self>) {
        let (id, key) = (id.to_owned(), key.to_owned());
        self.save_grants(
            |g| {
                g.change(&id, |grant| {
                    grant.settings.insert(key, value);
                })
            },
            cx,
        );
        if let Some(live) = self.plugins.live.get(&id) {
            let all = self.plugins.grants.settings(&live.plugin.manifest);
            let answer = live.running.call("settings", all, 50);
            self.log_errors(id, answer, cx);
        }
        cx.notify();
    }

    fn plugin_may(&self, id: &str, permission: Permission) -> bool {
        self.plugins
            .grants
            .get(id)
            .is_some_and(|g| g.on && g.permissions.contains(&permission))
    }

    /// The `themes` folders of the plugins that are on. A theme is only colours and sizes, so it
    /// needs no permission of its own.
    pub(crate) fn plugin_theme_dirs(&self) -> Vec<PathBuf> {
        self.plugins
            .live
            .values()
            .map(|l| l.plugin.dir.join(crate::theme::THEMES_DIR))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chats_have_a_name_and_come_back() {
        let id: Id = "42".parse().unwrap();
        let name = chat_name(&"me@chat.example.com".into(), id);
        assert_eq!(chat_of(&name), Some(("me@chat.example.com".into(), id)));
        assert_eq!(chat_of("nonsense"), None);
    }

    #[test]
    fn a_rate_lets_only_so_many_through() {
        let mut rate = Rate::default();
        let minute = Duration::from_secs(60);
        assert!(rate.take(2, minute) && rate.take(2, minute) && !rate.take(2, minute));
        assert!(rate.take(2, Duration::ZERO));
    }
}
