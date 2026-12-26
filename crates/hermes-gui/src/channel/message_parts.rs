//! The parts of a drawn message: reply line, header, text, files, reactions, gutter and the
//! layers behind its row.

use crate::ui::Named as _;
use hermes_client_core::proto::e2ee::MessageLock;
use hermes_client_core::proto::models::ReactionSummary;

use super::scramble;
use super::*;
use crate::ui::HoverFill as _;

/// What every part of one message row needs to know.
pub(super) struct MessageDraw<'a> {
    pub s: &'a InstanceStore,
    pub inst: &'a InstanceId,
    pub channel: Id,
    pub m: &'a MessageRow,
    pub msg: &'a ChatMessage,
    pub view: Option<&'a ChatView>,
    pub space: Option<Id>,
    pub id: Id,
    /// Not readable on this device (yet): stand-ins say nothing about who wrote what.
    pub hidden: bool,
    /// The moment stand-ins are drawn as, and whether they hold still.
    pub now: u64,
    pub still: bool,
    pub compact: bool,
    pub time_text: String,
    /// The row's hover: its soft background and a grouped message's time follow it.
    pub row_key: SharedString,
    pub row_hot: bool,
}

impl Shell {
    /// The line above a reply: who it answers and a bit of what they said; a click jumps there.
    pub(super) fn message_reply(
        &self,
        d: &MessageDraw,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (s, inst, channel, id) = (d.s, d.inst, d.channel, d.id);
        let (now, still) = (d.now, d.still);
        let reply = d.m.reply.as_ref()?;
        let loaded = s.window(channel).and_then(|w| w.get(reply.id));
        let reply_hidden =
            d.hidden || loaded.is_some_and(|l| l.lock == MessageLock::NotForThisDevice);
        let (reply_author, excerpt) = if reply_hidden {
            (
                scramble::name(reply.id.0, now, still),
                scramble::text(reply.id.0, now, still),
            )
        } else {
            (reply.author.clone(), reply_text(loaded, &reply.excerpt))
        };
        let (jump_inst, reply_id) = (inst.clone(), reply.id);
        let reply_key = SharedString::from(format!("reply-{id}"));
        Some(
            div()
                .id(reply_key.clone())
                .named(gpui_kit::Role::Link, "Go to the message it answers")
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(theme::caption_size())
                .text_color(theme::text_tertiary())
                // A click jumps to it: its text brightens under the pointer.
                .on_hover(self.track_hover(reply_key.clone(), cx))
                .child(icon(assets::REPLY, 12., theme::text_tertiary()))
                .child(
                    div()
                        .text_color(theme::text_secondary())
                        .font_weight(FontWeight::MEDIUM)
                        .when(reply_hidden, |d| d.font_family(theme::stand_in_font()))
                        .child(reply_author),
                )
                .child({
                    let part = Part {
                        message: id,
                        index: selection::REPLY,
                    };
                    let (text, record) = self.selectable(inst, channel, part, excerpt, vec![]);
                    crate::ui::tint(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(text)
                            .child(record),
                        SharedString::from(format!("{reply_key}-text")),
                        self.is_hovered(&reply_key),
                        theme::text_tertiary(),
                        theme::text_secondary(),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if !this.selection.dragged {
                        this.jump_to(jump_inst.clone(), channel, reply_id, window, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    /// The header of a message that starts a group: its author, time and lock. Compact rows
    /// put the picture, name and lock in `head_line` and hand back the time for the gutter;
    /// the others get one line in `body`.
    pub(super) fn message_header(
        &self,
        d: &MessageDraw,
        body: &mut Vec<AnyElement>,
        head_line: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (s, inst, channel, msg, space, id) = (d.s, d.inst, d.channel, d.msg, d.space, d.id);
        let name = s.author_name(space, msg);
        let color = space
            .and_then(|sp| view::role_color(s, sp, msg.author.id))
            .map_or(theme::role_default(), theme::rgb_u32);
        let part = |index| Part { message: id, index };
        let (name, name_record) =
            self.selectable(inst, channel, part(selection::AUTHOR), name, vec![]);
        let (time, time_record) = self.selectable(
            inst,
            channel,
            part(selection::TIME),
            d.time_text.clone(),
            vec![],
        );
        let author = if msg.webhook {
            // Nobody's: no profile, no menu, and it says so.
            div()
                .flex()
                .items_baseline()
                .gap(px(6.))
                .child(
                    div()
                        .relative()
                        .text_size(theme::body_size())
                        .font_weight(FontWeight::MEDIUM)
                        .child(name)
                        .child(name_record),
                )
                .child(crate::ui::tag("webhook"))
                .into_any_element()
        } else if d.hidden {
            div()
                .text_size(theme::body_size())
                .font_weight(FontWeight::MEDIUM)
                .font_family(theme::stand_in_font())
                .text_color(theme::text_secondary())
                .child(scramble::name(id.0, d.now, d.still))
                .into_any_element()
        } else {
            let who = self.author_menu(
                div()
                    .id(SharedString::from(format!("author-{id}")))
                    .relative()
                    .cursor_pointer()
                    .text_size(theme::body_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .hover(|d| d.underline())
                    .child(name)
                    .child(name_record),
                inst,
                space,
                msg.author.id,
                cx,
            );
            match msg.author.bot {
                Some(_) => div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .child(who)
                    .child(crate::ui::tag("BOT"))
                    .into_any_element(),
                None => who.into_any_element(),
            }
        };
        // Under the pointer its time says the whole date, and when it was edited. An edited
        // message says so beside it (compact rows: after the text, see `edited_after_text`).
        let time_tip = time_tip(msg, self.utc_offset);
        let edited_here = !d.compact && msg.edited_at.is_some();
        let time = div()
            .id(SharedString::from(format!("time-{id}")))
            .flex()
            .items_baseline()
            .gap(px(4.))
            .text_size(theme::caption_size())
            .text_color(theme::text_tertiary())
            .child(div().relative().child(time).child(time_record))
            .when(edited_here, |d| d.child("·").child(EDITED))
            .tip(time_tip);
        let lock = message_lock(d);
        if d.compact {
            // Time, small picture, name and text on one line.
            if self.config.buffer.show_avatars {
                head_line.push(self.message_avatar(d, COMPACT_AVATAR, cx));
            }
            head_line.push(author);
            head_line.extend(lock);
            Some(time.into_any_element())
        } else {
            body.push(
                div()
                    .flex()
                    .gap(px(8.))
                    .items_baseline()
                    .child(author)
                    // "12:30 · edited · no key": the lock's word reads like the edited mark.
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(4.))
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(time)
                            .when_some(lock, |d, lock| d.child("·").child(lock)),
                    )
                    .into_any_element(),
            );
            None
        }
    }

    /// The author's picture at `size`: a click opens their profile. An unreadable message's is
    /// a blank one that says nothing about who wrote it.
    fn message_avatar(&self, d: &MessageDraw, size: f32, cx: &mut Context<Self>) -> AnyElement {
        if d.hidden {
            return self.avatar(d.inst, None, size);
        }
        if d.msg.webhook {
            return self.avatar(d.inst, Some(&d.msg.author), size);
        }
        // The user's current picture (the message keeps the one from when it was sent).
        let user = d.s.user(d.msg.author.id).unwrap_or(&d.msg.author);
        let avatar = self.avatar(d.inst, Some(user), size);
        self.author_menu(
            div()
                .id(SharedString::from(format!("avatar-{}", d.id)))
                .cursor_pointer()
                .child(avatar),
            d.inst,
            d.space,
            d.msg.author.id,
            cx,
        )
        .into_any_element()
    }

    /// The message's text blocks, a stand-in for one that cannot be read, or the hidden note of
    /// a blocked author; with the edited mark after the last of them.
    pub(super) fn message_texts(&self, d: &MessageDraw, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (s, msg, id) = (d.s, d.msg, d.id);
        let revealed = d.view.is_some_and(|v| v.revealed.contains(&id));
        let blocks = if s.blocked.contains(&msg.author.id) && !revealed {
            std::rc::Rc::new(vec![markup::Block::Text(vec![markup::Piece {
                text: "Message from someone you blocked. Click to show it.".to_owned(),
                link: Some(Link::Reveal),
                ..markup::Piece::default()
            }])])
        } else {
            self.cached_blocks(&msg.content, s, d.space)
        };
        let last = blocks.len().saturating_sub(1);
        let system = d.m.system;
        let mark_after_text = edited_after_text(msg, d.m, d.compact);
        let mut texts: Vec<AnyElement> = Vec::new();
        if d.hidden {
            texts.push(
                div()
                    .font_family(theme::stand_in_font())
                    .text_color(theme::text_tertiary())
                    .child(scramble::text(id.0, d.now, d.still))
                    .into_any_element(),
            );
        }
        for (i, block) in blocks.iter().cloned().enumerate().filter(|_| !d.hidden) {
            let edited = i == last && mark_after_text;
            texts.push(self.render_block(
                block, d.inst, d.channel, id, i, system, revealed, edited, cx,
            ));
        }
        // Files only: the mark stands where the text would be.
        if msg.content.is_empty() && mark_after_text {
            texts.push(
                div()
                    .text_size(theme::caption_size())
                    .text_color(theme::text_tertiary())
                    .child(EDITED)
                    .into_any_element(),
            );
        }
        texts
    }

    /// The message's files, then the card of its first link, each added to `body`.
    pub(super) fn message_files(
        &self,
        d: &MessageDraw,
        body: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        for (index, attachment) in d.msg.attachments.iter().enumerate() {
            let place = FilePlace {
                channel: d.channel,
                message: d.id,
                index,
            };
            // A file keeps a little more room from what is above it. When nothing is, the row's
            // own space holds it (`rows::padding`), so the highlight stays even.
            let after_something = !body.is_empty();
            // A row, so the file is only as wide as it looks: its hover and menu end with it.
            body.push(
                div()
                    .flex()
                    .min_w_0()
                    .when(after_something, |d| d.mt(px(crate::rows::FILE_SPACE)))
                    .child(self.render_attachment(d.inst, place, attachment, cx))
                    .into_any_element(),
            );
        }
        if !d.s.blocked.contains(&d.msg.author.id)
            && !d.hidden
            && let Some(card) = self.render_link_card(&d.msg.content, cx)
        {
            body.push(
                div()
                    .flex()
                    .min_w_0()
                    .mt(px(crate::rows::FILE_SPACE))
                    .child(card)
                    .into_any_element(),
            );
        }
    }

    /// The reaction chips under a message, if it has any it can show.
    pub(super) fn message_reactions(
        &self,
        d: &MessageDraw,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let id = d.id;
        // Messages and chips drawn before: a chip new on a message already shown pops in, one
        // only shown again (scrolled back into view) does not.
        let shown_before = {
            let mut seen = self.reactions_seen.borrow_mut();
            if seen.messages.len() > REACTIONS_SEEN_MAX {
                seen.messages.clear();
                seen.chips.clear();
            }
            !seen.messages.insert(id)
        };
        // An unreadable message's reactions are sealed with its key: none to show.
        if d.msg.reactions.is_empty() || d.hidden {
            return None;
        }
        let chips = d
            .msg
            .reactions
            .iter()
            .enumerate()
            .map(|(n, r)| self.reaction_chip(d, n, r, shown_before, cx));
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .pt(px(4.))
                .children(chips)
                .into_any_element(),
        )
    }

    /// One reaction chip: the emoji and its count; a click adds mine or takes it back.
    fn reaction_chip(
        &self,
        d: &MessageDraw,
        n: usize,
        r: &ReactionSummary,
        shown_before: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, channel) = (d.id, d.channel);
        let fresh_chip = self
            .reactions_seen
            .borrow_mut()
            .chips
            .insert((id, r.emoji.clone()))
            && shown_before;
        let (mine, emoji) = (r.me, r.emoji.clone());
        let (inst, emoji_id) = (
            d.inst.clone(),
            SharedString::from(format!("react-{id}-{n}")),
        );
        let chip = div()
            .id(emoji_id)
            .named(gpui_kit::Role::Button, format!("{} {}", r.count, r.emoji))
            .aria_toggled(mine.into())
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(2.))
            .rounded(px(10.))
            .border_1()
            .cursor_pointer()
            .text_size(theme::secondary_size())
            .when(!mine, |d| d.hover_fill(self, theme::hover(), cx))
            .child(self.emoji_face(d.inst, &r.emoji, 18.))
            .child(reaction_count(&format!("{id}-{}", r.emoji), r.count))
            .tooltip(self.reactors_tip(d.inst, channel, id, &r.emoji, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.react(inst.clone(), channel, id, emoji.clone(), !mine, cx);
            }))
            // Reacting or taking it back: the accent flows in or out.
            .with_spring(
                SharedString::from(format!("react-mine-{id}-{}", r.emoji)),
                gpui_kit::SpringAnimation::new(crate::theme::paced(crate::hover::HOVER_SPRING))
                    .to(mine),
                |d, phase| {
                    let t = phase.0.clamp(0., 1.);
                    d.bg(theme::mix(theme::sidebar(), theme::accent_soft(), t))
                        .border_color(theme::mix(theme::border(), theme::accent(), t))
                },
            );
        if fresh_chip {
            // New on a message already shown: it pops up into its place.
            div()
                .relative()
                .child(chip)
                .with_spring(
                    SharedString::from(format!("react-new-{id}-{}", r.emoji)),
                    gpui_kit::SpringAnimation::new(crate::theme::paced(theme::SPRING_POP))
                        .to(true)
                        .from(false),
                    |d, phase| {
                        d.opacity(phase.0.clamp(0., 1.))
                            .top(px(6. * (1. - phase.0)))
                    },
                )
                .into_any_element()
        } else {
            chip.into_any_element()
        }
    }

    /// The column left of the message: compact rows' time, the author's picture, or a grouped
    /// message's time that shows on hover.
    pub(super) fn message_gutter(
        &self,
        d: &MessageDraw,
        compact_time: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if d.compact {
            compact_time_slot(
                &d.time_text,
                compact_time,
                Some((d.row_key.clone(), d.row_hot)),
            )
        } else if !d.m.grouped && self.config.buffer.show_avatars {
            self.message_avatar(d, theme::AVATAR, cx)
        } else if d.m.grouped {
            // Always laid out and only made visible on hover, so hovering never resizes the row.
            let tip = time_tip(d.msg, self.utc_offset);
            let time = div()
                .id(SharedString::from(format!("gutter-time-{}", d.id)))
                .tip(tip)
                .pt(px(3.))
                .text_size(theme::caption_size())
                .text_color(rgba(0))
                .child(d.time_text.clone());
            super::hover_time(time, d.row_key.clone(), d.row_hot)
        } else {
            div().into_any_element()
        }
    }

    /// The layers behind a message's row: a flash when it was just edited, a glow when it was
    /// jumped to, the mention tint, or the hover background easing in and out.
    pub(super) fn message_backdrop(
        &self,
        row: gpui_kit::Stateful<gpui_kit::Div>,
        d: &MessageDraw,
        selected: bool,
        jumped: bool,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let (msg, id) = (d.msg, d.id);
        let highlight = d.m.mentions_me;
        row
            // Just edited while it shows: a soft flash says it changed.
            .when(
                msg.edited_at
                    .is_some_and(|at| (-500..1500).contains(&(hermes_client_core::now_ms() - at))),
                |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(theme::radius_small())
                            .with_animation(
                                SharedString::from(format!(
                                    "edited-flash-{id}-{}",
                                    msg.edited_at.unwrap_or_default()
                                )),
                                gpui_kit::Animation::new(std::time::Duration::from_millis(900))
                                    .with_easing(gpui_kit::ease_out_quint()),
                                |d, t| d.bg(theme::alpha(theme::accent_soft(), 1. - t)),
                            ),
                    )
                },
            )
            // The message jumped to glows, then fades back over the time it stays marked.
            .when(jumped && !selected, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme::radius_small())
                        .with_animation(
                            SharedString::from(format!("jumped-{id}")),
                            gpui_kit::Animation::new(HIGHLIGHT_FOR),
                            |d, t| {
                                // Full for the first half, then easing away.
                                let fade = ((t - 0.5) * 2.).clamp(0., 1.);
                                d.bg(theme::alpha(theme::selected(), 1. - fade * fade))
                            },
                        ),
                )
            })
            .when(highlight && !selected && !jumped, |d| {
                d.bg(theme::mention_soft())
                    .border_l_2()
                    .border_color(theme::accent())
            })
            // Under the pointer its background eases in and out instead of switching.
            .when(!selected && !jumped && !highlight, |row| {
                let hovered = d.row_hot && self.hovered_file != Some(id);
                row.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme::radius_small())
                        .with_spring(
                            d.row_key.clone(),
                            gpui_kit::SpringAnimation::new(crate::theme::paced(
                                crate::hover::HOVER_SPRING,
                            ))
                            .to(hovered),
                            |d, phase| {
                                d.bg(theme::alpha(theme::hover_soft(), phase.0.clamp(0., 1.)))
                            },
                        ),
                )
            })
    }
}

/// The message's lock mark, if its channel is encrypted; an unreadable one says why under the
/// pointer.
fn message_lock(d: &MessageDraw) -> Option<AnyElement> {
    let msg = d.msg;
    crate::encryption::lock_mark(
        msg.lock,
        d.s.channel_encrypted(d.channel)
            && msg.kind == hermes_client_core::proto::models::MessageKind::Default,
    )
    .map(|mark| {
        if d.hidden {
            // Why it cannot be read, under the pointer.
            let why = SharedString::from(msg.content.clone());
            mark.id(SharedString::from(format!("lock-{}", d.id)))
                .tip(why)
                .into_any_element()
        } else {
            mark.into_any_element()
        }
    })
}

/// The finished row as it comes in: someone else's message that just arrived fades in, rising
/// into place, and mine, just confirmed, brightens from the dimmed row it was while sending.
/// Only fresh ones: the list drops rows scrolled away, and an old one coming back must not
/// replay it.
pub(super) fn message_arrival(row: gpui_kit::Div, d: &MessageDraw) -> AnyElement {
    let id = d.id;
    let age = hermes_client_core::now_ms() - d.msg.created_at() as i64;
    let fresh = (-500..1500).contains(&age);
    let mine = d.s.me_id() == Some(d.msg.author.id);
    if fresh && !mine {
        row.relative()
            .with_animation(
                SharedString::from(format!("arrived-{id}")),
                gpui_kit::Animation::new(theme::fade() * 2).with_easing(gpui_kit::ease_out_quint()),
                |d, t| d.opacity(t).top(px(10. * (1. - t))),
            )
            .into_any_element()
    } else if fresh {
        // Mine, just confirmed: it brightens from the dimmed row it was while sending.
        row.with_animation(
            SharedString::from(format!("confirmed-{id}")),
            gpui_kit::Animation::new(theme::fade() * 2).with_easing(gpui_kit::ease_out_quint()),
            |d, t| d.opacity(0.6 + 0.4 * t),
        )
        .into_any_element()
    } else {
        row.into_any_element()
    }
}
