//! Threads: the replies to one message, in a pane beside its channel's chat. A thread is a chat
//! like any other (`ChatView`, by the thread's ID), with its own draft and read mark; the pane
//! only adds the message it starts from.

use crate::ui::Named as _;
use hermes_client_core::proto::compat::features;
use hermes_client_core::proto::e2ee::MessageLock;
use hermes_client_core::proto::models::ChannelKind;

use super::message_parts::MessageDraw;
use super::*;
use crate::ui::HoverFill as _;

const CLOSING: &str = "thread-pane";
/// The chat beside the pane keeps at least this much room.
const CHAT_ROOM: f32 = 320.;
const NARROWEST: f32 = 260.;
/// The pane's default width, and what dragging allows.
pub const WIDTH: u16 = 380;
const WIDTHS: std::ops::RangeInclusive<f32> = 300. ..=640.;

/// The thread that shows, and the channel it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenThread {
    key: ChannelKey,
    parent: Id,
}

impl Shell {
    /// The thread beside the main window's chat.
    pub fn thread_pane(&self) -> Option<ChannelKey> {
        let thread = self.thread.as_ref()?;
        let parent = (thread.key.0.clone(), thread.parent);
        (self.open_channel()? == parent).then(|| thread.key.clone())
    }

    /// The chat the main window's keys and message box are for: the thread's, if I last wrote
    /// there, else the channel's.
    pub fn main_chat(&self) -> Option<ChannelKey> {
        self.thread_pane()
            .filter(|_| self.thread_has_box)
            .or_else(|| self.open_channel())
    }

    /// Shows a thread beside its channel, opening that first if another page shows.
    pub fn show_thread(
        &mut self,
        inst: InstanceId,
        id: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let parent = {
            let store = self.core.store();
            store.instance(&inst).map_or(id, |s| s.ruling_channel(id))
        };
        if parent == id {
            return;
        }
        if self.open_channel() != Some((inst.clone(), parent)) {
            self.select(inst.clone(), parent, window, cx);
        }
        let key = (inst, id);
        self.cancel_closing(CLOSING);
        if self.thread_pane().as_ref() != Some(&key) {
            self.leave_thread(cx);
            self.begin_visit(&key, window, cx);
            self.thread = Some(OpenThread {
                key: key.clone(),
                parent,
            });
            self.load_chat(key, cx);
        }
        self.thread_has_box = true;
        self.focus_composer = true;
        cx.notify();
    }

    /// Opens the thread of a message, starting it if there is none yet.
    pub fn open_thread(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        let from = inst.clone();
        self.run(
            cx,
            async move { core.open_thread(&from, channel, message).await },
            move |this, result, window, cx| match result {
                Ok(()) => this.show_thread(inst, message, window, cx),
                Err(err) => this.error(format!("could not open the thread: {err}"), cx),
            },
        );
    }

    /// Opens a message in a channel I don't know: a thread, from a search or my saved messages.
    pub(super) fn find_thread(
        &mut self,
        inst: InstanceId,
        thread: Id,
        message: Id,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        let from = inst.clone();
        self.run(
            cx,
            async move { core.find_thread(&from, thread).await },
            move |this, result, window, cx| match result {
                Ok(()) => this.jump_to(inst, thread, message, window, cx),
                Err(_) => this.info("This message isn't there any more.", cx),
            },
        );
    }

    pub fn close_thread(&mut self, cx: &mut Context<Self>) {
        self.thread_has_box = false;
        self.focus_composer = true;
        self.close_later(
            CLOSING,
            |this| {
                if let Some(thread) = this.thread.take() {
                    this.closed_thread = Some(thread.key);
                }
                this.update_visible_channels();
            },
            cx,
        );
    }

    /// Another chat opens, or another thread: what was written here waits as a draft.
    pub(super) fn leave_thread(&mut self, cx: &mut Context<Self>) {
        self.cancel_closing(CLOSING);
        self.thread_has_box = false;
        let left = self.thread.take().map(|t| t.key);
        for key in left.into_iter().chain(self.closed_thread.take()) {
            self.remember_draft(&key, cx);
        }
    }

    /// Lets go of a thread that is gone (deleted, or I left the server).
    pub fn sync_thread(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.closed_thread.take() {
            self.remember_draft(&key, cx);
        }
        let gone = self.thread.as_ref().is_some_and(|t| {
            let store = self.core.store();
            store
                .instance(&t.key.0)
                .is_none_or(|s| s.me.is_some() && s.channel(t.key.1).is_none())
        });
        if gone {
            self.leave_thread(cx);
            self.update_visible_channels();
        }
    }

    /// The pane's width where the page has `room`, if it shows.
    pub fn thread_width(&self, room: f32) -> Option<f32> {
        self.thread_pane()?;
        let wanted = f32::from(self.config.sidebar.thread_width);
        Some(wanted.min(room - CHAT_ROOM).max(NARROWEST))
    }

    pub fn drag_thread_edge(&mut self, width: f32) {
        self.config.sidebar.thread_width = width.clamp(*WIDTHS.start(), *WIDTHS.end()) as u16;
    }

    pub fn render_thread(&mut self, width: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (inst, id) = self.thread_pane()?;
        // Its buttons are the channel's too: a pointer over one is not over the other.
        self.hover_scope.set("thread-");
        let head = self.render_thread_head(&inst, id, cx);
        let chat = self.render_chat(inst.clone(), id, cx);
        let footer = self.render_chat_footer(inst, id, cx).map(|(_, f)| f);
        self.hover_scope.set("");
        let open = !crate::modal::closing(CLOSING);
        Some(
            div()
                .id("thread-pane")
                .relative()
                .flex_shrink_0()
                .h_full()
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .h_full()
                        .w(px(width))
                        .border_l_1()
                        .border_color(theme::border())
                        .child(head)
                        .child(div().relative().flex_1().min_h_0().w_full().child(chat))
                        .children(footer),
                )
                .child(self.render_thread_edge(cx))
                // Like the member list: it widens out of nothing, and narrows away.
                .with_spring(
                    "thread-width",
                    gpui_kit::SpringAnimation::new(theme::paced(theme::SPRING_SOFT))
                        .to(if open { 1. } else { 0. })
                        .from(0.),
                    move |d, t: f32| d.w(px(width * t.clamp(0., 1.))),
                )
                .into_any_element(),
        )
    }

    fn render_thread_edge(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("thread-edge")
            .occlude()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(6.))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, cx| {
                    if event.click_count >= 2 {
                        this.set_config(|c| c.sidebar.thread_width = WIDTH, cx);
                        return;
                    }
                    let width = f32::from(this.config.sidebar.thread_width);
                    this.resizing = Some((event.position.x.as_f32(), width));
                    this.resizing_thread = true;
                    cx.notify();
                }),
            )
    }

    /// What the thread is about: the message it starts from, which a click shows in its channel.
    fn render_thread_head(&self, inst: &InstanceId, id: Id, cx: &mut Context<Self>) -> AnyElement {
        let store = self.core.store();
        let s = store.instance(inst);
        let title = s
            .and_then(|s| Some(view::channel_title(s, s.channel(id)?)))
            .unwrap_or_default();
        let root = s.and_then(|s| {
            let m = s.thread_root(id)?;
            let space = s.space_of(id);
            let hidden = s.blocked.contains(&m.author.id)
                || !matches!(m.lock, MessageLock::Plain | MessageLock::Sealed);
            let text = if hidden {
                "A message you can't read here".to_owned()
            } else {
                let text = view::plain_text(s, space, &m.content, 300);
                if text.is_empty() {
                    hermes_client_core::files::summary(&m.attachments)
                } else {
                    text
                }
            };
            Some((s.author_name(space, m), text))
        });
        let parent = s.map_or(id, |s| s.ruling_channel(id));
        let jump = inst.clone();
        let mut capital = title.chars();
        let title: String = (capital.next().into_iter().flat_map(char::to_uppercase))
            .chain(capital)
            .collect();
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(assets::CHAT, 14., theme::text_secondary()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(
                        crate::ui::tip_button(
                            self,
                            "thread-close",
                            assets::CLOSE,
                            "Close the thread",
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_thread(cx))),
                    ),
            )
            .children(root.map(|(author, text)| {
                div()
                    .id("thread-root")
                    .flex()
                    .flex_col()
                    .pl(px(8.))
                    .py(px(2.))
                    .border_l_2()
                    .border_color(theme::accent())
                    .rounded(theme::radius_small())
                    .cursor_pointer()
                    .text_size(theme::secondary_size())
                    .hover_fill(self, theme::hover(), cx)
                    .child(div().font_weight(FontWeight::BOLD).truncate().child(author))
                    .child(
                        div()
                            .text_color(theme::text_secondary())
                            .line_clamp(3)
                            .child(text),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.jump_to(jump.clone(), parent, id, window, cx);
                    }))
            }))
            .into_any_element()
    }

    /// Under a message with replies: how many, since when, and whether some are new to me.
    pub(super) fn message_thread(
        &self,
        d: &MessageDraw,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let thread = d.msg.thread?;
        let (inst, channel, id) = (d.inst.clone(), d.channel, d.id);
        let new = d.s.unread(id) || d.s.mention_count(id) > 0;
        let last = thread
            .last_message_id
            .map(|last| time::ago(d.now as i64, last.timestamp_ms() as i64, self.utc_offset));
        Some(
            div()
                .flex()
                .pt(px(4.))
                .child(
                    div()
                        .id(SharedString::from(format!("thread-{id}")))
                        .named(
                            gpui_kit::Role::Button,
                            format!("Open the thread, {}", replies(thread.messages)),
                        )
                        .map(|d| {
                            crate::ui::quiet_tab_stop(
                                d,
                                self,
                                &SharedString::from(format!("thread-{id}")),
                                cx,
                            )
                        })
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(theme::radius_small())
                        .cursor_pointer()
                        .text_size(theme::secondary_size())
                        .hover_fill(self, theme::hover(), cx)
                        .child(icon(assets::CHAT, 14., theme::accent()))
                        .child(
                            div()
                                .text_color(theme::accent())
                                .when(new, |d| d.font_weight(FontWeight::BOLD))
                                .child(replies(thread.messages)),
                        )
                        .children(last.map(|last| {
                            div()
                                .text_size(theme::caption_size())
                                .text_color(theme::text_tertiary())
                                .child(format!("last {}", last.replace("Just now", "just now")))
                        }))
                        .children(
                            new.then(|| div().size(px(7.)).rounded_full().bg(theme::accent())),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_thread(inst.clone(), channel, id, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// Whether `channel`'s threads can be listed, and whether one has something new for me.
    pub fn threads_here(&self, inst: &InstanceId, channel: Id) -> Option<bool> {
        let store = self.core.store();
        let s = store.instance(inst)?;
        let text = s.channel(channel)?.kind == ChannelKind::Text;
        (text && s.has_feature(features::THREADS)).then(|| {
            s.threads_of(channel)
                .any(|t| s.unread(t.channel.id) || s.mention_count(t.channel.id) > 0)
        })
    }
}

/// `1 reply`, `12 replies`.
pub fn replies(count: u32) -> String {
    if count == 1 {
        "1 reply".to_owned()
    } else {
        format!("{count} replies")
    }
}
