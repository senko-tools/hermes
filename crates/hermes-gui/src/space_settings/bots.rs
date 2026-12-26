//! The Bots tab: which bots are in the server, and what each may do (docs/bots.md).

use hermes_client_core::proto::bots::SpaceBot;

use super::*;
use crate::settings::bots_tab::commands_line;

impl Shell {
    pub(super) fn tab_bots_here(
        &self,
        page: &SpacePage,
        s: &InstanceStore,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (inst, space) = (page.inst.clone(), page.space);
        let add_inst = inst.clone();
        let add = crate::ui::button(
            self,
            "space-bot-add",
            "Add bot…",
            ButtonKind::Primary,
            true,
            move |this, window, cx| this.open_form_add_bot(add_inst.clone(), space, window, cx),
            cx,
        )
        .into_any_element();
        let text = Some(
            "A bot sees only the commands, button presses and messages sent to it, not what people \
             write to each other, unless you let it read a channel. It can't do more here than \
             whoever added it.",
        );
        let bots = s.space_bots.get(&space).map_or(&[][..], Vec::as_slice);
        if bots.is_empty() {
            let none = "No bots yet. To make one of your own: your settings, Bots.";
            return page_body_with("Bots", Some(add), text, vec![muted(none)]);
        }
        let rows = bots
            .iter()
            .map(|bot| self.space_bot_row(&inst, s, space, bot, cx))
            .collect();
        let rows = vec![group_card(rows).into_any_element()];
        page_body_with("Bots", Some(add), text, rows)
    }

    fn space_bot_row(
        &self,
        inst: &InstanceId,
        s: &InstanceStore,
        space: Id,
        here: &SpaceBot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bot = &here.bot;
        let id = bot.user.id;
        let less = here.permissions - here.effective;
        let by = format!(
            "Made by {} · added by {}",
            bot.owner.handle(),
            s.display_name(Some(space), here.added_by)
        );
        let (reading, change, remove) = (inst.clone(), inst.clone(), inst.clone());
        let (profile, name) = (bot.clone(), bot.user.name().to_owned());
        let now = (here.permissions, here.hears);
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .py(px(10.))
            .child(self.avatar(inst, Some(&bot.user), 36.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().min_w_0().truncate().child(name.clone()))
                            .child(crate::ui::tag("BOT")),
                    )
                    .child(muted(by))
                    .child(muted(format!("Commands: {}", commands_line(bot))))
                    .child(muted(crate::form::allowed_line(here)))
                    .children(crate::form::reads_line(s, here).map(|channels| {
                        div()
                            .text_size(theme::secondary_size())
                            .text_color(theme::accent())
                            .child(format!("Reads {channels}"))
                    }))
                    .children(crate::form::no_key_line(s, here).map(|channels| {
                        div()
                            .text_size(theme::secondary_size())
                            .text_color(theme::warning())
                            .child(format!(
                                "Did not get the newest key of {channels}, so it reads nothing \
                                 new there. Under Reading, turn the channel off, save, and turn \
                                 it on again."
                            ))
                    }))
                    .when(!less.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(theme::secondary_size())
                                .text_color(theme::warning())
                                .child(
                                    "Can do less than it was allowed: whoever added it lost those \
                                     rights or left. Allow it again to stand for it yourself.",
                                ),
                        )
                    }),
            )
            .child(crate::ui::button(
                self,
                format!("space-bot-reads-{id}"),
                "Reading…",
                ButtonKind::Secondary,
                true,
                move |this, window, cx| {
                    this.open_form_bot_reads(reading.clone(), space, id, window, cx);
                },
                cx,
            ))
            .child(crate::ui::button(
                self,
                format!("space-bot-allow-{id}"),
                "Permissions…",
                ButtonKind::Secondary,
                true,
                move |this, window, cx| {
                    this.open_form_allow_bot(
                        change.clone(),
                        space,
                        &profile,
                        Some(now),
                        window,
                        cx,
                    );
                },
                cx,
            ))
            .child(crate::ui::button(
                self,
                format!("space-bot-remove-{id}"),
                "Remove",
                ButtonKind::Secondary,
                true,
                move |this, window, cx| {
                    this.open_form_remove_bot(remove.clone(), space, id, &name, window, cx);
                },
                cx,
            ))
            .into_any_element()
    }
}
