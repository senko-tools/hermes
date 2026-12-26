//! The command bar (PLAN.md section 15.1, Ctrl+K): fuzzy search over channels, DMs, users and
//! actions.

use crate::ui::Named as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnimationExt as _, AnyElement, Context, Entity, Subscription, Window, deferred, div,
};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::ChannelKind;
use hermes_client_core::proto::permissions::Permissions;
use hermes_client_core::{InstanceId, Store, view};

use crate::keybinds::{ACTIONS, KeyAction, Keybinds};
use crate::menu_entries::{Action as M, Target};
use crate::results::Key;
use crate::shell::Shell;
use crate::space_settings::Tab as SpaceTab;
use crate::theme::{self, px};
use crate::ui::HoverFill as _;

const MAX_SHOWN: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Open(InstanceId, Id),
    /// Open (or start) the DM with a user.
    MessageUser(InstanceId, Id),
    KeyAction(KeyAction),
    Theme(String),
    AddInstance,
    JoinVoice(InstanceId, Id),
    LeaveVoice,
    SpaceSettings(InstanceId, Id),
    Results(Key),
    /// A menu action (create space, create channel, edit profile, …).
    Menu(Target, M),
    /// A command of a plugin: plugin and command.
    Plugin(String, String),
    /// A panel of a plugin: plugin and panel.
    PluginPanel(String, String),
}

/// The group an entry is listed under, in the order the groups come with nothing typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Channels,
    DirectMessages,
    People,
    Servers,
    Actions,
    Plugins,
    Themes,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Channels => "Channels",
            Section::DirectMessages => "Direct messages",
            Section::People => "People",
            Section::Servers => "Servers",
            Section::Actions => "Actions",
            Section::Plugins => "Plugins",
            Section::Themes => "Themes",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub label: String,
    /// Shown dimmed on the right: the space or instance, or the key combo.
    pub detail: String,
    pub command: Command,
    pub section: Section,
}

/// What the bar was opened to pick a chat for.
#[derive(Debug, Clone)]
enum Picking {
    /// A chat a plugin may work in.
    Plugin(String),
}

pub struct CommandBar {
    input: Entity<InputState>,
    entries: Vec<Entry>,
    /// Indexes into `entries` matching the input, by section (the best match's first), best
    /// first within each.
    shown: Vec<usize>,
    pub selected: usize,
    /// The list's scroll, kept on the selected row.
    scroll: gpui_kit::ScrollHandle,
    picking: Option<Picking>,
    _events: Subscription,
}

impl CommandBar {
    fn filter(&mut self, query: &str) {
        let mut scored: Vec<(i32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| score(query, &e.label).map(|s| (s, i)))
            .collect();
        // Best score first; ties keep the entry order.
        scored.sort_by_key(|(s, i)| (std::cmp::Reverse(*s), *i));
        scored.truncate(MAX_SHOWN);
        self.shown = grouped(&self.entries, scored, query.trim().is_empty());
        self.selected = 0;
        self.scroll.scroll_to_item(0);
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.shown.is_empty() {
            return;
        }
        let len = self.shown.len() as i32;
        self.selected = (self.selected as i32 + delta).rem_euclid(len) as usize;
        self.scroll.scroll_to_item(self.child_index(self.selected));
    }

    /// Where the `n`th shown entry is among the list's children, section headers included.
    fn child_index(&self, n: usize) -> usize {
        let mut headers = 0;
        let mut last = None;
        for index in &self.shown[..=n.min(self.shown.len().saturating_sub(1))] {
            let section = self.entries[*index].section;
            if last != Some(section) {
                headers += 1;
                last = Some(section);
            }
        }
        // The first header is worth scrolling to: it says what the first row is.
        if n == 0 { 0 } else { n + headers }
    }

    /// The command of the `n`th shown entry.
    fn command(&self, n: usize) -> Option<Command> {
        self.shown.get(n).map(|i| self.entries[*i].command.clone())
    }
}

/// `scored` (best first) put into sections. With nothing typed the sections keep their own
/// order; otherwise the section of the best match comes first, so Enter still takes it.
fn grouped(entries: &[Entry], scored: Vec<(i32, usize)>, fixed: bool) -> Vec<usize> {
    let mut order: Vec<Section> = Vec::new();
    for (_, i) in &scored {
        let section = entries[*i].section;
        if !order.contains(&section) {
            order.push(section);
        }
    }
    if fixed {
        order.sort();
    }
    let rank = |section: Section| order.iter().position(|s| *s == section).unwrap_or(0);
    let mut shown: Vec<(usize, usize, usize)> = scored
        .into_iter()
        .enumerate()
        .map(|(n, (_, i))| (rank(entries[i].section), n, i))
        .collect();
    shown.sort();
    shown.into_iter().map(|(.., i)| i).collect()
}

/// The entries that `query` finds, best first; all of them for an empty one.
pub fn matching<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let mut found: Vec<(i32, &Entry)> = (entries.iter())
        .filter_map(|e| score(query, &e.label).map(|s| (s, e)))
        .collect();
    found.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    found.into_iter().map(|(_, e)| e).collect()
}

/// Where a message of `inst` can be forwarded: its text channels and DMs I may write in.
pub fn forward_entries(store: &Store, inst: &InstanceId) -> Vec<Entry> {
    let Some(s) = store.instance(inst) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (space_id, space) in &s.spaces {
        for c in view::channel_tree(s, *space_id) {
            if c.kind == ChannelKind::Text && view::can(s, c.id, Permissions::SEND_MESSAGES) {
                out.push(Entry {
                    label: format!("#{}", c.name),
                    detail: space.space.name.clone(),
                    command: Command::Open(inst.clone(), c.id),
                    section: Section::Channels,
                });
            }
        }
    }
    for dm in view::dm_list(s) {
        out.push(Entry {
            label: dm.name,
            detail: "Direct message".into(),
            command: Command::Open(inst.clone(), dm.id),
            section: Section::DirectMessages,
        });
    }
    out
}

impl Shell {
    pub fn open_command_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut entries = {
            let store = self.core.store();
            let instances: Vec<(InstanceId, String)> = self
                .core
                .instance_ids()
                .into_iter()
                .map(|i| {
                    let label = if self.several_accounts() {
                        self.core.account_label(&i)
                    } else {
                        i.clone()
                    };
                    (i, label)
                })
                .collect();
            entries(&store, &instances, &self.themes, &self.config.keys)
        };
        for (plugin, command) in self.plugin_commands() {
            entries.push(Entry {
                label: match command.description.is_empty() {
                    true => command.name.clone(),
                    false => command.description,
                },
                detail: format!("/{}", command.name),
                command: Command::Plugin(plugin, command.name),
                section: Section::Plugins,
            });
        }
        for (plugin, panel, title) in self.plugin_panels() {
            entries.push(Entry {
                label: title,
                detail: "Panel".into(),
                command: Command::PluginPanel(plugin, panel),
                section: Section::Plugins,
            });
        }
        self.show_command_bar(
            entries,
            "Jump to a channel, a person or an action…",
            None,
            window,
            cx,
        );
    }

    /// The command bar listing the chats a plugin may work in.
    pub(crate) fn open_plugin_pick(
        &mut self,
        plugin: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = {
            let store = self.core.store();
            self.core
                .instance_ids()
                .iter()
                .flat_map(|inst| forward_entries(&store, inst))
                .collect()
        };
        self.show_command_bar(
            entries,
            "Pick a chat for the plugin…",
            Some(Picking::Plugin(plugin)),
            window,
            cx,
        );
    }

    fn show_command_bar(
        &mut self,
        entries: Vec<Entry>,
        placeholder: &'static str,
        picking: Option<Picking>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    if let Some(bar) = &mut this.command_bar {
                        bar.filter(&query);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let chosen = this.command_bar.as_ref().map_or(0, |bar| bar.selected);
                    this.run_command_bar(chosen, window, cx);
                }
                _ => {}
            },
        );
        input.update(cx, |input, cx| input.focus(window, cx));
        let mut bar = CommandBar {
            input,
            entries,
            shown: Vec::new(),
            selected: 0,
            scroll: gpui_kit::ScrollHandle::new(),
            picking,
            _events: events,
        };
        bar.filter("");
        self.cancel_closing("command-bar");
        self.command_bar = Some(bar);
        cx.notify();
    }

    pub fn run_command_bar(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        let command = self.command_bar.as_ref().and_then(|bar| bar.command(n));
        let picking = self
            .command_bar
            .as_ref()
            .and_then(|bar| bar.picking.clone());
        self.close_later("command-bar", |s| s.command_bar = None, cx);
        if let (Some(picking), Some(Command::Open(at, to))) = (picking, &command) {
            match picking {
                Picking::Plugin(plugin) => self.plugin_picked(&plugin, at, *to, cx),
            }
            cx.notify();
            return;
        }
        match command {
            Some(Command::Open(inst, channel)) => self.select(inst, channel, window, cx),
            Some(Command::MessageUser(inst, user)) => self.message_user(inst, user, window, cx),
            Some(Command::KeyAction(action)) => self.key_action(action, window, cx),
            Some(Command::Theme(name)) => {
                self.set_theme(name, cx);
            }
            Some(Command::AddInstance) => self.open_add_instance(String::new(), window, cx),
            Some(Command::JoinVoice(inst, channel)) => self.join_voice(inst, channel, cx),
            Some(Command::LeaveVoice) => self.leave_voice(cx),
            Some(Command::SpaceSettings(inst, space)) => {
                self.open_space_settings(inst, space, SpaceTab::Overview, window, cx);
            }
            Some(Command::Results(key)) => self.open_results(key, window, cx),
            Some(Command::Plugin(plugin, name)) => {
                self.run_plugin_command(Some(&plugin), &name, "", cx);
            }
            Some(Command::PluginPanel(plugin, panel)) => {
                self.open_plugin_panel(plugin, panel, window, cx);
            }
            Some(Command::Menu(target, action)) => self.menu_action(target, action, window, cx),
            None => {}
        }
        cx.notify();
    }

    pub fn render_command_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let bar = self.command_bar.as_ref()?;
        let mut rows: Vec<AnyElement> = Vec::with_capacity(bar.shown.len() + 6);
        let mut last_section = None;
        for (n, index) in bar.shown.iter().enumerate() {
            let entry = &bar.entries[*index];
            if last_section != Some(entry.section) {
                last_section = Some(entry.section);
                rows.push(
                    div()
                        .flex_shrink_0()
                        .px(px(8.))
                        .pt(px(if n == 0 { 2. } else { 10. }))
                        .pb(px(2.))
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(entry.section.title().to_uppercase())
                        .into_any_element(),
                );
            }
            rows.push({
                div()
                    .id(("command", n))
                    .named(
                        gpui_kit::Role::ListItem,
                        format!("{}, {}", entry.label, entry.detail),
                    )
                    .aria_selected(n == bar.selected)
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(theme::radius_small())
                    .cursor_pointer()
                    .when(n != bar.selected, |d| {
                        d.hover_fill(self, theme::hover(), cx)
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::secondary_size())
                            .child(entry.label.clone()),
                    )
                    .child(
                        div()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .max_w(px(240.))
                            .truncate()
                            .child(entry.detail.clone()),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_command_bar(n, window, cx);
                    }))
                    // The highlight flows from the row left to the one chosen.
                    .with_spring(
                        ("command-chosen", n),
                        gpui_kit::SpringAnimation::new(crate::theme::paced(
                            crate::hover::HOVER_SPRING,
                        ))
                        .to(n == bar.selected),
                        |d, phase| d.bg(theme::alpha(theme::selected(), phase.0.clamp(0., 1.))),
                    )
                    .into_any_element()
            });
        }
        let empty = rows.is_empty();
        // The keyboard stays in the field, so the chosen row is read out.
        let says = (bar.shown.get(bar.selected))
            .and_then(|index| bar.entries.get(*index))
            .map_or_else(String::new, |e| format!("{}, {}", e.label, e.detail));
        let leaving = crate::modal::closing("command-bar");
        Some(
            deferred(
                div()
                    .id("command-bar-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .justify_center()
                    .pt(px(80.))
                    .occlude()
                    .font_family(theme::font())
                    .text_color(theme::text())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_later("command-bar", |s| s.command_bar = None, cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id("command-bar")
                            .named(gpui_kit::Role::Dialog, "Find anything")
                            .when_some(crate::modal::focus_of("command-bar"), |d, focus| {
                                d.track_focus(&focus)
                            })
                            .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, _| {
                                window.prevent_default();
                            })
                            .occlude()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .w(px(560.))
                            .max_h(px(460.))
                            .p(px(12.))
                            .relative()
                            .rounded(theme::radius_large())
                            .bg(theme::background())
                            .border_1()
                            .border_color(theme::border())
                            .shadow_lg()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(crate::ui::TextField::new(&bar.input).render(self, cx))
                            .child(crate::ui::announcer("command-says", says))
                            .child(
                                div()
                                    .id("command-bar-rows")
                                    .track_scroll(&bar.scroll)
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .gap(px(2.))
                                    .overflow_y_scroll()
                                    .children(rows)
                                    .when(empty, |d| {
                                        d.child(theme::empty_state(
                                            "command-bar",
                                            crate::assets::SEARCH,
                                            "Nothing matches",
                                            "Try fewer or other letters.",
                                        ))
                                    }),
                            )
                            // Like a dialog: it fades in, dropping into place.
                            .with_animation(
                                if leaving {
                                    "command-bar-out"
                                } else {
                                    "command-bar-in"
                                },
                                gpui_kit::Animation::new(crate::modal::pop())
                                    .with_easing(gpui_kit::ease_out_quint()),
                                move |d, t| {
                                    let t = if leaving { 1. - t } else { t };
                                    d.opacity(t).top(px(-8. * (1. - t)))
                                },
                            ),
                    )
                    .with_animation(
                        if leaving {
                            "command-bar-scrim-out"
                        } else {
                            "command-bar-scrim"
                        },
                        gpui_kit::Animation::new(crate::modal::pop())
                            .with_easing(gpui_kit::ease_out_quint()),
                        move |d, t| {
                            let t = if leaving { 1. - t } else { t };
                            d.bg(theme::alpha(theme::scrim(), t))
                        },
                    ),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }
}

/// Fuzzy score of `query` against `text`: `None` unless every query character appears in order
/// (case-insensitive). Matches at word starts and runs of consecutive matches score higher, gaps
/// and a long text lower.
pub fn score(query: &str, text: &str) -> Option<i32> {
    let query: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let text: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let mut score = 0;
    let mut qi = 0;
    let mut last: Option<usize> = None;
    for (ti, c) in text.iter().enumerate() {
        if qi == query.len() {
            break;
        }
        if *c != query[qi] {
            continue;
        }
        let word_start = ti == 0 || !text[ti - 1].is_alphanumeric();
        score += 10;
        if word_start {
            score += 15;
        }
        match last {
            Some(l) if l + 1 == ti => score += 10,
            Some(l) => score -= (ti - l - 1).min(10) as i32,
            None => score -= ti.min(10) as i32,
        }
        last = Some(ti);
        qi += 1;
    }
    (qi == query.len()).then_some(score - (text.len() as i32) / 10)
}

/// Every entry: channels and DMs of each instance, users to message, actions and themes.
/// `instances` pairs each account with the name it is shown by.
pub fn entries(
    store: &Store,
    instances: &[(InstanceId, String)],
    themes: &[String],
    keys: &std::collections::BTreeMap<String, String>,
) -> Vec<Entry> {
    let mut out = Vec::new();
    // Several accounts (#100): one search covers them all.
    if instances.len() > 1 {
        out.push(Entry {
            label: "Search all accounts".into(),
            detail: format!("{} accounts", instances.len()),
            command: Command::Results(Key::SearchAll),
            section: Section::Actions,
        });
    }
    for (inst, label) in instances {
        let Some(s) = store.instance(inst) else {
            continue;
        };
        out.push(Entry {
            label: "Create a server".into(),
            detail: label.clone(),
            command: Command::Menu(Target::Instance(inst.clone()), M::CreateSpace),
            section: Section::Servers,
        });
        out.push(Entry {
            label: "Edit profile".into(),
            detail: label.clone(),
            command: Command::Menu(Target::Instance(inst.clone()), M::EditProfile),
            section: Section::Actions,
        });
        out.push(Entry {
            label: "Search everywhere".into(),
            detail: label.clone(),
            command: Command::Results(Key::Search(inst.clone(), None)),
            section: Section::Actions,
        });
        for (space_id, space) in &s.spaces {
            out.push(Entry {
                label: format!("Search in {}", space.space.name),
                detail: label.clone(),
                command: Command::Results(Key::Search(inst.clone(), Some(*space_id))),
                section: Section::Servers,
            });
            if view::can_open_space_settings(s, *space_id) {
                out.push(Entry {
                    label: format!("Server settings: {}", space.space.name),
                    detail: label.clone(),
                    command: Command::SpaceSettings(inst.clone(), *space_id),
                    section: Section::Servers,
                });
            }
            if view::can_in_space(s, *space_id, Permissions::MANAGE_CHANNELS) {
                out.push(Entry {
                    label: format!("Create channel in {}", space.space.name),
                    detail: label.clone(),
                    command: Command::Menu(
                        Target::Space(inst.clone(), *space_id),
                        M::CreateChannel,
                    ),
                    section: Section::Servers,
                });
            }
            if view::can_in_space(s, *space_id, Permissions::CREATE_INVITES) {
                out.push(Entry {
                    label: format!("Invite people to {}", space.space.name),
                    detail: label.clone(),
                    command: Command::Menu(Target::Space(inst.clone(), *space_id), M::InvitePeople),
                    section: Section::Servers,
                });
            }
            for c in view::channel_tree(s, *space_id) {
                if c.kind == ChannelKind::Category {
                    continue;
                }
                let prefix = if c.kind == ChannelKind::Voice {
                    "♪ "
                } else {
                    "#"
                };
                out.push(Entry {
                    label: format!("{prefix}{}", c.name),
                    detail: space.space.name.clone(),
                    command: Command::Open(inst.clone(), c.id),
                    section: Section::Channels,
                });
                if c.kind == ChannelKind::Voice {
                    out.push(Entry {
                        label: format!("Join voice: {}", c.name),
                        detail: space.space.name.clone(),
                        command: Command::JoinVoice(inst.clone(), c.id),
                        section: Section::Channels,
                    });
                }
            }
        }
        for dm in view::dm_list(s) {
            out.push(Entry {
                label: dm.name,
                detail: format!("Direct message · {label}"),
                command: Command::Open(inst.clone(), dm.id),
                section: Section::DirectMessages,
            });
        }
        let me = s.me_id();
        let mut users: Vec<_> = s.users.values().filter(|u| Some(u.id) != me).collect();
        users.sort_by(|a, b| a.username.cmp(&b.username));
        for user in users {
            out.push(Entry {
                label: format!("Message @{}", user.username),
                detail: label.clone(),
                command: Command::MessageUser(inst.clone(), user.id),
                section: Section::People,
            });
        }
    }
    out.push(Entry {
        label: "Mentions".into(),
        detail: "Messages that mention you".into(),
        command: Command::Results(Key::Mentions),
        section: Section::Actions,
    });
    out.push(Entry {
        label: "Saved messages".into(),
        detail: "Messages you saved on this device".into(),
        command: Command::Results(Key::Saved),
        section: Section::Actions,
    });
    for (action, _, _, title) in ACTIONS {
        if matches!(action, KeyAction::CommandBar | KeyAction::MarkRead) {
            continue;
        }
        out.push(Entry {
            label: title.to_owned(),
            detail: Keybinds::combo_text(keys, action).unwrap_or_default(),
            command: Command::KeyAction(action),
            section: Section::Actions,
        });
    }
    out.push(Entry {
        label: "Leave voice".into(),
        detail: String::new(),
        command: Command::LeaveVoice,
        section: Section::Actions,
    });
    out.push(Entry {
        label: "Add an account".into(),
        detail: String::new(),
        command: Command::AddInstance,
        section: Section::Actions,
    });
    for theme in themes {
        out.push(Entry {
            label: format!("Theme: {theme}"),
            detail: String::new(),
            command: Command::Theme(theme.clone()),
            section: Section::Themes,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_client_core::testing::fixtures;

    #[test]
    fn fuzzy_scores() {
        assert!(score("gen", "#general").is_some());
        assert!(score("GNRL", "#general").is_some());
        assert!(score("lg", "#general").is_none());
        assert!(score("", "anything").is_some());
        // Word starts and consecutive letters beat scattered ones.
        assert!(score("sp", "Split pane right").unwrap() > score("sp", "Display").unwrap());
        assert!(score("gen", "#general").unwrap() > score("gen", "#greenhouse-energy").unwrap());
    }

    #[test]
    fn entries_cover_channels_dms_users_actions_and_themes() {
        let mut store = Store::default();
        store.instances.insert("h".into(), fixtures::store());
        let entries = entries(
            &store,
            &[("h".into(), "h".into())],
            &["dark".into(), "light".into()],
            &Default::default(),
        );
        let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
        for want in [
            "#general",
            "♪ Lounge",
            "Join voice: Lounge",
            "Trio",
            "Message @carol",
            "Open settings",
            "Theme: light",
            "Mentions",
        ] {
            assert!(labels.contains(&want), "{want} missing from {labels:?}");
        }
    }

    #[test]
    fn results_come_grouped_by_section() {
        let mut store = Store::default();
        store.instances.insert("h".into(), fixtures::store());
        let entries = entries(
            &store,
            &[("h".into(), "h".into())],
            &["dark".into(), "light".into()],
            &Default::default(),
        );
        let sections = |query: &str| -> Vec<Section> {
            let mut scored: Vec<(i32, usize)> = entries
                .iter()
                .enumerate()
                .filter_map(|(i, e)| score(query, &e.label).map(|s| (s, i)))
                .collect();
            scored.sort_by_key(|(s, i)| (std::cmp::Reverse(*s), *i));
            let best = scored.first().map(|(_, i)| entries[*i].section);
            let shown = grouped(&entries, scored, query.is_empty());
            let out: Vec<Section> = shown.iter().map(|i| entries[*i].section).collect();
            // The best match still comes first.
            assert_eq!(out.first().copied(), best);
            out
        };
        for query in ["", "l", "theme", "gen"] {
            let shown = sections(query);
            // Each section shows up in one run, never split.
            let mut runs = shown.clone();
            runs.dedup();
            let mut unique = runs.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(runs.len(), unique.len(), "{query:?}: {shown:?}");
        }
        // Nothing typed: the sections keep their own order.
        let mut runs = sections("");
        runs.dedup();
        assert!(runs.is_sorted(), "{runs:?}");
    }
}
