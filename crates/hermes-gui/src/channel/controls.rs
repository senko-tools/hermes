//! What can be pressed under a bot's message, and the note that a bot will get what is written.
//! The bot only says what is there: Hermes draws it.

use crate::ui::Named as _;
use hermes_client_core::proto::bots::{ButtonStyle, Control};

use super::message_parts::MessageDraw;
use super::*;
use crate::ui::ButtonKind;

/// How wide the buttons get before they wrap.
const WIDTH: f32 = 520.;
/// How much of a label shows, and of one that a host follows.
const LABEL_CHARS: usize = 50;
const LINK_LABEL_CHARS: usize = 24;
const HOST_CHARS: usize = 36;

/// Where a link leads: what is before an `@` in it is not the address.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let rest = &rest[..end];
    rest.rsplit_once('@').map_or(rest, |(_, host)| host)
}

/// At most `max` characters, so that a long text can't push what follows out of sight.
fn short(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars().take(max - 1).chain(['…']).collect()
}

/// A host's end says whose it is, so a long one loses its start.
fn short_host(host: &str) -> String {
    let count = host.chars().count();
    if count <= HOST_CHARS {
        return host.to_owned();
    }
    let end = host.chars().skip(count - HOST_CHARS + 1);
    ['…'].into_iter().chain(end).collect()
}

impl Shell {
    pub(super) fn message_controls(
        &self,
        d: &MessageDraw,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let controls = &d.msg.controls;
        if controls.is_empty() || d.hidden || d.s.blocked.contains(&d.msg.author.id) {
            return None;
        }
        let open = d.view.and_then(|v| v.choosing.as_ref());
        let open = open.filter(|(id, _)| *id == d.id).map(|(_, id)| id);
        let row = || div().flex().flex_wrap().gap(px(6.));
        let buttons: Vec<AnyElement> = (controls.iter().enumerate())
            .filter_map(|(n, control)| self.control(d, n, control, open, cx))
            .collect();
        let choices = controls.iter().find_map(|control| match control {
            Control::Choice { id, choices, .. } if Some(id) == open => Some((id, choices)),
            _ => None,
        });
        let choices = choices.map(|(id, choices)| {
            row()
                .pl(px(10.))
                .border_l_2()
                .border_color(theme::border())
                .children(choices.iter().enumerate().map(|(n, choice)| {
                    let (inst, channel, message) = (d.inst.clone(), d.channel, d.id);
                    let (id, picked) = (id.clone(), choice.clone());
                    crate::ui::Button::new(
                        format!("choice-{message}-{n}"),
                        short(choice, LABEL_CHARS),
                    )
                    .small()
                    .on_click(move |this, _, cx| {
                        this.choose_from(&inst, channel, message, None, cx);
                        let picked = Some(picked.clone());
                        this.press(inst.clone(), channel, message, id.clone(), picked, cx);
                    })
                    .render(self, cx)
                }))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pt(px(6.))
                .max_w(px(WIDTH))
                .child(row().children(buttons))
                .children(choices)
                .into_any_element(),
        )
    }

    fn control(
        &self,
        d: &MessageDraw,
        n: usize,
        control: &Control,
        open: Option<&String>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (inst, channel, message) = (d.inst.clone(), d.channel, d.id);
        let name = format!("control-{message}-{n}");
        // Until the bot has done what was pressed.
        let busy = |id: &str| d.s.is_pressed(channel, message, id);
        let label = |label: &str, busy: bool| match busy {
            true => format!("{} …", short(label, LABEL_CHARS)),
            false => short(label, LABEL_CHARS),
        };
        let element = match control {
            Control::Button {
                id,
                label: text,
                style,
            } => {
                let kind = match style {
                    ButtonStyle::Primary => ButtonKind::Primary,
                    ButtonStyle::Danger => ButtonKind::Danger,
                    ButtonStyle::Normal => ButtonKind::Secondary,
                };
                let (id, waits) = (id.clone(), busy(id));
                crate::ui::Button::new(name, label(text, waits))
                    .kind(kind)
                    .small()
                    .enabled(!waits)
                    .on_click(move |this, _, cx| {
                        this.press(inst.clone(), channel, message, id.clone(), None, cx);
                    })
                    .render(self, cx)
            }
            Control::Link { label, url } => {
                let to = url.clone();
                crate::ui::Button::new(name, {
                    let label = short(label, LINK_LABEL_CHARS);
                    format!("{label} · {}", short_host(host(url)))
                })
                .small()
                .on_click(move |this, _, cx| {
                    if let Err(err) = crate::open::url(&to) {
                        this.error(format!("Could not open the link: {err}"), cx);
                    }
                })
                .render(self, cx)
                .tip(url.clone())
            }
            Control::Choice {
                id, label: text, ..
            } => {
                let waits = busy(id);
                let shown = Some(id) == open;
                let arrow = if shown { "▴" } else { "▾" };
                // Pressing it again closes the list.
                let next = (!shown).then(|| id.clone());
                crate::ui::Button::new(name, format!("{} {arrow}", label(text, waits)))
                    .small()
                    .enabled(!waits)
                    .on_click(move |this, _, cx| {
                        this.choose_from(&inst, channel, message, next.clone(), cx);
                    })
                    .render(self, cx)
            }
            Control::Unknown => return None,
        };
        Some(element.into_any_element())
    }

    /// Opens or closes the list of a control.
    fn choose_from(
        &mut self,
        inst: &InstanceId,
        channel: Id,
        message: Id,
        id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.chats.get_mut(&(inst.clone(), channel)) {
            view.choosing = id.map(|id| (message, id));
            view.list.remeasure();
        }
        cx.notify();
    }

    fn press(
        &mut self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        id: String,
        choice: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let pressed = core.press_bot(&inst, channel, message, &id, choice).await;
                pressed.map_err(|err| (inst, err))
            },
            |this, result, _, cx| {
                if let Err((inst, err)) = result {
                    this.bot_error(&inst, &err, cx);
                }
            },
        );
    }

    /// Says which bots read the channel, for as long as they do.
    pub(super) fn read_by_bots(&self, key: &ChannelKey) -> Option<AnyElement> {
        let store = self.core.store();
        let readers = store.instance(&key.0)?.readers(key.1);
        let names: Vec<&str> = readers.iter().map(|b| b.user.name()).collect();
        let text = match names.as_slice() {
            [] => return None,
            [one] => format!("{one} is a bot and reads this channel."),
            several => format!("{} are bots and read this channel.", several.join(", ")),
        };
        Some(robot_line(text).px(px(20.)).pt(px(4.)).into_any_element())
    }

    /// Says which bots get the message that is being written, before it is sent.
    pub(super) fn bots_get_this(&self, key: &ChannelKey, text: &str) -> Option<AnyElement> {
        if !text.contains('@') {
            return None;
        }
        let store = self.core.store();
        let s = store.instance(&key.0)?;
        // Looking everyone up for a text is work, and this is asked for with every frame.
        if !s.has_bots(key.1) {
            return None;
        }
        let markup = view::resolve_mentions(s, key.1, text);
        let mut bots = hermes_client_core::bots::named_bots(s, key.1, &markup);
        // Those that read the channel get everything, which is said there.
        let readers = s.readers(key.1);
        bots.retain(|b| !readers.iter().any(|r| r.user.id == b.user.id));
        let names: Vec<&str> = bots.iter().map(|b| b.user.name()).collect();
        let note = match names.as_slice() {
            [] => return None,
            [one] => format!("{one} is a bot and will get this message."),
            several => format!("{} are bots and will get this message.", several.join(", ")),
        };
        Some(robot_line(note).px(px(8.)).into_any_element())
    }
}

fn robot_line(text: String) -> gpui_kit::Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .pb(px(4.))
        .text_size(theme::secondary_size())
        .text_color(theme::text_secondary())
        .child(assets::icon(assets::ROBOT, 16., theme::accent()))
        .child(div().min_w_0().truncate().child(text))
}

#[cfg(test)]
#[test]
fn a_link_says_where_it_really_leads() {
    assert_eq!(host("https://example.org/a?b"), "example.org");
    assert_eq!(host("https://example.org@evil.net/x"), "evil.net");
    assert_eq!(host("https://a.net?u=https://b.net/@c"), "a.net");
    assert_eq!(host("http://10.0.0.1:8080"), "10.0.0.1:8080");
    let long = format!("www.example.org.{}.evil.net", "a".repeat(60));
    assert!(short_host(&long).ends_with(".evil.net"));
    assert_eq!(short_host(&long).chars().count(), HOST_CHARS);
    assert_eq!(short("a long label", 6), "a lon…");
}
