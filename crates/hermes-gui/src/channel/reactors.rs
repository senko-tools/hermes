//! Who reacted with an emoji, shown over its chip.

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{AnyView, App, Entity, Render};
use hermes_client_core::proto::compat::features;
use hermes_client_core::proto::models::{ReactedWith, ReactionSummary};

use super::*;

/// How many are named; the rest are counted.
const NAMED: usize = 10;

/// Who reacted to one message, as far as it is known.
pub struct Reactors {
    /// The reactions they were asked for with: others since mean asking again.
    asked_with: Vec<ReactionSummary>,
    /// `None` while the server is asked, or when it could not say.
    found: Option<Vec<ReactedWith>>,
}

/// The tooltip: it fills in when the answer comes while it is open.
struct ReactorsTip {
    shell: Entity<Shell>,
    inst: InstanceId,
    channel: Id,
    message: Id,
    emoji: String,
}

impl Render for ReactorsTip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = self.shell.read(cx);
        let text = shell.reactors_text(&self.inst, self.channel, self.message, &self.emoji);
        Tooltip::new(text).build(window, cx)
    }
}

impl Shell {
    pub(super) fn reactors_tip(
        &self,
        inst: &InstanceId,
        channel: Id,
        message: Id,
        emoji: &str,
        cx: &mut Context<Self>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let shell = cx.entity();
        let (inst, emoji) = (inst.clone(), emoji.to_owned());
        move |_, cx| {
            let ask = (shell.clone(), inst.clone());
            // Not here: the window is being drawn.
            cx.defer(move |cx| {
                let (shell, inst) = ask;
                shell.update(cx, |this, cx| this.ask_reactors(inst, channel, message, cx));
            });
            let tip = ReactorsTip {
                shell: shell.clone(),
                inst: inst.clone(),
                channel,
                message,
                emoji: emoji.clone(),
            };
            cx.new(|cx| {
                cx.observe(&tip.shell, |_, _, cx| cx.notify()).detach();
                tip
            })
            .into()
        }
    }

    fn reactions_now(&self, inst: &str, channel: Id, message: Id) -> Vec<ReactionSummary> {
        (self.core.store().instance(inst))
            .and_then(|s| Some(s.window(channel)?.get(message)?.reactions.clone()))
            .unwrap_or_default()
    }

    /// Asks who reacted, unless that is known for the reactions there are now.
    fn ask_reactors(&mut self, inst: InstanceId, channel: Id, message: Id, cx: &mut Context<Self>) {
        let knows =
            (self.core.store().instance(&inst)).is_some_and(|s| s.has_feature(features::REACTORS));
        let now = self.reactions_now(&inst, channel, message);
        let key = (inst.clone(), message);
        if !knows || self.reactors.get(&key).is_some_and(|r| r.asked_with == now) {
            return;
        }
        // Kept for what is pointed at, not for a whole evening.
        if self.reactors.len() > 200 {
            self.reactors.clear();
        }
        let asked = Reactors {
            asked_with: now,
            found: None,
        };
        self.reactors.insert(key.clone(), asked);
        let core = self.core.clone();
        self.run(
            cx,
            async move { core.reactors(&inst, channel, message).await },
            move |this, result, _, _| match result {
                Ok(found) => {
                    if let Some(asked) = this.reactors.get_mut(&key) {
                        asked.found = Some(found);
                    }
                }
                Err(err) => {
                    tracing::debug!("who reacted: {err}");
                    this.reactors.remove(&key);
                }
            },
        );
    }

    fn reactors_text(&self, inst: &str, channel: Id, message: Id, emoji: &str) -> String {
        let count = (self.reactions_now(inst, channel, message).iter())
            .find(|r| r.emoji == emoji)
            .map_or(0, |r| r.count as usize);
        let store = self.core.store();
        let who = (self.reactors.get(&(inst.to_owned(), message)))
            .and_then(|r| r.found.as_ref()?.iter().find(|r| r.emoji == emoji));
        let names: Vec<String> = match (store.instance(inst), who) {
            (Some(s), Some(who)) => {
                let (space, me) = (s.space_of(channel), s.me_id());
                (who.user_ids.iter().take(NAMED))
                    .map(|id| {
                        if Some(*id) == me {
                            "You".to_owned()
                        } else {
                            s.display_name(space, *id)
                        }
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        named(&names, count)
    }
}

/// "You, bob and 3 others"; only how many while nobody is known.
fn named(names: &[String], count: usize) -> String {
    let rest = count.saturating_sub(names.len());
    let others = |n: usize| {
        if n == 1 {
            "1 other".to_owned()
        } else {
            format!("{n} others")
        }
    };
    match (names, rest) {
        ([], 1) => "1 person".to_owned(),
        ([], n) => format!("{n} people"),
        ([one], 0) => one.clone(),
        ([first @ .., last], 0) => format!("{} and {last}", first.join(", ")),
        (names, n) => format!("{} and {}", names.join(", "), others(n)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn those_who_reacted_read_as_a_sentence() {
        let names = |n: &[&str]| n.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(named(&[], 1), "1 person");
        assert_eq!(named(&names(&["You"]), 1), "You");
        assert_eq!(named(&names(&["You", "bob"]), 2), "You and bob");
        assert_eq!(named(&names(&["a", "b", "c"]), 3), "a, b and c");
        assert_eq!(named(&names(&["a", "b"]), 3), "a, b and 1 other");
        assert_eq!(named(&names(&["a", "b"]), 9), "a, b and 7 others");
    }
}
