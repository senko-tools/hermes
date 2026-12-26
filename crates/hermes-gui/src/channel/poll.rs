//! Polls: the card under the question, voting, and the form that makes one.

use crate::ui::Named as _;
use hermes_client_core::proto::api::NewPoll;
use hermes_client_core::proto::e2ee::MessageLock;
use hermes_client_core::proto::models::Poll;

use super::message_parts::MessageDraw;
use super::*;
use crate::ui::HoverFill as _;

/// How wide the card gets at most.
const WIDTH: f32 = 420.;

impl Shell {
    pub(super) fn message_poll(
        &self,
        d: &MessageDraw,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let poll = d.msg.poll.as_ref()?;
        if d.hidden || d.s.blocked.contains(&d.msg.author.id) {
            return None;
        }
        let closed = poll.closed(now_ms());
        let best = poll.votes.iter().copied().max().unwrap_or(0);
        let options = poll.options.iter().enumerate().map(|(n, text)| {
            let choice = u8::try_from(n).unwrap_or(u8::MAX);
            let votes = poll.votes.get(n).copied().unwrap_or(0);
            let share = votes as f32 / poll.voters.max(1) as f32;
            let mine = poll.mine.contains(&choice);
            let won = closed && best > 0 && votes == best;
            let fill = if mine {
                theme::accent_soft()
            } else {
                theme::selected()
            };
            let (inst, channel, id) = (d.inst.clone(), d.channel, d.id);
            let choices = after_click(poll, choice);
            div()
                .id(SharedString::from(format!("poll-{id}-{n}")))
                .relative()
                .overflow_hidden()
                .rounded(theme::row_radius())
                .border_1()
                .border_color(if mine {
                    theme::accent()
                } else {
                    theme::border()
                })
                // Before the text: the fill is drawn over what comes before it.
                .when(!closed, |d| d.hover_fill(self, theme::hover(), cx))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .bg(fill)
                        // Votes coming in move the bar.
                        .with_spring(
                            SharedString::from(format!("poll-share-{id}-{n}")),
                            gpui_kit::SpringAnimation::new(theme::paced(theme::SPRING_SOFT))
                                .to(share),
                            |d, share| d.w(gpui_kit::relative(share.clamp(0., 1.))),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .child(div().flex_shrink_0().size(px(16.)).when(mine, |d| {
                            d.child(assets::icon(assets::CHECK, 16., theme::accent()))
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .when(won, |d| d.font_weight(FontWeight::BOLD))
                                .child(SharedString::from(text.clone())),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(theme::secondary_size())
                                .text_color(theme::text_secondary())
                                .child(format!("{votes} · {:.0}%", share * 100.)),
                        ),
                )
                .when(!closed, |d| {
                    d.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.vote(inst.clone(), channel, id, choices.clone(), cx);
                        }))
                })
        });
        let people = match poll.voters {
            1 => "1 person voted".to_owned(),
            n => format!("{n} people voted"),
        };
        let end = match poll.closes_at {
            Some(_) if closed => Some("ended".to_owned()),
            Some(at) => Some(format!("ends {}", ends_in(at - now_ms()))),
            None => None,
        };
        let several = (poll.multiple && !closed).then(|| "choose as many as you like".to_owned());
        let line: Vec<String> = [Some(people), several, end].into_iter().flatten().collect();
        let footer = div()
            .id(SharedString::from(format!("poll-about-{}", d.id)))
            .text_size(theme::caption_size())
            .text_color(theme::text_tertiary())
            .tip(if d.msg.lock == MessageLock::Sealed {
                "People here see only the numbers. The server also knows who chose which \
                 option, but not what the options say."
            } else {
                "People here see only the numbers. The server also knows who chose what."
            })
            .child(line.join(" · "));
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pt(px(6.))
                .w_full()
                .max_w(px(WIDTH))
                .children(options)
                .child(footer)
                .into_any_element(),
        )
    }

    fn vote(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        choices: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        self.run(
            cx,
            async move { core.vote(&inst, channel, message, choices).await },
            |this, result, _, cx| {
                if let Err(err) = result {
                    this.error(format!("Could not vote: {err}"), cx);
                }
            },
        );
    }

    pub(super) fn end_poll(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        self.run(
            cx,
            async move { core.close_poll(&inst, channel, message).await },
            |this, result, _, cx| {
                if let Err(err) = result {
                    this.error(format!("Could not end the poll: {err}"), cx);
                }
            },
        );
    }

    /// Whether polls can be made where this message box writes.
    pub(super) fn can_poll(&self, key: &ChannelKey) -> bool {
        let store = self.core.store();
        let feature = hermes_client_core::proto::compat::features::POLLS;
        store
            .instance(&key.0)
            .is_some_and(|s| s.has_feature(feature))
    }

    /// Sends the poll of a filled-in form.
    pub fn send_poll(
        &mut self,
        key: ChannelKey,
        question: String,
        poll: NewPoll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let content = {
            let store = self.core.store();
            let s = store
                .instance(&key.0)
                .ok_or("You are not signed in here.")?;
            let content = view::resolve_mentions(s, key.1, &question);
            if let Some(refusal) = s.message_refusal(&content) {
                return Err(refusal);
            }
            content
        };
        let draft = Draft {
            content,
            poll: Some(poll),
            ..Draft::default()
        };
        self.core
            .send_message(&key.0, key.1, draft)
            .map_err(|err| err.to_string())?;
        self.sync_rows(&key);
        if let Some(view) = self.chats.get(&key) {
            crate::smooth_scroll::glide_to_end(view.list.clone(), window, cx);
        }
        Ok(())
    }
}

/// What I have chosen after pressing `choice`: pressing it again takes it back.
fn after_click(poll: &Poll, choice: u8) -> Vec<u8> {
    let mut mine = if poll.multiple {
        poll.mine.clone()
    } else {
        Vec::new()
    };
    if poll.mine.contains(&choice) {
        mine.retain(|&c| c != choice);
    } else {
        mine.push(choice);
    }
    mine
}

/// "in 3 hours", rounded to the nearest whole unit.
fn ends_in(left: i64) -> String {
    let minutes = (left.max(0) + 30_000) / 60_000;
    let (n, unit) = match minutes {
        0 => return "in less than a minute".to_owned(),
        1..60 => (minutes, "minute"),
        60..1440 => ((minutes + 30) / 60, "hour"),
        _ => ((minutes + 720) / 1440, "day"),
    };
    format!("in {n} {unit}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressing_an_option_chooses_or_takes_back() {
        let mut poll = Poll {
            votes: vec![0; 3],
            mine: vec![1],
            ..Poll::default()
        };
        assert_eq!(after_click(&poll, 2), [2]);
        assert!(after_click(&poll, 1).is_empty());
        poll.multiple = true;
        assert_eq!(after_click(&poll, 2), [1, 2]);
        assert!(after_click(&poll, 1).is_empty());
    }

    #[test]
    fn the_end_reads_naturally() {
        assert_eq!(ends_in(-5), "in less than a minute");
        assert_eq!(ends_in(60_000), "in 1 minute");
        assert_eq!(ends_in(3_599_000), "in 1 hour");
        assert_eq!(ends_in(86_400_000), "in 1 day");
        assert_eq!(ends_in(7 * 86_400_000), "in 7 days");
    }
}
