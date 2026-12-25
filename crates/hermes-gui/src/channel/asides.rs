//! What bots told me alone, above the message box: never sent to the channel, not kept.

use hermes_client_core::bots::{Aside, AsideState};

use super::*;

impl Shell {
    pub(super) fn render_asides(
        &self,
        inst: &InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let store = self.core.store();
        let s = store.instance(inst)?;
        let rows: Vec<AnyElement> = (s.asides.get(&channel)?.iter())
            .filter(|aside| aside.shows())
            .map(|aside| self.aside_row(inst, channel, s, aside, cx))
            .collect();
        if rows.is_empty() {
            return None;
        }
        let strip = div()
            .id("asides")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.))
            .max_h(px(240.))
            .overflow_y_scroll()
            .mx(px(16.))
            .my(px(4.))
            .children(rows);
        Some(strip.into_any_element())
    }

    fn aside_row(
        &self,
        inst: &InstanceId,
        channel: Id,
        s: &InstanceStore,
        aside: &Aside,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bot = s.bot(aside.bot).map(|b| &b.user);
        let name = bot.map_or("The bot", |b| b.name()).to_owned();
        let (text, note, copy) = match &aside.state {
            AsideState::Waiting => (format!("Waiting for {name}…"), aside.command.clone(), None),
            AsideState::Passed => return div().into_any_element(),
            AsideState::Silent => (
                format!("{name} did not answer."),
                aside.command.clone(),
                None,
            ),
            AsideState::Answered(text) => (
                text.clone(),
                format!("{} · only you can see this", aside.command),
                Some(text.clone()),
            ),
        };
        let quiet = copy.is_none();
        let call = aside.call.clone();
        let copy_id = format!("aside-copy-{call}");
        let from = inst.clone();
        div()
            .flex()
            .items_start()
            .gap(px(10.))
            .px(px(12.))
            .py(px(8.))
            .rounded(theme::row_radius())
            .border_1()
            .border_color(theme::border())
            .bg(theme::raised())
            .child(self.avatar(inst, bot, 24.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(theme::text_secondary())
                                    .child(name),
                            )
                            .child(crate::ui::tag("BOT"))
                            .child(div().min_w_0().truncate().child(note)),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .when(quiet, |d| d.text_color(theme::text_tertiary()))
                            .child(text),
                    ),
            )
            .children(copy.map(|text| {
                let label = self.copy_label(&copy_id, "Copy");
                crate::ui::Button::new(copy_id.clone(), label)
                    .small()
                    .on_click(move |this, _, cx| {
                        this.copy_quietly(copy_id.clone(), text.clone(), cx);
                    })
                    .render(self, cx)
            }))
            .child(
                crate::ui::Button::new(format!("aside-close-{call}"), "Dismiss")
                    .small()
                    .on_click(move |this, _, _| this.core.dismiss_aside(&from, channel, &call))
                    .render(self, cx),
            )
            .into_any_element()
    }
}
