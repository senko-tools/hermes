//! My own bots: making one, its key, its name and picture (docs/bots.md).

use hermes_client_core::proto::bots::{BotProfile, OwnBot};
use hermes_client_core::proto::compat::features;
use hermes_client_core::{bots, e2ee::Zeroizing};

use super::*;
use crate::form::NewBotKey;
use crate::ui::ButtonKind;

/// What the page knows of my bots.
#[derive(Default)]
pub struct BotsPage {
    /// The account the list is of.
    inst: Option<InstanceId>,
    list: Remote<Vec<OwnBot>>,
    /// A key just made: it can be copied now, and never again.
    made: Option<MadeKey>,
    /// Counts the openings of the page; the timer of an older one stops.
    poll: u64,
}

/// How often the page asks which bots run.
const POLL: std::time::Duration = std::time::Duration::from_secs(5);

struct MadeKey {
    bot: Id,
    name: String,
    line: Zeroizing<String>,
}

/// "/roll [dice], /stats".
pub(crate) fn commands_line(bot: &BotProfile) -> String {
    let names: Vec<String> = bot.commands.iter().map(bots::usage).collect();
    match names.is_empty() {
        true => "none yet".to_owned(),
        false => names.join(", "),
    }
}

impl Shell {
    fn has_bots(&self, inst: &str) -> bool {
        let store = self.core.store();
        store
            .instance(inst)
            .is_some_and(|s| s.has_feature(features::BOTS))
    }

    pub(super) fn load_own_bots(&mut self, cx: &mut Context<Self>) {
        let Some(inst) = self.account_instance() else {
            return;
        };
        let known = self.has_bots(&inst);
        let Some(page) = &mut self.settings else {
            return;
        };
        if page.bots.inst.as_ref() != Some(&inst) {
            page.bots = BotsPage {
                inst: Some(inst.clone()),
                poll: page.bots.poll,
                ..BotsPage::default()
            };
        }
        if !known {
            return;
        }
        if !matches!(page.bots.list, Remote::Ready(_)) {
            page.bots.list = Remote::Loading;
        }
        let (core, from) = (self.core.clone(), inst.clone());
        self.run(
            cx,
            async move { core.own_bots(&from).await.map_err(|e| e.to_string()) },
            move |this, result, _, cx| {
                if let Some(page) = &mut this.settings
                    && page.bots.inst.as_ref() == Some(&inst)
                {
                    page.bots.list = match result {
                        Ok(list) => Remote::Ready(list),
                        // What is shown is better than an error that comes and goes.
                        Err(_) if matches!(page.bots.list, Remote::Ready(_)) => return,
                        Err(err) => Remote::Failed(err),
                    };
                }
                cx.notify();
            },
        );
    }

    /// The page follows bots that start and stop while it shows.
    pub(super) fn start_bots_poll(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &mut self.settings else {
            return;
        };
        page.bots.poll += 1;
        let poll = page.bots.poll;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let alive = this.update(cx, |this, cx| {
                    let page = this.settings.as_ref();
                    let showing = page.is_some_and(|p| p.tab == Tab::Bots && p.bots.poll == poll);
                    if showing && this.focused {
                        this.load_own_bots(cx);
                    }
                    showing
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// A bot has a new key: it is shown once.
    pub(crate) fn bot_key_made(&mut self, inst: &str, new: NewBotKey, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.settings
            && page.bots.inst.as_deref() == Some(inst)
        {
            page.bots.made = Some(MadeKey {
                bot: new.bot,
                name: new.name,
                line: new.line,
            });
            reset_page_scroll();
        }
        self.load_own_bots(cx);
        cx.notify();
    }

    /// A bot of mine changed, or is gone.
    pub(crate) fn own_bot_changed(&mut self, bot: Id, gone: bool, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.settings
            && gone
            && page.bots.made.as_ref().is_some_and(|m| m.bot == bot)
        {
            page.bots.made = None;
        }
        self.load_own_bots(cx);
    }

    fn set_bot_public(&mut self, inst: InstanceId, bot: Id, on: bool, cx: &mut Context<Self>) {
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.update_bot(&inst, bot, Some(on), Default::default())
                    .await
            },
            move |this, result, _, cx| {
                if let Err(err) = result {
                    this.error(err.to_string(), cx);
                }
                this.own_bot_changed(bot, false, cx);
            },
        );
    }

    /// The key that was just made, until it is put away.
    fn made_key(&self, made: &MadeKey, cx: &mut Context<Self>) -> AnyElement {
        let line = made.line.clone();
        // Only its start: whoever looks over a shoulder or at a picture of this can't use it.
        let start: String = made.line.chars().take(24).collect();
        group(
            &format!("The key of {}", made.name),
            vec![setting_below(
                "Copy it now: it isn't shown again",
                "Paste it where hermes-bot asks for it. Whoever has it is this bot. If someone else \
                 gets it, make a new one.",
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme::mono_font())
                            .text_size(theme::secondary_size())
                            .child(format!("{start}…")),
                    )
                    .child(
                        crate::ui::Button::new(
                            "bot-key-copy",
                            self.copy_label("bot-key-copy", "Copy key"),
                        )
                        .primary()
                        .on_click(move |this, _, cx| {
                            this.copy_from("bot-key-copy", line.to_string(), "Bot key", cx);
                        })
                        .render(self, cx),
                    )
                    .child(
                        crate::ui::Button::new("bot-key-done", "Done")
                            .on_click(|this, _, cx| {
                                if let Some(page) = &mut this.settings {
                                    page.bots.made = None;
                                }
                                cx.notify();
                            })
                            .render(self, cx),
                    ),
            )],
        )
    }

    fn own_bot_row(&self, inst: &InstanceId, bot: &OwnBot, cx: &mut Context<Self>) -> AnyElement {
        let id = bot.user.id;
        let state = match (bot.has_key, bot.online) {
            (false, _) => "has no key",
            (true, true) => "running",
            (true, false) => "not running",
        };
        let places = match bot.spaces {
            0 => "in no server yet".to_owned(),
            1 => "in 1 server".to_owned(),
            n => format!("in {n} servers"),
        };
        let button = |what: &str, label: &'static str| {
            crate::ui::Button::new(format!("bot-{what}-{id}"), label).small()
        };
        let (edit, key, delete, public) = (inst.clone(), inst.clone(), inst.clone(), inst.clone());
        let (picture, on) = (inst.clone(), bot.public);
        let (edited, name) = (bot.clone(), bot.user.name().to_owned());
        let delete_name = name.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .py(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(self.avatar(inst, Some(&bot.user), 40.))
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
                            .child(muted(format!(
                                "@{} · {state} · {places}",
                                bot.user.handle()
                            ))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        button("edit", "Edit")
                            .on_click(move |this, window, cx| {
                                this.open_form_edit_bot(edit.clone(), &edited, window, cx);
                            })
                            .render(self, cx),
                    )
                    .child(
                        button("picture", "Picture")
                            .on_click(move |this, _, cx| {
                                let purpose = crate::crop::CropFor::Bot(picture.clone(), id);
                                this.pick_picture(purpose, cx);
                            })
                            .render(self, cx),
                    )
                    .child(
                        button("key", "New bot key")
                            .on_click(move |this, window, cx| {
                                this.open_form_new_bot_key(key.clone(), id, &name, window, cx);
                            })
                            .render(self, cx),
                    )
                    .child(
                        button("delete", "Delete")
                            .danger()
                            .on_click(move |this, window, cx| {
                                this.open_form_delete_bot(
                                    delete.clone(),
                                    id,
                                    &delete_name,
                                    window,
                                    cx,
                                );
                            })
                            .render(self, cx),
                    ),
            )
            .child(setting_fit(
                "Others can add it",
                "Anyone here can add it to their server. Otherwise only you can.",
                crate::ui::switch(
                    self,
                    format!("bot-public-{id}"),
                    on,
                    true,
                    move |this, _, cx| this.set_bot_public(public.clone(), id, !on, cx),
                    cx,
                )
                .aria_label("Others can add it"),
            ))
            .into_any_element()
    }

    pub(super) fn tab_bots(&self, page: &SettingsPage, cx: &mut Context<Self>) -> AnyElement {
        let text = Some(
            "Bots answer commands, like /roll, in your servers. They run on a computer of yours, and \
             see only what is sent to them.",
        );
        let Some(inst) = self.account_instance() else {
            return page_body("Bots", text, vec![muted("Not signed in.")]);
        };
        let mut groups: Vec<AnyElement> = Vec::new();
        groups.extend(self.account_choice(cx));
        if !self.has_bots(&inst) {
            groups.push(muted("This server is too old for bots."));
            return page_body("Bots", text, groups);
        }
        groups.extend(page.bots.made.as_ref().map(|made| self.made_key(made, cx)));
        let make = inst.clone();
        let new = crate::ui::button(
            self,
            "bot-new",
            "New bot…",
            ButtonKind::Primary,
            true,
            move |this, window, cx| this.open_form_new_bot(make.clone(), window, cx),
            cx,
        )
        .into_any_element();
        let said = |text: String| div().py(px(12.)).child(muted(text)).into_any_element();
        let rows = match &page.bots.list {
            Remote::Idle | Remote::Loading => vec![said("Loading…".into())],
            Remote::Failed(err) => vec![said(format!("Could not load: {err}"))],
            Remote::Ready(list) if list.is_empty() => vec![said("None yet.".into())],
            Remote::Ready(list) => list
                .iter()
                .map(|bot| self.own_bot_row(&inst, bot, cx))
                .collect(),
        };
        groups.push(group_with("Your bots", new, rows));
        groups.push(group(
            "Help",
            vec![setting_fit(
                "Bot guide",
                "From an empty folder to a bot that answers, with examples.",
                crate::ui::Button::new("bot-guide", "Open")
                    .on_click(|this, _, cx| this.open_guide("bots.md", cx))
                    .render(self, cx),
            )],
        ));
        page_body("Bots", text, groups)
    }
}
