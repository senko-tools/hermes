//! The emoji picker: a search field, a row of group tabs and a grid of emoji, with the ones used
//! last first. It writes an emoji into the message box, or reacts with it.

use crate::ui::Named as _;
use std::sync::OnceLock;

use gpui_kit::component::RopeExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnimationExt as _, AnyElement, Context, Entity, Pixels, Point, SharedString, Subscription,
    Window, div,
};
use hermes_client_core::proto::id::Id;
use hermes_client_core::{InstanceId, view};

use crate::shell::{ChannelKey, Shell};
use crate::theme::{self, px};
use crate::ui::HoverFill as _;

/// Emoji in a row of the grid.
const PER_ROW: usize = 9;
/// One cell of the grid.
const CELL: f32 = 36.;
/// The most emoji kept as "recently used".
const RECENT: usize = 18;
/// The tab of the servers' own emoji; the groups follow it.
const CUSTOM: usize = 1;
const WIDTH: f32 = PER_ROW as f32 * CELL + 24.;

/// What a chosen emoji is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickFor {
    /// Written into this channel's message box at the cursor.
    Compose(ChannelKey),
    /// A reaction to this message.
    React(InstanceId, Id, Id),
}

impl PickFor {
    /// The server and channel it is for.
    fn place(&self) -> (&InstanceId, Id) {
        match self {
            PickFor::Compose((inst, channel)) | PickFor::React(inst, channel, _) => {
                (inst, *channel)
            }
        }
    }
}

pub struct EmojiPicker {
    pub target: PickFor,
    pub from: crate::modal::PopupFrom,
    input: Entity<InputState>,
    /// The tab shown while nothing is searched: 0 = recently used, [`CUSTOM`], then the groups.
    tab: usize,
    /// The servers' own emoji that can be used here, as reactions are written, by name.
    custom: Vec<(String, String)>,
    /// What the grid shows now.
    shown: Vec<SharedString>,
    _events: Subscription,
}

/// Every group's emoji, built once.
fn groups() -> &'static [(&'static str, Vec<&'static str>)] {
    static GROUPS: OnceLock<Vec<(&'static str, Vec<&'static str>)>> = OnceLock::new();
    GROUPS.get_or_init(view::emoji_groups)
}

impl EmojiPicker {
    fn refill(&mut self, query: &str, recent: &[String]) {
        self.shown = if !query.trim().is_empty() {
            let wanted = query.trim().trim_matches(':').to_lowercase();
            let ours = self
                .custom
                .iter()
                .filter(|(_, name)| name.contains(&wanted))
                .map(|(token, _)| token.clone().into());
            let others = view::search_emoji(query, PER_ROW * 12)
                .into_iter()
                .map(|(emoji, _)| emoji.into());
            ours.chain(others).collect()
        } else if self.tab == 0 {
            // A server's own only where it can be used.
            let usable = |e: &&String| {
                hermes_client_core::proto::markup::custom_emoji(e).is_none()
                    || self.custom.iter().any(|(token, _)| token == *e)
            };
            let recent = recent.iter().filter(usable);
            recent.map(|e| e.clone().into()).collect()
        } else if self.tab == CUSTOM {
            let ours = self.custom.iter();
            ours.map(|(token, _)| token.clone().into()).collect()
        } else {
            groups()
                .get(self.tab - CUSTOM - 1)
                .map(|(_, list)| list.iter().map(|e| SharedString::from(*e)).collect())
                .unwrap_or_default()
        };
    }
}

impl Shell {
    /// The emoji used last, newest first.
    fn recent_emoji(&self) -> Vec<String> {
        self.config
            .buffer
            .recent_emoji
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }

    pub fn open_emoji_picker(
        &mut self,
        target: PickFor,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dismissed_by_this_press(&crate::modal::PopupKey::Emoji(target.clone())) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find an emoji"));
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    let recent = this.recent_emoji();
                    if let Some(picker) = &mut this.emoji_picker {
                        picker.refill(&query, &recent);
                    }
                    cx.notify();
                }
                // Enter takes the first match.
                InputEvent::PressEnter { .. } => {
                    let first = this
                        .emoji_picker
                        .as_ref()
                        .and_then(|p| p.shown.first().cloned());
                    if let Some(emoji) = first {
                        this.pick_emoji(emoji.to_string(), window, cx);
                    }
                }
                _ => {}
            },
        );
        input.update(cx, |input, cx| input.focus(window, cx));
        let recent = self.recent_emoji();
        let custom: Vec<(String, String)> = {
            let (inst, channel) = target.place();
            let store = self.core.store();
            store.instance(inst).map_or_else(Vec::new, |s| {
                let all = view::custom_emojis(s, channel);
                all.into_iter()
                    .map(|(_, e)| (e.token(), e.name.clone()))
                    .collect()
            })
        };
        let first_tab = match (recent.is_empty(), custom.is_empty()) {
            (false, _) => 0,
            (true, false) => CUSTOM,
            // Nothing used yet: the smileys.
            (true, true) => CUSTOM + 1,
        };
        let mut picker = EmojiPicker {
            custom,
            target,
            from: self.popup_from(at),
            input,
            tab: first_tab,
            shown: Vec::new(),
            _events: events,
        };
        picker.refill("", &recent);
        self.cancel_closing("emoji-picker-in");
        self.emoji_picker = Some(picker);
        cx.notify();
    }

    fn close_emoji_picker(&mut self, cx: &mut Context<Self>) {
        self.close_later("emoji-picker-in", |s| s.emoji_picker = None, cx);
        cx.notify();
    }

    /// Uses `emoji` for what the picker was opened for, notes it as used, and closes.
    fn pick_emoji(&mut self, emoji: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.emoji_picker.as_ref().map(|p| p.target.clone()) else {
            return;
        };
        match target {
            PickFor::Compose(key) => {
                // A server's own is typed by its name, and becomes markup when it is sent.
                let custom = hermes_client_core::proto::markup::custom_emoji(&emoji);
                let emoji = custom
                    .and_then(|(_, id)| {
                        let store = self.core.store();
                        view::typed_emoji(store.instance(&key.0)?, key.1, id)
                    })
                    .unwrap_or_else(|| emoji.clone());
                if let Some(view) = self.chats.get(&key) {
                    let input = view.input.clone();
                    input.update(cx, |input, cx| {
                        let text = input.value().to_string();
                        let at = input.cursor().min(text.len());
                        let new = format!("{}{emoji}{}", &text[..at], &text[at..]);
                        input.set_value(new, window, cx);
                        let position = input.text().offset_to_position(at + emoji.len());
                        input.set_cursor_position(position, window, cx);
                        input.focus(window, cx);
                    });
                }
            }
            PickFor::React(inst, channel, message) => {
                if let Some(view) = self.chats.get_mut(&(inst.clone(), channel)) {
                    view.palette = None;
                }
                self.react(inst, channel, message, emoji.clone(), true, cx);
            }
        }
        let mut recent = self.recent_emoji();
        recent.retain(|e| *e != emoji);
        recent.insert(0, emoji);
        recent.truncate(RECENT);
        self.set_config(|c| c.buffer.recent_emoji = recent.join(" "), cx);
        self.close_emoji_picker(cx);
    }

    pub fn render_emoji_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.emoji_picker.as_ref()?;
        let searching = !picker.input.read(cx).value().trim().is_empty();
        // Tabs: recently used, then each group by its first emoji.
        let inst = picker.target.place().0.clone();
        let own = picker.custom.first().map_or("", |(token, _)| token);
        let tabs = [("Recently used", "🕘"), ("Server emoji", own)]
            .into_iter()
            .chain(groups().iter().map(|(name, list)| (*name, list[0])))
            .enumerate()
            .filter(|(_, (_, face))| !face.is_empty())
            .map(|(n, (name, face))| {
                let on = !searching && picker.tab == n;
                let id = gpui_kit::ElementId::from(("emoji-tab", n));
                let hot = self.is_hovered(&crate::ui::fill_key(&id));
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(28.))
                    .rounded(theme::radius_small())
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme::selected()))
                    .hover_fill(self, theme::hover(), cx)
                    .tip(name)
                    // Dim at rest, full under the pointer or chosen, on the hover spring.
                    .child(div().child(self.emoji_face(&inst, face, 18.)).with_spring(
                        SharedString::from(format!("emoji-tab-{n}-face")),
                        crate::ui::spring(if hot || on { 1. } else { 0. }),
                        |d, t| d.opacity(0.7 + 0.3 * t.clamp(0., 1.)),
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let recent = this.recent_emoji();
                        if let Some(p) = &mut this.emoji_picker {
                            p.tab = n;
                            p.input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            p.refill("", &recent);
                        }
                        cx.notify();
                    }))
            });
        let shown = picker.shown.clone();
        let grid_inst = inst.clone();
        let rows = shown.len().div_ceil(PER_ROW);
        let grid = if shown.is_empty() {
            div()
                .flex()
                .items_center()
                .justify_center()
                .h(px(CELL * 3.))
                .text_color(theme::text_tertiary())
                .child(if searching {
                    "No emoji by that name"
                } else {
                    "Emoji you use show up here"
                })
                .into_any_element()
        } else {
            gpui_kit::uniform_list(
                "emoji-grid",
                rows,
                cx.processor(
                    move |this: &mut Shell, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|row| {
                                let cells = shown
                                    .iter()
                                    .enumerate()
                                    .skip(row * PER_ROW)
                                    .take(PER_ROW)
                                    .map(|(n, emoji)| {
                                        let pick = emoji.to_string();
                                        let own =
                                            hermes_client_core::proto::markup::custom_emoji(emoji);
                                        let name = own.map_or_else(
                                            || view::emoji_name(emoji).unwrap_or_default(),
                                            |(name, _)| name,
                                        );
                                        div()
                                            .id(("emoji", n))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(CELL))
                                            .rounded(theme::radius_small())
                                            .cursor_pointer()
                                            .text_size(px(22.))
                                            .hover_fill(this, theme::hover(), cx)
                                            .tip(format!(":{name}:"))
                                            .child(this.emoji_face(&grid_inst, emoji, 26.))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.pick_emoji(pick.clone(), window, cx);
                                            }))
                                    });
                                div().flex().h(px(CELL)).children(cells)
                            })
                            .collect()
                    },
                ),
            )
            .h(px(CELL * (rows.min(8) as f32)))
            .into_any_element()
        };
        Some(crate::modal::popup(
            "emoji-picker-in",
            picker.from,
            WIDTH,
            self.viewport,
            crate::modal::popup_card("emoji-picker", WIDTH)
                .aria_label("Emoji")
                .gap(px(8.))
                .p(px(12.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if let Some(picker) = &this.emoji_picker
                        && !crate::modal::closing("emoji-picker-in")
                    {
                        this.note_dismissed(crate::modal::PopupKey::Emoji(picker.target.clone()));
                    }
                    this.close_emoji_picker(cx);
                }))
                .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_emoji_picker(cx);
                    }
                }))
                .child(crate::ui::TextField::new(&picker.input).render(self, cx))
                .child(div().flex().gap(px(1.)).children(tabs))
                .child(grid),
        ))
    }
}
