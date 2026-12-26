//! The forms about bots: my own, and those of a server.

use hermes_client_core::e2ee::Zeroizing;
use hermes_client_core::proto::api::UpdateMeRequest;
use hermes_client_core::proto::bots::{BotProfile, Hears, OwnBot, SpaceBot};

use hermes_client_core::store::InstanceStore;

use super::*;
use crate::settings::bots_tab::commands_line;

/// What a bot can be allowed in a server, in words.
const RIGHTS: [(Permissions, &str, &str); 4] = [
    (
        Permissions::SEND_MESSAGES,
        "Write messages",
        "In every channel you can write in, also by itself. Without this it can only answer whoever \
         asked, privately.",
    ),
    (
        Permissions::KICK_MEMBERS,
        "Remove people",
        "Out of the server, or let them only read for a while. Only those you could.",
    ),
    (
        Permissions::BAN_MEMBERS,
        "Ban people",
        "Only those you could.",
    ),
    (
        Permissions::MANAGE_MESSAGES,
        "Delete messages",
        "Anyone's, in the channels it reads. Which those are is asked for on its own.",
    ),
];
const JOINS: (&str, &str) = ("Hear who joins and leaves", "To greet people, for example.");
const MODERATION: (&str, &str) = (
    "Hear of moderation",
    "Who removes, bans or times out whom, and why.",
);

/// What a bot may do and hears in a server, on one line.
pub fn allowed_line(bot: &SpaceBot) -> String {
    let rights = RIGHTS
        .iter()
        .filter(|(right, ..)| bot.effective.contains(*right))
        .map(|(_, label, _)| *label);
    let hears = [
        (bot.hears.joins, JOINS.0),
        (bot.hears.moderation, MODERATION.0),
    ];
    let hears = hears.into_iter().filter(|(on, _)| *on).map(|(_, l)| l);
    let all: Vec<String> = rights.chain(hears).map(str::to_lowercase).collect();
    if all.is_empty() {
        return "Can only answer whoever asks, privately".to_owned();
    }
    format!("Can {}", all.join(", "))
}

/// The channels a bot reads in a server, of those I see.
pub fn reads_line(s: &InstanceStore, bot: &SpaceBot) -> Option<String> {
    channel_names(s, &bot.reads)
}

/// The channels a bot should read but lacks the key of.
pub fn no_key_line(s: &InstanceStore, bot: &SpaceBot) -> Option<String> {
    channel_names(s, &bot.lacks_key)
}

fn channel_names(s: &InstanceStore, channels: &[Id]) -> Option<String> {
    let names: Vec<String> = (channels.iter())
        .filter_map(|id| s.channel(*id))
        .map(|c| format!("#{}", c.name.as_deref().unwrap_or("?")))
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// A key that was just made for a bot, on its way to the page that shows it once.
pub struct NewBotKey {
    pub bot: Id,
    pub name: String,
    pub line: Zeroizing<String>,
}

impl Shell {
    pub fn open_form_new_bot(
        &mut self,
        inst: InstanceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::NewBot(inst), "New bot", "Create").text(
            "A bot is an account of its own, always marked as a bot, with your name on its profile. \
             You get a key for the program that runs it.",
        );
        let fields = Self::fields(form, window, cx).text("Name", "e.g. dice", "");
        self.finish(fields);
    }

    pub fn open_form_edit_bot(
        &mut self,
        inst: InstanceId,
        bot: &OwnBot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let purpose = Purpose::EditBot {
            inst,
            bot: bot.user.id,
        };
        let form = Form::new(purpose, "Edit bot", "Save");
        let shown = bot.user.display_name.clone().unwrap_or_default();
        let fields = Self::fields(form, window, cx)
            .text("Display name", &bot.user.username, shown)
            .text(
                "About",
                "What it does",
                bot.about.clone().unwrap_or_default(),
            );
        self.finish(fields);
    }

    pub fn open_form_new_bot_key(
        &mut self,
        inst: InstanceId,
        bot: Id,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let purpose = Purpose::NewBotKey {
            inst,
            bot,
            name: name.to_owned(),
        };
        let form = Form::new(purpose, "New bot key", "Make a new key")
            .danger()
            .text(format!(
                "The key {name} has now stops working at once. It goes on when its program has the \
                 new one."
            ));
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub fn open_form_delete_bot(
        &mut self,
        inst: InstanceId,
        bot: Id,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::DeleteBot { inst, bot }, "Delete bot", "Delete")
            .danger()
            .text(format!(
                "{name} leaves every server and can't come back. What it wrote stays."
            ));
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub fn open_form_add_bot(
        &mut self,
        inst: InstanceId,
        space: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(Purpose::AddBot { inst, space }, "Add bot", "Next")
            .text("You see what it can do before it is added.");
        let fields = Self::fields(form, window, cx).text("Name", "e.g. dice#1234", "");
        self.finish(fields);
    }

    /// What `bot` may do in the server; `now` when it is in it already.
    pub fn open_form_allow_bot(
        &mut self,
        inst: InstanceId,
        space: Id,
        bot: &BotProfile,
        now: Option<(Permissions, Hears)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = bot.user.name();
        let title = match now {
            Some(_) => format!("Permissions of {name}"),
            None => format!("Add {name}?"),
        };
        let about = (bot.about.as_deref().map(str::trim))
            .filter(|a| !a.is_empty())
            .map_or(String::new(), |a| format!("“{a}”\n\n"));
        let text = format!(
            "{about}Made by {}. Commands: {}.\n\nIt gets the commands and messages people send to it, \
             and beyond that only what you tick. From now on you stand for it: it can never do more here than you.",
            bot.owner.handle(),
            commands_line(bot),
        );
        let purpose = Purpose::AllowBot {
            inst,
            space,
            bot: bot.user.id,
        };
        let submit = if now.is_some() { "Allow" } else { "Add" };
        let form = Form::new(purpose, title, submit).text(text);
        let mut fields = Self::fields(form, window, cx);
        // Only what every bot needs is ticked for one that is new here.
        let (rights, hears) = now.unwrap_or((Permissions::SEND_MESSAGES, Hears::default()));
        for (right, label, hint) in RIGHTS {
            fields = fields.check(label, hint, rights.contains(right));
        }
        fields = (fields.check(JOINS.0, JOINS.1, hears.joins)).check(
            MODERATION.0,
            MODERATION.1,
            hears.moderation,
        );
        self.finish(fields);
    }

    /// Which channels a bot reads. Asked for apart from everything else it may do.
    pub fn open_form_bot_reads(
        &mut self,
        inst: InstanceId,
        space: Id,
        bot: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = {
            let store = self.core.store();
            let Some(s) = store.instance(&inst) else {
                return;
            };
            let here = s.space_bots.get(&space).into_iter().flatten();
            let Some(here) = here.into_iter().find(|b| b.bot.user.id == bot) else {
                return;
            };
            let mut channels: Vec<_> = (s.spaces.get(&space).into_iter())
                .flat_map(|state| state.channels.values())
                .filter(|c| c.kind == ChannelKind::Text && s.channel_encrypted(c.id))
                .collect();
            channels.sort_by_key(|c| (c.position, c.id));
            let channels: Vec<(Id, String, bool)> = (channels.into_iter())
                .map(|c| {
                    let name = format!("#{}", c.name.as_deref().unwrap_or("?"));
                    (c.id, name, here.reads.contains(&c.id))
                })
                .collect();
            let name = here.bot.user.name().to_owned();
            (name, here.bot.owner.handle(), channels)
        };
        let (name, owner, channels) = found;
        let purpose = Purpose::BotReads {
            inst,
            bot,
            channels: channels.iter().map(|(id, _, on)| (*id, *on)).collect(),
        };
        let text = if channels.is_empty() {
            "There is no encrypted text channel here for it to read.".to_owned()
        } else {
            format!(
                "Everything written in the channels you tick goes to {name} from now on, and with \
                 it to whoever runs it: {owner}. It never gets what was written before. Everyone \
                 there sees that it reads, and it ends when you no longer manage this server."
            )
        };
        let form = Form::new(purpose, format!("What {name} reads"), "Save").text(text);
        let mut fields = Self::fields(form, window, cx);
        for (_, name, on) in &channels {
            fields = fields.check(name, "", *on);
        }
        self.finish(fields);
    }

    pub fn open_form_remove_bot(
        &mut self,
        inst: InstanceId,
        space: Id,
        bot: Id,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new(
            Purpose::RemoveBot { inst, space, bot },
            "Remove bot",
            "Remove",
        )
        .danger()
        .text(format!(
            "{name} leaves this server, and its commands with it. What it wrote stays."
        ));
        let fields = Self::fields(form, window, cx);
        self.finish(fields);
    }

    pub(super) fn submit_bot_form(
        &mut self,
        form: &Form,
        purpose: Purpose,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let core = self.core.clone();
        match purpose {
            Purpose::NewBot(inst) => {
                let name = form.required(0, "a name", cx)?;
                let from = inst.clone();
                self.run(
                    cx,
                    async move { core.create_bot(&from, &name).await },
                    move |this, result, _, cx| match result {
                        Ok((made, line)) => {
                            let new = NewBotKey {
                                bot: made.user.id,
                                name: made.user.name().to_owned(),
                                line,
                            };
                            this.bot_key_made(&inst, new, cx);
                            this.form_done(Ok("Bot made: copy its key".into()), cx);
                        }
                        Err(err) => {
                            // It may have been made, and only its key not.
                            this.own_bot_changed(Id(0), false, cx);
                            this.form_done(Err(err.to_string()), cx);
                        }
                    },
                );
            }
            Purpose::EditBot { inst, bot } => {
                let set = |text: String| Some(Some(text).filter(|t| !t.is_empty()));
                let profile = UpdateMeRequest {
                    display_name: set(form.value(0, cx)),
                    bio: set(form.value(1, cx)),
                    ..Default::default()
                };
                self.run(
                    cx,
                    async move { core.update_bot(&inst, bot, None, profile).await },
                    move |this, result, _, cx| {
                        this.own_bot_changed(bot, false, cx);
                        let said = result.map(|_| "Saved".to_owned());
                        this.form_done(said.map_err(|e| e.to_string()), cx);
                    },
                );
            }
            Purpose::NewBotKey { inst, bot, name } => {
                let from = inst.clone();
                self.run(
                    cx,
                    async move { core.new_bot_key(&from, bot).await },
                    move |this, result, _, cx| match result {
                        Ok(line) => {
                            this.bot_key_made(&inst, NewBotKey { bot, name, line }, cx);
                            this.form_done(Ok("New key made: copy it".into()), cx);
                        }
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::DeleteBot { inst, bot } => self.run(
                cx,
                async move { core.delete_bot(&inst, bot).await },
                move |this, result, _, cx| {
                    this.own_bot_changed(bot, result.is_ok(), cx);
                    let said = result.map(|()| "Bot deleted".to_owned());
                    this.form_done(said.map_err(|e| e.to_string()), cx);
                },
            ),
            Purpose::AddBot { inst, space } => {
                let name = form.required(0, "the bot's name", cx)?;
                let from = inst.clone();
                self.run(
                    cx,
                    async move { core.find_bot(&from, &name).await },
                    move |this, result, window, cx| match result {
                        Ok(bot) if !bot.addable => {
                            let why = "Only its owner can add this bot to a server.".to_owned();
                            this.form_done(Err(why), cx);
                        }
                        // Closed meanwhile: they changed their mind.
                        Ok(_) if this.form.is_none() || crate::modal::closing("form") => {}
                        Ok(bot) => this.open_form_allow_bot(inst, space, &bot, None, window, cx),
                        Err(err) => this.form_done(Err(err.to_string()), cx),
                    },
                );
            }
            Purpose::AllowBot { inst, space, bot } => {
                let rights = RIGHTS
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| form.checked(*i))
                    .fold(Permissions::empty(), |all, (_, (right, ..))| all | *right);
                let hears = Hears {
                    joins: form.checked(RIGHTS.len()),
                    moderation: form.checked(RIGHTS.len() + 1),
                };
                self.form_call(cx, async move {
                    let bot = (core.put_space_bot(&inst, space, bot, rights, hears)).await?;
                    Ok(format!("{} is in the server", bot.bot.user.name()))
                });
            }
            Purpose::BotReads {
                inst,
                bot,
                channels,
            } => {
                let changed: Vec<(Id, bool)> = (channels.into_iter().enumerate())
                    .map(|(i, (channel, before))| (channel, before, form.checked(i)))
                    .filter(|(_, before, now)| before != now)
                    .map(|(channel, _, now)| (channel, now))
                    .collect();
                self.form_call(cx, async move {
                    for (channel, reads) in changed {
                        if reads {
                            core.let_bot_read(&inst, channel, bot).await?;
                        } else {
                            core.stop_bot_reading(&inst, channel, bot).await?;
                        }
                    }
                    Ok("Saved".to_owned())
                });
            }
            Purpose::RemoveBot { inst, space, bot } => self.form_call(cx, async move {
                core.remove_space_bot(&inst, space, bot).await?;
                Ok("Bot removed".to_owned())
            }),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn every_right_a_bot_can_get_is_asked_for() {
    let all = RIGHTS.iter().fold(Permissions::empty(), |all, r| all | r.0);
    assert_eq!(all, hermes_client_core::proto::bots::GRANTABLE);
}
