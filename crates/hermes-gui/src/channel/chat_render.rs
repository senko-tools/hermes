//! Drawing the chat: the list, the typing line and the selection bar.

use super::*;
use crate::ui::HoverFill as _;
use crate::ui::Named as _;

impl Shell {
    pub fn render_chat(
        &self,
        inst: InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let key = (inst.clone(), channel);
        let store = self.core.store();
        let s = store.instance(&inst);
        let window_state = s.and_then(|s| s.window(channel));
        let loaded = window_state.is_some_and(|w| w.loaded);
        let live = window_state.is_none_or(|w| w.reached_end);
        let Some(view) = self.chats.get(&key) else {
            return div().into_any_element();
        };
        if loaded && !self.first_chat.replace(true) {
            tracing::info!(
                elapsed_ms = self.launched.elapsed().as_millis(),
                "first usable chat"
            );
        }
        let empty = view.rows.is_empty();
        let title = s
            .and_then(|s| s.channel(channel).map(|c| view::channel_title(s, c)))
            .unwrap_or_default();
        let thread = s.is_some_and(|s| s.threads.contains_key(&channel));
        let feed = s
            .and_then(|s| s.channel(channel))
            .is_some_and(|c| c.kind == hermes_client_core::proto::models::ChannelKind::Feed);
        let typing = self.outgoing(
            &format!("typing-{channel}"),
            s.and_then(|s| self.typing_line(s, channel)),
        );
        let at_end = view.list.is_scrolled_to_end() != Some(false);
        // How many messages are below what shows, when all of them are loaded.
        let below = view
            .rows
            .iter()
            .skip(view.shown_end)
            .filter(|r| matches!(r, Row::Message(_)))
            .count();
        let jump_label = if live && below > 0 {
            SharedString::from(format!("{below} new"))
        } else {
            SharedString::from("Jump to present")
        };
        let jump_news = live && below > 0;
        let jump_present = self.outgoing(
            &format!("jump-present-{channel}"),
            (!at_end || !live).then_some((jump_label, jump_news)),
        );
        // The first new message and how many there are, while the divider is off screen and was
        // not seen yet. My own messages never make a divider (`rows::build`).
        let first_unread = self.outgoing(
            &format!("jump-unread-{channel}"),
            rows::first_new(&view.rows)
                .filter(|_| !view.unread_jump_done && !view.divider_seen.get()),
        );
        // A previewed server (#96): who it is shown as, and whether they could open this.
        let previewing = s.and_then(|s| view::previewing(s, s.space_of(channel)?));
        if let Some(who) = &previewing
            && !s.is_some_and(|s| view::can(s, channel, Permissions::VIEW_CHANNEL))
        {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .text_color(theme::text_tertiary())
                .child(icon(assets::LOCK, 20., theme::text_tertiary()))
                .child(format!("{who} can't see this channel."))
                .into_any_element();
        }
        drop(store);

        let content: AnyElement = if !loaded && view.load_failed {
            let (retry_inst, retry_channel) = key.clone();
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .text_color(theme::text_secondary())
                .child("This channel could not be loaded.")
                .child(
                    crate::ui::Button::new("chat-retry", "Try again")
                        .on_click(move |this, window, cx| {
                            this.open_chat(retry_inst.clone(), retry_channel, window, cx);
                        })
                        .render(self, cx),
                )
                .into_any_element()
        } else if !loaded {
            // Nothing for a moment (most channels arrive by then), then lines standing in for
            // the messages, instead of a "Loading…" that flashes by (#4).
            {
                use gpui_kit::AnimationExt as _;
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .p(px(16.))
                    .child(theme::skeleton(&format!("chat-wait-{channel}"), 6))
                    .with_animation(
                        SharedString::from(format!("chat-wait-in-{channel}")),
                        gpui_kit::Animation::new(
                            std::time::Duration::from_millis(150) + theme::fade(),
                        ),
                        |d, t| {
                            let wait = 150. / (150. + theme::fade().as_millis() as f32);
                            d.opacity(((t - wait) / (1. - wait)).clamp(0., 1.))
                        },
                    )
                    .into_any_element()
            }
        } else if empty {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .flex_1()
                .min_h_0()
                .child(icon(assets::CHAT, 40., theme::accent()))
                .child(div().text_size(theme::heading_size()).child(if thread {
                    "No replies yet".to_owned()
                } else {
                    format!("Welcome to {title}")
                }))
                .child(
                    div()
                        .text_size(theme::secondary_size())
                        .text_color(theme::text_secondary())
                        .child(if thread {
                            "Write the first one below."
                        } else if feed {
                            "Posts from webhooks show up here."
                        } else {
                            "This is the start of the conversation. Say hello!"
                        }),
                )
                .into_any_element()
        } else {
            let row_inst = inst.clone();
            let messages = list(
                view.list.clone(),
                cx.processor(move |this: &mut Shell, ix: usize, _, cx| {
                    this.render_row(&row_inst, channel, ix, cx)
                }),
            )
            .size_full();
            let jump_key = key.clone();
            // The notices over the chat's top keep the "new messages" button below them.
            let below_notices = self.notices_bottom();
            div()
                .id(SharedString::from(format!("messages-{channel}")))
                .named(gpui_kit::Role::List, format!("Messages in {title}"))
                .track_focus(&view.walk)
                // A click here leaves the keyboard where it is, in the message box.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .relative()
                .flex_1()
                .min_h_0()
                .child(self.selection_list_marker())
                .child(messages)
                .children(first_unread.map(|((first, count), leaving)| {
                    let (jump_inst, jump_channel) = key.clone();
                    div()
                        .absolute()
                        .top(px(8. + below_notices))
                        .right(px(16.))
                        .child(
                            crate::ui::Button::new(
                                "jump-unread",
                                format!(
                                    "{count} new message{} · Jump",
                                    if count == 1 { "" } else { "s" }
                                ),
                            )
                            .on_click(move |this, window, cx| {
                                if let Some(view) =
                                    this.chats.get_mut(&(jump_inst.clone(), jump_channel))
                                {
                                    view.unread_jump_done = true;
                                }
                                this.jump_to(jump_inst.clone(), jump_channel, first, window, cx);
                            })
                            .render(self, cx),
                        )
                        // It drops in from the top edge, and goes back up.
                        .map(|d| {
                            crate::ui::in_out(
                                d,
                                "jump-unread-in",
                                leaving,
                                theme::fade() * 2,
                                move |d, t| d.opacity(t).top(px(8. * t + below_notices)),
                            )
                        })
                }))
                .when_some(jump_present, |d, ((jump_label, jump_news), leaving)| {
                    // A small tab on the message box's top edge, out of the way of the messages.
                    d.child(
                        div()
                            .id("jump-present")
                            .named(gpui_kit::Role::Button, jump_label.clone())
                            .absolute()
                            .bottom_0()
                            .right(px(16.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .px(px(10.))
                            .py(px(3.))
                            .rounded_t(theme::radius_small())
                            .bg(theme::raised())
                            .border_t_1()
                            .border_l_1()
                            .border_r_1()
                            .border_color(theme::border())
                            .cursor_pointer()
                            .text_size(theme::caption_size())
                            .text_color(if jump_news {
                                theme::accent()
                            } else {
                                theme::text_secondary()
                            })
                            .hover_fill(self, theme::hover(), cx)
                            .child(icon(
                                assets::CHEVRON_DOWN,
                                12.,
                                if jump_news {
                                    theme::accent()
                                } else {
                                    theme::text_secondary()
                                },
                            ))
                            .child(jump_label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.jump_to_present(&jump_key, window, cx);
                            }))
                            // It rises out of the message box, and sinks back.
                            .map(|d| {
                                crate::ui::in_out(
                                    d,
                                    "jump-present-in",
                                    leaving,
                                    theme::fade() * 2,
                                    |d, t| d.opacity(t).bottom(px(-6. * (1. - t))),
                                )
                            }),
                    )
                })
                .children(typing.map(|(text, leaving)| {
                    div()
                        .absolute()
                        .bottom(px(2.))
                        .left(px(16.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(theme::radius_small())
                        .bg(theme::background())
                        .text_size(theme::caption_size())
                        .text_color(theme::text_secondary())
                        .child(typing_dots("typing-dots", theme::text_secondary()))
                        .child(text)
                        // It fades in when someone starts, and out when they stop.
                        .map(|d| {
                            crate::ui::in_out(d, "typing-in", leaving, theme::fade(), |d, t| {
                                d.opacity(t)
                            })
                        })
                }))
                .into_any_element()
        };

        let drop_key = key.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                for path in paths.paths().iter().filter(|p| p.is_file()) {
                    this.start_upload(&drop_key, path.clone(), None, cx);
                }
            }))
            .child(content)
            .children(self.render_new_devices(&key.0, key.1, cx))
            // A thread shows beside its channel, which says it already.
            .children(
                (!thread)
                    .then(|| self.render_recovery_suggestion(&key.0, key.1, cx))
                    .flatten(),
            )
            .children(self.render_unencrypted_bar(&key.0, key.1))
            .children(self.render_asides(&key.0, key.1, cx))
            .into_any_element()
    }

    /// What sits under a chat: the message box, or the line saying why there is none, or the
    /// bar of selected messages, with its kind. The shell draws it outside the page's fade, so a
    /// message box going from one channel to another stays where it is (`Shell::render`).
    /// `None` where the channel shows nothing (not loaded into a view, or hidden in a preview).
    pub fn render_chat_footer(
        &self,
        inst: InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> Option<(FooterKind, AnyElement)> {
        let key = (inst.clone(), channel);
        let store = self.core.store();
        let s = store.instance(&inst);
        let view = self.chats.get(&key)?;
        let previewing = s.and_then(|s| view::previewing(s, s.space_of(channel)?));
        if previewing.is_some()
            && !s.is_some_and(|s| view::can(s, channel, Permissions::VIEW_CHANNEL))
        {
            return None;
        }
        let selected_count = view.selected.len();
        let can_send = s.is_some_and(|s| view::can(s, channel, Permissions::SEND_MESSAGES));
        let feed = s.is_some_and(|s| s.is_feed(channel));
        let timed_out = s.and_then(|s| {
            view::timed_out(s, s.space_of(channel)?, s.me.as_ref()?.user.id, now_ms())
        });
        let can_send = can_send && timed_out.is_none();
        let reply_name = view.reply_to.map(|id| {
            s.and_then(|s| {
                s.window(channel)?
                    .get(id)
                    .map(|m| s.author_name(s.space_of(channel), m))
            })
            .unwrap_or_else(|| "a message".into())
        });
        drop(store);
        let kind = if selected_count > 0 {
            FooterKind::Selection
        } else if previewing.is_some() || !can_send {
            FooterKind::Notice
        } else {
            FooterKind::Composer
        };
        let bottom = if selected_count > 0 {
            self.render_selection_bar(&key, selected_count, cx)
        } else if let Some(who) = &previewing {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(20.))
                .py(px(16.))
                .text_size(theme::secondary_size())
                .text_color(theme::text_tertiary())
                .child(icon(assets::LOCK, 14., theme::text_tertiary()))
                .child(if can_send {
                    format!("{who} could send messages here. Stop the preview to send yours.")
                } else {
                    format!("{who} cannot send messages in this channel.")
                })
                .into_any_element()
        } else if !can_send {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(20.))
                .py(px(16.))
                .text_size(theme::secondary_size())
                .text_color(theme::text_tertiary())
                .child(icon(assets::LOCK, 14., theme::text_tertiary()))
                .child(if let Some(until) = timed_out {
                    format!(
                        "You are timed out until {}. You can read here, but not write.",
                        self.day_and_time(until)
                    )
                } else if feed {
                    "Only webhooks post here.".to_owned()
                } else {
                    "You cannot send messages in this channel.".to_owned()
                })
                .into_any_element()
        } else {
            self.render_composer(&key, reply_name, cx)
        };

        let drop_key = key.clone();
        let bottom = div()
            .flex_shrink_0()
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                for path in paths.paths().iter().filter(|p| p.is_file()) {
                    this.start_upload(&drop_key, path.clone(), None, cx);
                }
            }))
            .children(self.read_by_bots(&key))
            .children(
                (kind == FooterKind::Composer)
                    .then(|| self.slow_mode_line(&key))
                    .flatten(),
            )
            .child(bottom)
            .into_any_element();
        Some((kind, bottom))
    }

    /// How long until slow mode lets me write again; counts down by the call clock.
    fn slow_mode_line(&self, key: &ChannelKey) -> Option<AnyElement> {
        let left = {
            let store = self.core.store();
            view::slow_mode_left(store.instance(&key.0)?, key.1, now_ms())?
        };
        self.slow_mode_drawn.set(true);
        let secs = (left + 999) / 1000;
        let text = match (secs / 3600, secs / 60 % 60, secs % 60) {
            (0, 0, s) => format!("{s} s"),
            (0, m, s) => format!("{m}:{s:02}"),
            (h, m, s) => format!("{h}:{m:02}:{s:02}"),
        };
        Some(
            div()
                .px(px(20.))
                .pb(px(4.))
                .text_size(theme::caption_size())
                .text_color(theme::text_tertiary())
                .child(format!("Slow mode: you can write again in {text}"))
                .into_any_element(),
        )
    }

    pub(super) fn typing_line(&self, s: &InstanceStore, channel: Id) -> Option<String> {
        if !self.config.buffer.show_typing {
            return None;
        }
        let space = s.space_of(channel);
        let names: Vec<String> = s
            .typing(channel, now_ms())
            .into_iter()
            .map(|u| s.display_name(space, u))
            .collect();
        view::typing_text(&names)
    }

    pub(super) fn render_selection_bar(
        &self,
        key: &ChannelKey,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let what = if count == 1 {
            "1 message selected".to_owned()
        } else {
            format!("{count} messages selected")
        };
        let cancel_key = key.clone();
        let delete_key = key.clone();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(12.))
            .mx(px(16.))
            .mb(px(20.))
            .mt(px(8.))
            .px(px(12.))
            .py(px(8.))
            .rounded(theme::row_radius())
            .bg(theme::selected())
            .child(div().text_size(theme::body_size()).child(what))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::caption_size())
                    .text_color(theme::text_tertiary())
                    .child("Ctrl+click to add · Shift+click for a range"),
            )
            .child(
                crate::ui::Button::new("selection-cancel", "Cancel")
                    .on_click(move |this, _, cx| {
                        if let Some(view) = this.chats.get_mut(&cancel_key) {
                            view.clear_selection();
                        }
                        cx.notify();
                    })
                    .render(self, cx),
            )
            .child(
                crate::ui::Button::new("selection-delete", "Delete")
                    .danger()
                    .on_click(move |this, _, cx| {
                        // Only what still exists and I may still delete.
                        let selectable = selectable_messages(this, &delete_key.0, delete_key.1);
                        if let Some(view) = this.chats.get_mut(&delete_key) {
                            view.selected.retain(|id| selectable.contains(id));
                            let ids: Vec<Id> = view.selected.iter().copied().collect();
                            if !ids.is_empty() {
                                this.cancel_closing("confirm");
                                this.confirm = Some((
                                    Target::Messages(delete_key.0.clone(), delete_key.1, ids),
                                    Action::DeleteMessage,
                                ));
                            }
                        }
                        cx.notify();
                    })
                    .render(self, cx),
            )
            .into_any_element()
    }
}
