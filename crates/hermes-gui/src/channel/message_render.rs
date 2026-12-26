//! Drawing a message: its row (made of the parts in `message_parts`), the author's menu,
//! reacting and the reaction palette.

use hermes_client_core::proto::e2ee::MessageLock;

use super::message_parts::{MessageDraw, message_arrival};
use super::*;
use crate::ui::HoverFill as _;
use crate::ui::Named as _;

impl Shell {
    /// The moment stand-ins for unreadable messages are drawn as: now while they animate, else
    /// the moment they were first drawn after the channel opened or the setting went off (#99).
    fn stand_in_now(&self) -> u64 {
        let now = now_ms().max(0) as u64;
        if self.config.buffer.animate_stand_ins {
            self.stand_in_frozen_at.set(None);
            return now;
        }
        match self.stand_in_frozen_at.get() {
            Some(at) => at,
            None => {
                self.stand_in_frozen_at.set(Some(now));
                now
            }
        }
    }

    /// Before a message row is drawn: starts loading its pictures that are not loaded yet.
    pub(super) fn prepare_message(&mut self, key: &ChannelKey, id: Id, cx: &mut Context<Self>) {
        if self.config.buffer.link_previews {
            let text = {
                let store = self.core.store();
                store.instance(&key.0).and_then(|s| {
                    let m = s.window(key.1)?.get(id)?;
                    (!m.deleted && !s.blocked.contains(&m.author.id)).then(|| m.content.clone())
                })
            };
            if let Some(text) = text {
                self.prepare_link_card(&text, cx);
            }
        }
        if !self.config.buffer.image_previews {
            return;
        }
        let pictures: Vec<Attachment> = {
            let store = self.core.store();
            let Some(message) = store
                .instance(&key.0)
                .and_then(|s| s.window(key.1)?.get(id))
            else {
                return;
            };
            message
                .attachments
                .iter()
                .filter(|a| {
                    has_poster(a) && !self.images.thumbs.contains_key(&(key.0.clone(), a.id))
                })
                .cloned()
                .collect()
        };
        for attachment in &pictures {
            self.load_thumbnail(&key.0, attachment, cx);
        }
    }

    pub(super) fn render_row(
        &mut self,
        inst: &InstanceId,
        channel: Id,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (inst.clone(), channel);
        let message = match self.chats.get(&key).and_then(|v| v.rows.get(ix)) {
            Some(Row::Message(m)) => Some(m.id),
            Some(Row::Locked { reason, count, .. }) => {
                return self.render_locked(inst, channel, reason, *count, cx);
            }
            Some(_) => None,
            None => return div().into_any_element(),
        };
        if let Some(id) = message {
            self.prepare_message(&key, id, cx);
        }
        let store = self.core.store();
        let Some(s) = store.instance(inst) else {
            return div().into_any_element();
        };
        let Some(row) = self.chats.get(&key).and_then(|v| v.rows.get(ix)) else {
            return div().into_any_element();
        };
        // Rows that just came grow in, so the list glides instead of jumping: someone else's
        // fresh message, and mine while it sends (it then stays as it is).
        let grow = (!cx.reduce_motion())
            .then(|| match row {
                Row::Message(m) => s.window(channel).and_then(|w| w.get(m.id)).and_then(|msg| {
                    let age = now_ms() - msg.created_at() as i64;
                    ((-500..1500).contains(&age) && s.me_id() != Some(msg.author.id))
                        .then(|| SharedString::from(format!("grow-{}", m.id)))
                }),
                Row::Pending(p) => s
                    .window(channel)
                    .and_then(|w| w.pending(p.local_id))
                    .filter(|p| matches!(p.state, PendingState::Sending | PendingState::Queued))
                    .filter(|p| now_ms() - p.created_at < 1500)
                    .map(|_| SharedString::from(format!("grow-pending-{:?}", p.local_id))),
                _ => None,
            })
            .flatten();
        let element = match row {
            Row::Older => div()
                .w_full()
                .flex()
                .justify_center()
                .py(px(8.))
                .text_size(theme::caption_size())
                .text_color(theme::text_tertiary())
                .child("Loading older messages…")
                .into_any_element(),
            Row::Day { day, .. } => divider(
                day_label(*day, &self.config.buffer.date_format),
                theme::text_tertiary(),
                theme::border(),
            ),
            Row::NewMessages => {
                // Notes when the divider is on screen, so the button leading to it goes.
                let seen = self.chats.get(&key).map(|v| v.divider_seen.clone());
                let viewport = self.selection.list.clone();
                let shell = cx.entity_id();
                div()
                    .w_full()
                    .relative()
                    .child(new_messages_divider())
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let on_screen = viewport.get().is_some_and(|v| {
                                    bounds.bottom() > v.top() && bounds.top() < v.bottom()
                                });
                                if on_screen
                                    && let Some(seen) = &seen
                                    && !seen.replace(true)
                                {
                                    cx.notify(shell);
                                }
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .into_any_element()
            }
            Row::Message(m) => match s.window(channel).and_then(|w| w.get(m.id)) {
                Some(message) => self.render_message(s, inst, channel, m, message, cx),
                None => div().into_any_element(),
            },
            Row::Pending(p) => self.render_pending(s, inst, channel, p, cx),
            // Drawn above, before the store was locked.
            Row::Locked { .. } => div().into_any_element(),
            Row::Gone(id) => {
                let height = self
                    .chats
                    .get(&key)
                    .and_then(|v| v.gone.get(id))
                    .map_or(px(0.), |(h, _)| *h);
                closing_gap(*id, height)
            }
        };
        match grow {
            Some(grow_key) => grow_in(&self.grow_heights, grow_key, element),
            None => element,
        }
    }

    /// One message's row: its parts (see `message_parts`) in the gutter and the body, over its
    /// backdrop, with its menu, its palette and the way it comes in.
    pub(super) fn render_message(
        &self,
        s: &InstanceStore,
        inst: &InstanceId,
        channel: Id,
        m: &MessageRow,
        msg: &ChatMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (inst.clone(), channel);
        let view = self.chats.get(&key);
        let id = msg.id;
        // The row's hover: its soft background and a grouped message's time follow it.
        let row_key = SharedString::from(format!("message-hover-{id}"));
        let row_hot = self.is_hovered(&row_key);
        let time_text = time::format(
            msg.created_at() as i64,
            &self.config.buffer.timestamp_format,
            self.utc_offset,
        );
        let compact = self.config.buffer.compact;
        // Not readable on this device (yet): a stand-in that says nothing about who wrote what.
        let hidden = msg.lock == MessageLock::NotForThisDevice;
        let (now, still) = (self.stand_in_now(), cx.reduce_motion());
        if hidden {
            self.scramble_drawn.set(true);
        }
        let d = MessageDraw {
            s,
            inst,
            channel,
            m,
            msg,
            view,
            space: s.space_of(channel),
            id,
            hidden,
            now,
            still,
            compact,
            time_text,
            row_key,
            row_hot,
        };
        let mut body: Vec<AnyElement> = Vec::new();
        // Compact: what goes before the text on its first line, and the time in front of it.
        let mut head_line: Vec<AnyElement> = Vec::new();
        let mut compact_time: Option<AnyElement> = None;
        body.extend(self.message_reply(&d, cx));
        if !m.grouped {
            compact_time = self.message_header(&d, &mut body, &mut head_line, cx);
        }
        let texts = self.message_texts(&d, cx);
        if compact && !(head_line.is_empty() && texts.is_empty()) {
            body.push(compact_line(head_line, texts));
        } else {
            body.extend(texts);
        }
        body.extend(self.message_poll(&d, cx));
        self.message_files(&d, &mut body, cx);
        body.extend(self.message_controls(&d, cx));
        body.extend(self.message_reactions(&d, cx));
        body.extend(self.message_thread(&d, cx));

        let gutter = self.message_gutter(&d, compact_time, cx);

        let selected = view.is_some_and(|v| v.selected.contains(&id));
        let jumped = view.is_some_and(|v| v.highlight == Some(id));
        let palette_open = view.is_some_and(|v| v.palette == Some(id));
        let (top, bottom) = crate::rows::padding(m, self.config.buffer.compact);
        let (click_inst, press_inst) = (inst.clone(), inst.clone());
        let target = Target::Message(inst.clone(), channel, id);
        let walked = view.is_some_and(|v| v.walked == Some(id))
            && (self.walking.as_ref()).is_some_and(|(i, c)| i == inst && *c == channel);
        let words = match self.reader_on.get() {
            true => self.message_in_words(&d),
            false => String::new(),
        };
        let element = div()
            .id(SharedString::from(format!("message-{id}")))
            .named(gpui_kit::Role::ListItem, words)
            .when(walked, |d| {
                // Its frame, over everything in the row; nothing moves.
                d.aria_active_descendant().child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme::radius_small())
                        .border_1()
                        .border_color(theme::focus_ring())
                        .children(view.map(|v| {
                            let at = v.walked_at.clone();
                            gpui_kit::canvas(
                                move |bounds, _, _| at.set(Some(bounds)),
                                |_, _, _, _| {},
                            )
                            .size_full()
                        })),
                )
            })
            .on_hover(self.track_hover(d.row_key.clone(), cx))
            .relative()
            .flex()
            .w_full()
            .pt(px(top))
            .pb(px(bottom))
            .pl(px(8.))
            .pr(px(8.))
            .rounded(theme::radius_small())
            .when(selected, |d| d.bg(theme::accent_soft()))
            .map(|row| self.message_backdrop(row, &d, selected, jumped))
            // The text cursor shows over text only (the root follows the pointer, #2); a press
            // in the row's empty space still starts a selection from the nearest text.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui_kit::MouseDownEvent, _, cx| {
                    this.text_press(&press_inst, channel, id, event, cx);
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.selection.dragged {
                    return;
                }
                let modifiers = window.modifiers();
                let selectable = selectable_messages(this, &click_inst, channel);
                if let Some(view) = this.chats.get_mut(&(click_inst.clone(), channel)) {
                    view.click(id, modifiers.control, modifiers.shift, &selectable);
                    if view.highlight == Some(id) {
                        view.highlight = None;
                    }
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .when(!compact, |d| d.w(px(GUTTER)))
                    .child(gutter),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .flex_1()
                    .min_w_0()
                    .children(body),
            )
            .children(
                self.outgoing(&format!("palette-{id}"), palette_open.then_some(()))
                    .map(|((), leaving)| self.render_palette(inst, channel, id, leaving, cx)),
            );
        // The row fills the list's width; the margin keeps its highlight off the edges.
        let row = div()
            .w_full()
            .px(px(8.))
            .child(self.with_menu(element, target, cx));
        message_arrival(row, &d)
    }

    /// `element` opens the person's profile on a left click and their menu on a right click.
    pub(super) fn author_menu(
        &self,
        element: gpui_kit::Stateful<gpui_kit::Div>,
        inst: &InstanceId,
        space: Option<Id>,
        user: Id,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let target = Target::Member(inst.clone(), space, user);
        let left = target.clone();
        self.with_own_menu(element, target, cx)
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if !this.selection.dragged {
                        this.open_profile(&left, event.position(), cx);
                    }
                }),
            )
    }

    pub fn react(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        emoji: String,
        add: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.chats.get_mut(&(inst.clone(), channel)) {
            view.palette = None;
        }
        if self.refused_in_channel(&inst, channel, cx) {
            return;
        }
        // A new emoji on a message that has as many as the server takes: said here, not sent.
        if add {
            let max = self.limits(&inst).max_reactions as usize;
            let full = self.core.store().instance(&inst).is_some_and(|s| {
                s.window(channel)
                    .and_then(|w| w.messages.iter().find(|m| m.id == message))
                    .is_some_and(|m| {
                        m.reactions.len() >= max && !m.reactions.iter().any(|r| r.emoji == emoji)
                    })
            });
            if full {
                self.error(
                    format!("A message can have at most {max} different reactions here"),
                    cx,
                );
                return;
            }
        }
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                if add {
                    core.react(&inst, channel, message, &emoji).await
                } else {
                    core.unreact(&inst, channel, message, &emoji).await
                }
            },
            |this, result, _, cx| {
                if let Err(err) = result {
                    this.error(format!("reaction failed: {err}"), cx);
                }
            },
        );
    }

    pub(super) fn render_palette(
        &self,
        inst: &InstanceId,
        channel: Id,
        message: Id,
        leaving: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let quick: Vec<String> = self
            .config
            .buffer
            .quick_reactions
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let more_inst = inst.clone();
        let more = div()
            .id(("quick-reaction", usize::MAX))
            .flex()
            .items_center()
            .justify_center()
            .size(px(30.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            .hover_fill(self, theme::hover(), cx)
            .child("…")
            .named(gpui_kit::Role::Button, "All emoji")
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_emoji_picker(
                        crate::emoji_picker::PickFor::React(more_inst.clone(), channel, message),
                        event.position(),
                        window,
                        cx,
                    );
                }),
            );
        let buttons = quick.into_iter().enumerate().map(|(n, emoji)| {
            let inst = inst.clone();
            div()
                .id(("quick-reaction", n))
                .flex()
                .items_center()
                .justify_center()
                .size(px(30.))
                .rounded(theme::radius_small())
                .cursor_pointer()
                .hover_fill(self, theme::hover(), cx)
                .child(self.emoji_face(&inst, &emoji, 20.))
                .named(gpui_kit::Role::Button, emoji.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.react(inst.clone(), channel, message, emoji.clone(), true, cx);
                }))
        });
        let buttons = buttons.chain(std::iter::once(more));
        let close_inst = inst.clone();
        div()
            .id("palette")
            .absolute()
            .right(px(16.))
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(3.))
            .rounded(theme::row_radius())
            .bg(theme::sidebar())
            .border_1()
            .border_color(theme::border())
            .occlude()
            .children(buttons)
            .child(
                crate::ui::tip_button(self, "palette-close", assets::CLOSE, "Close", cx)
                    // Like the reactions beside it.
                    .size(px(30.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(view) = this.chats.get_mut(&(close_inst.clone(), channel)) {
                            view.palette = None;
                        }
                        cx.notify();
                    })),
            )
            // It pops up over the message's corner as it fades in, and back down as it goes.
            .map(|d| {
                crate::ui::in_out(
                    d,
                    SharedString::from(format!("palette-in-{message}")),
                    leaving,
                    theme::fade(),
                    |d, t| d.opacity(t).top(px(-16. + 6. * (1. - t))),
                )
            })
            .into_any_element()
    }
}
