//! Using bots, and owning them (docs/bots.md). A command is sealed to the bot's key, which the
//! bot's owner has to stand for; an answer only for me comes back the same way and stays in
//! memory.

use std::collections::BTreeMap;

use hermes_proto::api::UpdateMeRequest;
use hermes_proto::bots::{
    BotCallRequest, BotCommand, BotProfile, BotReplyEvent, CALL_TTL_MS, Call, CallBody,
    CommandOption, Control, CreateBotRequest, Hears, OptionKind, OwnBot, Person,
    PutSpaceBotRequest, Reply, ReplyBody, SetBotKeyRequest, SpaceBot, UpdateBotRequest,
};
use hermes_proto::compat::features;
use hermes_proto::e2ee::DeviceKeys;
use hermes_proto::id::Id;
use hermes_proto::models::ChannelKind;
use hermes_proto::permissions::Permissions;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::bot_key::BotKey;
use crate::core::{Core, CoreError, Result, now_ms, uuid_v4};
use crate::e2ee::{self, BotMail, Identity};
use crate::secure::{AccountKeys, DEVICES_MAX_AGE_MS};
use crate::store::{Changed, InstanceStore};
use crate::sync::LockAny;
use crate::view::Suggestion;

/// How long a bot has before it is said that it does not answer.
const ANSWER_MS: i64 = 15_000;
/// Private answers kept per channel.
const ASIDES_KEPT: usize = 20;
/// How often one call is given the letterbox again, when the channel's key changes meanwhile.
const LETTERBOX_AGAIN: u8 = 3;

/// A command of mine, or a press or a message that named a bot, and what the bot said to it for me
/// alone. Not kept over a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aside {
    pub call: String,
    pub bot: Id,
    /// What I typed or pressed.
    pub command: String,
    pub state: AsideState,
    pub at: i64,
    /// The button or list this is of, and its message.
    pub pressed: Option<(Id, String)>,
    /// Nothing shows while it waits: a press shows on the button, and a message is there itself.
    pub quiet: bool,
    letterbox_sent: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsideState {
    Waiting,
    Answered(String),
    Silent,
    /// It answered in the channel, or had nothing to say. More may come.
    Passed,
}

impl Aside {
    fn new(bot: Id, command: String) -> Aside {
        Aside {
            call: uuid_v4(),
            bot,
            command,
            state: AsideState::Waiting,
            at: now_ms(),
            pressed: None,
            quiet: false,
            letterbox_sent: 0,
        }
    }

    pub fn shows(&self) -> bool {
        match self.state {
            AsideState::Waiting => !self.quiet,
            AsideState::Passed => false,
            AsideState::Answered(_) | AsideState::Silent => true,
        }
    }
}

/// The bots people can use in `channel`, by name.
pub fn bots_in(store: &InstanceStore, channel: Id) -> Vec<&BotProfile> {
    let Some(c) = store.channel(channel) else {
        return Vec::new();
    };
    let mut found: Vec<&BotProfile> = match (c.kind, c.space_id) {
        (ChannelKind::Dm, _) => c
            .recipients
            .iter()
            .filter(|u| u.bot.is_some())
            .filter_map(|u| store.bot(u.id))
            .collect(),
        (ChannelKind::Text | ChannelKind::Thread, Some(space)) => store
            .space_bots
            .get(&space)
            .map_or_else(Vec::new, |all| all.iter().map(|b| &b.bot).collect()),
        _ => Vec::new(),
    };
    found.sort_by(|a, b| {
        a.user
            .username
            .cmp(&b.user.username)
            .then(a.user.id.cmp(&b.user.id))
    });
    found
}

/// The bot and command that `/name` or `/name@bot` means in `channel`. `Err` says why there is
/// none or that there are several; `Ok(None)` when no bot knows the name.
pub fn find_command<'a>(
    store: &'a InstanceStore,
    channel: Id,
    typed: &str,
) -> std::result::Result<Option<(&'a BotProfile, &'a BotCommand)>, String> {
    let typed = typed.to_lowercase();
    let (name, of) = match typed.split_once('@') {
        Some((name, bot)) => (name, Some(bot)),
        None => (typed.as_str(), None),
    };
    let bots = bots_in(store, channel);
    let of_it =
        |bot: &&BotProfile| of.is_none_or(|of| bot.user.username == of || bot.user.handle() == of);
    let found: Vec<_> = bots
        .into_iter()
        .filter(of_it)
        .filter_map(|bot| Some((bot, bot.commands.iter().find(|c| c.name == name)?)))
        .collect();
    match found.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        several => {
            let ways: Vec<String> = several
                .iter()
                .map(|(bot, _)| format!("/{name}@{}", bot.user.handle()))
                .collect();
            Err(format!(
                "Several bots have this command: {}",
                ways.join(", ")
            ))
        }
    }
}

/// The commands to offer while `/typed` is being written.
pub fn suggest(store: &InstanceStore, channel: Id, typed: &str) -> Vec<Suggestion> {
    let typed = typed.to_lowercase();
    let all: Vec<_> = bots_in(store, channel)
        .into_iter()
        .flat_map(|bot| bot.commands.iter().map(move |command| (bot, command)))
        .collect();
    all.iter()
        .filter(|(bot, command)| {
            format!("{}@{}", command.name, bot.user.handle()).starts_with(&typed)
        })
        .map(|(bot, command)| {
            let name = &command.name;
            let several = all.iter().filter(|(_, c)| c.name == *name).count() > 1;
            let what = match command.description.as_str() {
                "" => String::new(),
                text => format!("  {text}"),
            };
            Suggestion {
                label: format!("{}{what} · {}", usage(command), bot.user.name()),
                insert: match several {
                    true => format!("/{name}@{} ", bot.user.handle()),
                    false => format!("/{name} "),
                },
            }
        })
        .collect()
}

/// `/roll <sides> [times]`
pub fn usage(command: &BotCommand) -> String {
    let mut out = format!("/{}", command.name);
    for option in &command.options {
        let what = if option.choices.is_empty() {
            option.name.clone()
        } else {
            option.choices.join("|")
        };
        out += &match option.required {
            true => format!(" <{what}>"),
            false => format!(" [{what}]"),
        };
    }
    out
}

fn option_value(
    option: &CommandOption,
    text: &str,
    person: &dyn Fn(Id) -> Option<Person>,
) -> std::result::Result<Value, String> {
    let name = &option.name;
    match option.kind {
        OptionKind::User => (text.strip_prefix("<@").and_then(|t| t.strip_suffix('>')))
            .and_then(|id| person(id.parse().ok()?))
            .and_then(|person| serde_json::to_value(person).ok())
            .ok_or_else(|| format!("{name} has to be someone here, like @name")),
        OptionKind::Text => Ok(Value::from(text)),
        OptionKind::Number => text
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| match n.fract() == 0.0 && n.abs() < 9e15 {
                true => Value::from(n as i64),
                false => Value::from(n),
            })
            .ok_or_else(|| format!("{name} has to be a number")),
        OptionKind::YesNo => match text.to_lowercase().as_str() {
            "yes" | "y" | "true" | "on" | "1" => Ok(Value::from(true)),
            "no" | "n" | "false" | "off" | "0" => Ok(Value::from(false)),
            _ => Err(format!("{name} has to be yes or no")),
        },
        OptionKind::Choice => option
            .choices
            .iter()
            .find(|c| c.to_lowercase() == text.to_lowercase())
            .map(|c| Value::from(c.as_str()))
            .ok_or_else(|| format!("{name} is one of: {}", option.choices.join(", "))),
    }
}

/// Takes the next word, or what is between quotes, off `rest`.
fn next_word<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let text = rest.trim_start();
    if text.is_empty() {
        return None;
    }
    let (word, after) = match text.strip_prefix('"').and_then(|t| t.split_once('"')) {
        Some(quoted) => quoted,
        None => text.split_once(char::is_whitespace).unwrap_or((text, "")),
    };
    *rest = after.trim_start();
    Some(word)
}

/// What was typed after a command, as its options in order. The last one takes the rest of the
/// line if it is a text; `"two words"` go together anywhere. `person` finds someone of the chat;
/// mentions are markup by now ([`crate::view::resolve_mentions`]).
pub fn parse_options(
    command: &BotCommand,
    typed: &str,
    person: &dyn Fn(Id) -> Option<Person>,
) -> std::result::Result<BTreeMap<String, Value>, String> {
    let mut rest = typed.trim();
    let mut out = BTreeMap::new();
    for (i, option) in command.options.iter().enumerate() {
        let last = i + 1 == command.options.len();
        let whole = last && option.kind == OptionKind::Text && !rest.starts_with('"')
            || last && option.kind == OptionKind::Choice;
        let word = if whole {
            Some(std::mem::take(&mut rest).trim_matches('"')).filter(|w| !w.is_empty())
        } else {
            next_word(&mut rest)
        };
        match word {
            Some(word) => {
                out.insert(option.name.clone(), option_value(option, word, person)?);
            }
            None if option.required => return Err(format!("Usage: {}", usage(command))),
            None => break,
        }
    }
    if !rest.is_empty() {
        return Err(format!("Usage: {}", usage(command)));
    }
    Ok(out)
}

/// [`parse_options`] with the people of `channel`.
pub fn options_for(
    store: &InstanceStore,
    channel: Id,
    command: &BotCommand,
    typed: &str,
) -> std::result::Result<BTreeMap<String, Value>, String> {
    let typed = crate::view::resolve_mentions(store, channel, typed);
    let person = |id: Id| {
        let c = store.channel(channel)?;
        let user = match c.space_id {
            Some(space) => &store.spaces.get(&space)?.members.get(&id)?.user,
            None => c.recipients.iter().find(|u| u.id == id)?,
        };
        Some(Person {
            id,
            name: user.name().to_owned(),
            username: user.handle(),
        })
    };
    parse_options(command, &typed, &person)
}

/// The bots that get a message with this text, because it names them.
pub fn named_bots<'a>(store: &'a InstanceStore, channel: Id, markup: &str) -> Vec<&'a BotProfile> {
    // In a direct message the bot gets everything anyway.
    if store.channel(channel).is_none_or(|c| c.kind.is_private()) {
        return Vec::new();
    }
    let named = hermes_proto::markup::extract_mentions(markup).users;
    let mut bots = bots_in(store, channel);
    bots.retain(|b| named.contains(&b.user.id));
    bots
}

fn unsealed(err: impl std::fmt::Display) -> CoreError {
    CoreError::Encryption(format!("Could not encrypt: {err}"))
}

impl InstanceStore {
    /// Whether any bot is in the server of this channel.
    pub fn has_bots(&self, channel: Id) -> bool {
        let space = self.channel(channel).and_then(|c| c.space_id);
        space.is_some_and(|space| self.space_bots.get(&space).is_some_and(|b| !b.is_empty()))
    }

    /// A bot I have heard of: in a server of mine, or that I write with.
    pub fn bot(&self, bot: Id) -> Option<&BotProfile> {
        self.space_bots
            .values()
            .flatten()
            .map(|b| &b.bot)
            .chain(self.dm_bots.values())
            .find(|b| b.user.id == bot)
    }

    pub fn is_bot(&self, user: Id) -> bool {
        self.user(user).is_some_and(|u| u.bot.is_some()) || self.bot(user).is_some()
    }

    /// The bots that get everything written in `channel`; a thread is read with the channel it
    /// is in.
    pub fn readers(&self, channel: Id) -> Vec<&BotProfile> {
        let channel = self.ruling_channel(channel);
        let space = self.channel(channel).and_then(|c| c.space_id);
        let here = space.and_then(|space| self.space_bots.get(&space));
        (here.into_iter().flatten())
            .filter(|b| b.reads.contains(&channel))
            .map(|b| &b.bot)
            .collect()
    }

    fn aside(&mut self, call: &str) -> Option<(Id, &mut Aside)> {
        self.asides
            .iter_mut()
            .find_map(|(channel, all)| Some((*channel, all.iter_mut().find(|a| a.call == call)?)))
    }

    /// A bot has written in the channel: that was its answer to what I asked there last.
    /// Whether a button waits for its bot.
    pub fn is_pressed(&self, channel: Id, message: Id, id: &str) -> bool {
        self.asides.get(&channel).is_some_and(|all| {
            all.iter().any(|a| {
                a.state == AsideState::Waiting
                    && (a.pressed.as_ref()).is_some_and(|(m, i)| *m == message && i == id)
            })
        })
    }

    pub(crate) fn bot_wrote(&mut self, channel: Id, bot: Id) {
        if let Some(all) = self.asides.get_mut(&channel)
            && let Some(aside) = all
                .iter_mut()
                .find(|a| a.bot == bot && a.state == AsideState::Waiting)
        {
            aside.state = AsideState::Passed;
        }
    }
}

impl Core {
    /// What the bots of a server are and can do. Servers without any are not asked.
    pub(crate) fn spawn_bots(&self, inst: &str, space: Id) {
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            match rest.space_bots(space).await {
                Ok(bots) => {
                    core.with_store(&inst, |s| s.space_bots.insert(space, bots));
                    core.changed(&inst, [Changed::Bots]);
                }
                Err(err) => tracing::warn!("loading bots of {space}: {err}"),
            }
        });
    }

    /// The bots of every server that has some, and those I write with.
    pub(crate) fn load_bots(&self, inst: &str) {
        let (spaces, alone) = {
            let store = self.store();
            let Some(s) = store
                .instance(inst)
                .filter(|s| s.has_feature(features::BOTS))
            else {
                return;
            };
            let spaces: Vec<Id> = s
                .spaces
                .iter()
                .filter(|(_, space)| {
                    !space.members_loaded || space.members.values().any(|m| m.user.bot.is_some())
                })
                .map(|(id, _)| *id)
                .collect();
            let alone: Vec<Id> = s
                .dms
                .values()
                .flat_map(|c| &c.recipients)
                .filter(|u| u.bot.is_some())
                .map(|u| u.id)
                .collect();
            (spaces, alone)
        };
        for space in spaces {
            self.spawn_bots(inst, space);
        }
        for bot in alone {
            self.spawn_dm_bot(inst, bot);
        }
    }

    pub(crate) fn spawn_dm_bot(&self, inst: &str, bot: Id) {
        let Ok(rest) = self.rest(inst) else {
            return;
        };
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            if let Ok(found) = rest.bot(&bot.to_string()).await {
                core.with_store(&inst, |s| s.dm_bots.insert(bot, found));
                core.changed(&inst, [Changed::Bots]);
            }
        });
    }

    /// The keys to seal to for a bot: those its owner stands for. The server cannot put one of
    /// its own there without the owner's device.
    pub(crate) async fn bot_devices(
        &self,
        inst: &str,
        keys: &AccountKeys,
        bot: Id,
        owner: Id,
    ) -> Result<Vec<DeviceKeys>> {
        let mut stranger = false;
        for max_age in [DEVICES_MAX_AGE_MS, 0] {
            self.fetch_devices(inst, keys, &[bot, owner], max_age)
                .await?;
            let live = keys.directory.lock_any().live_devices(bot);
            stranger = false;
            let vouched: Vec<DeviceKeys> = live
                .into_iter()
                .filter(|device| {
                    let by = (device.vouch.as_ref()).and_then(|v| keys.known_device(owner, &v.by));
                    let Some(by) = by.filter(|by| e2ee::bot_is_vouched(owner, bot, device, by))
                    else {
                        return false;
                    };
                    // A new device of the owner may be one the server made up.
                    let known = keys.is_familiar(owner, &by.device_id);
                    stranger |= !known;
                    known
                })
                .collect();
            if !vouched.is_empty() {
                return Ok(vouched);
            }
        }
        if stranger {
            let name = (self.store().instance(inst))
                .map_or_else(|| owner.to_string(), |s| s.display_name(None, owner));
            return Err(CoreError::NewOwnerDevice { owner, name });
        }
        Err(CoreError::Encryption(
            "This bot's key is not confirmed by its owner, so nothing was sent. Its owner can \
             give it a new key in Settings, Bots."
                .to_owned(),
        ))
    }

    async fn call_bot(
        &self,
        inst: &str,
        channel: Id,
        bot: Id,
        call: &str,
        what: Call,
    ) -> Result<()> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let (owner, private) = {
            let store = self.store();
            let s = store.instance(inst).ok_or(CoreError::NotSignedIn)?;
            let owner = (s.bot(bot).map(|b| b.owner.id))
                .ok_or_else(|| CoreError::Refused("This bot is not here any more".into()))?;
            (
                owner,
                s.channel(channel).is_some_and(|c| c.kind.is_private()),
            )
        };
        let devices = self.bot_devices(inst, &keys, bot, owner).await?;
        let letterbox = if private {
            None
        } else {
            let keys_of = self.ruling_channel(inst, channel);
            let (epoch, key) = self.key_for_sending(inst, &keys, keys_of).await?;
            Some(e2ee::letterbox(&key, channel, epoch))
        };
        let body = CallBody {
            call: call.to_owned(),
            at: self.server_now(inst),
            what,
            letterbox,
        };
        let sealed = e2ee::seal_bot_mail(
            &keys.identity,
            BotMail::Call,
            keys.me,
            bot,
            channel,
            &devices,
            &body,
        )
        .map_err(unsealed)?;
        let req = BotCallRequest {
            call: call.to_owned(),
            sealed,
        };
        Ok(self.rest(inst)?.call_bot(channel, bot, &req).await?)
    }

    /// Uses a bot's command. What it answers comes as a message, or in [`InstanceStore::asides`].
    pub async fn use_command(
        &self,
        inst: &str,
        channel: Id,
        bot: Id,
        name: &str,
        options: BTreeMap<String, Value>,
        typed: &str,
    ) -> Result<()> {
        let what = Call::Command {
            name: name.to_owned(),
            options,
        };
        let aside = Aside::new(bot, typed.to_owned());
        self.ask_bot(inst, channel, aside, what).await
    }

    /// Presses what is under a bot's message, or picks `choice` from a list there.
    pub async fn press_bot(
        &self,
        inst: &str,
        channel: Id,
        message: Id,
        id: &str,
        choice: Option<String>,
    ) -> Result<()> {
        let gone = || CoreError::Refused("This is not there any more".into());
        let (bot, label) = {
            let store = self.store();
            let s = store.instance(inst).ok_or(CoreError::NotSignedIn)?;
            if s.is_pressed(channel, message, id) {
                return Ok(());
            }
            let m = (s.window(channel).and_then(|w| w.get(message))).ok_or_else(gone)?;
            let label = m.controls.iter().find_map(|c| match c {
                Control::Button { id: i, label, .. } if i == id => Some(label.clone()),
                Control::Choice {
                    id: i,
                    label,
                    choices,
                } if i == id => {
                    let picked = choice.as_ref().filter(|c| choices.contains(c))?;
                    Some(format!("{label}: {picked}"))
                }
                _ => None,
            });
            (m.author.id, label.ok_or_else(gone)?)
        };
        let aside = Aside {
            pressed: Some((message, id.to_owned())),
            quiet: true,
            ..Aside::new(bot, label)
        };
        let what = Call::Press {
            message,
            id: id.to_owned(),
            choice,
        };
        self.ask_bot(inst, channel, aside, what).await
    }

    /// Passes a message of mine on to the bots it names; only this one.
    pub(crate) fn tell_named_bots(&self, inst: &str, channel: Id, message: Id, text: &str) {
        let bots: Vec<Id> = {
            let store = self.store();
            let Some(s) = store.instance(inst) else {
                return;
            };
            let bots = named_bots(s, channel, text);
            bots.iter().map(|b| b.user.id).collect()
        };
        for bot in bots {
            let (core, inst) = (self.clone(), inst.to_owned());
            let text = text.to_owned();
            tokio::spawn(async move {
                let aside = Aside {
                    quiet: true,
                    ..Aside::new(bot, "your message".to_owned())
                };
                let mut silent = aside.clone();
                let what = Call::Mention { message, text };
                if let Err(err) = core.ask_bot(&inst, channel, aside, what).await {
                    tracing::info!("a bot that was named did not get it: {err}");
                    silent.state = AsideState::Silent;
                    core.add_aside(&inst, channel, silent);
                }
            });
        }
    }

    fn add_aside(&self, inst: &str, channel: Id, aside: Aside) {
        self.with_store(inst, |s| {
            let all = s.asides.entry(channel).or_default();
            all.push(aside);
            let extra = all.len().saturating_sub(ASIDES_KEPT);
            all.drain(..extra);
        });
        self.changed(inst, [Changed::Asides(channel)]);
    }

    async fn ask_bot(&self, inst: &str, channel: Id, aside: Aside, what: Call) -> Result<()> {
        let (call, bot) = (aside.call.clone(), aside.bot);
        self.add_aside(inst, channel, aside);
        if let Err(err) = self.call_bot(inst, channel, bot, &call, what).await {
            self.dismiss_aside(inst, channel, &call);
            return Err(err);
        }
        let (core, inst) = (self.clone(), inst.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ANSWER_MS as u64)).await;
            core.with_store(&inst, |s| {
                if let Some((_, aside)) = s.aside(&call)
                    && aside.state == AsideState::Waiting
                {
                    aside.state = AsideState::Silent;
                }
            });
            core.changed(&inst, [Changed::Asides(channel)]);
        });
        Ok(())
    }

    pub fn dismiss_aside(&self, inst: &str, channel: Id, call: &str) {
        self.with_store(inst, |s| {
            if let Some(all) = s.asides.get_mut(&channel) {
                all.retain(|a| a.call != call);
            }
        });
        self.changed(inst, [Changed::Asides(channel)]);
    }

    /// An answer only for me. One that does not open, or to nothing I asked, is dropped.
    pub(crate) async fn bot_replied(&self, inst: &str, event: BotReplyEvent) {
        let Some(keys) = self.account_keys(inst) else {
            return;
        };
        let asked = self.with_store(inst, |s| {
            let (channel, aside) = s.aside(&event.call)?;
            (channel == event.channel_id && aside.bot == event.bot_id).then_some(aside.at)
        });
        let Some(at) = asked.flatten() else {
            return;
        };
        let device = self
            .device_of(inst, &keys, event.bot_id, &event.sealed.device)
            .await;
        let Ok(Some(sender)) = device else {
            return;
        };
        let opened: std::result::Result<ReplyBody, _> = e2ee::open_bot_mail(
            &keys.identity,
            BotMail::Reply,
            event.bot_id,
            keys.me,
            event.channel_id,
            &sender,
            &event.sealed,
        );
        let body = match opened {
            Ok(body) if body.call == event.call => body,
            Ok(_) => return,
            Err(err) => {
                tracing::warn!("a bot's answer did not open: {err}");
                return;
            }
        };
        match body.what {
            Reply::Text { text } => {
                self.with_store(inst, |s| {
                    if let Some((_, aside)) = s.aside(&event.call) {
                        aside.state = AsideState::Answered(text);
                    }
                });
                self.changed(inst, [Changed::Asides(event.channel_id)]);
            }
            Reply::Done => {
                self.with_store(inst, |s| {
                    if let Some((_, aside)) = s.aside(&event.call)
                        && !matches!(aside.state, AsideState::Answered(_))
                    {
                        aside.state = AsideState::Passed;
                    }
                });
                self.changed(inst, [Changed::Asides(event.channel_id)]);
            }
            Reply::NeedsLetterbox => {
                let again = self.with_store(inst, |s| {
                    let (_, aside) = s.aside(&event.call)?;
                    aside.letterbox_sent += 1;
                    Some(aside.letterbox_sent <= LETTERBOX_AGAIN)
                });
                if again.flatten() != Some(true) || now_ms() - at > CALL_TTL_MS {
                    return;
                }
                // What this device thinks the current key is may be what is out of date.
                self.forget_channel_state(inst, event.channel_id);
                let (channel, bot) = (event.channel_id, event.bot_id);
                let sent = self
                    .call_bot(inst, channel, bot, &uuid_v4(), Call::Letterbox)
                    .await;
                if let Err(err) = sent {
                    tracing::warn!("could not give a bot the new letterbox: {err}");
                }
            }
            Reply::Unknown => {}
        }
    }

    // ---- my own bots -------------------------------------------------------------------------

    pub async fn own_bots(&self, inst: &str) -> Result<Vec<OwnBot>> {
        Ok(self.rest(inst)?.own_bots().await?)
    }

    /// Makes a bot and its first key: the line its program signs in with.
    pub async fn create_bot(&self, inst: &str, name: &str) -> Result<(OwnBot, Zeroizing<String>)> {
        let req = CreateBotRequest {
            name: name.trim().to_owned(),
        };
        let made = self.rest(inst)?.create_bot(&req).await?;
        let key = self.new_bot_key(inst, made.user.id).await?;
        Ok((made, key))
    }

    /// A new key for a bot of mine. A program that runs with the one before is signed out.
    pub async fn new_bot_key(&self, inst: &str, bot: Id) -> Result<Zeroizing<String>> {
        let keys = self.account_keys(inst).ok_or(CoreError::NotSignedIn)?;
        let identity = Identity::generate();
        let mut device = identity.registration(bot);
        device.account = false;
        device.vouch = Some(
            keys.identity
                .vouch_for_bot(keys.me, bot, identity.device_id()),
        );
        let made = self
            .rest(inst)?
            .set_bot_key(bot, &SetBotKeyRequest { device })
            .await?;
        let (server, pin) = self.address_and_pin(inst)?;
        let key = BotKey {
            server,
            pin,
            bot,
            token: made.token,
            secret: identity.to_secret().to_string(),
        };
        Ok(key.to_line())
    }

    pub async fn update_bot(
        &self,
        inst: &str,
        bot: Id,
        public: Option<bool>,
        profile: UpdateMeRequest,
    ) -> Result<OwnBot> {
        let req = UpdateBotRequest { public, profile };
        Ok(self.rest(inst)?.update_bot(bot, &req).await?)
    }

    pub async fn delete_bot(&self, inst: &str, bot: Id) -> Result<()> {
        Ok(self.rest(inst)?.delete_bot(bot).await?)
    }

    // ---- the bots of a server ----------------------------------------------------------------

    /// A bot by name, before adding it.
    pub async fn find_bot(&self, inst: &str, name: &str) -> Result<BotProfile> {
        let name = name.trim().trim_start_matches('@');
        Ok(self.rest(inst)?.bot(name).await?)
    }

    /// Adds a bot or changes what it may do; I stand for it from then on.
    pub async fn put_space_bot(
        &self,
        inst: &str,
        space: Id,
        bot: Id,
        permissions: Permissions,
        hears: Hears,
    ) -> Result<SpaceBot> {
        let req = PutSpaceBotRequest { permissions, hears };
        Ok(self.rest(inst)?.put_space_bot(space, bot, &req).await?)
    }

    pub async fn remove_space_bot(&self, inst: &str, space: Id, bot: Id) -> Result<()> {
        Ok(self.rest(inst)?.remove_space_bot(space, bot).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(options: &[(&str, OptionKind, bool, &[&str])]) -> BotCommand {
        BotCommand {
            name: "do".into(),
            description: String::new(),
            options: options
                .iter()
                .map(|(name, kind, required, choices)| CommandOption {
                    name: (*name).into(),
                    kind: *kind,
                    required: *required,
                    choices: choices.iter().map(|c| (*c).into()).collect(),
                    ..CommandOption::default()
                })
                .collect(),
        }
    }

    #[test]
    fn commands_are_offered_and_a_shared_name_says_whose() {
        let mut s = crate::testing::fixtures::store();
        let (space, channel) = (Id(10), Id(11));
        let bot = |id: u64, name: &str, commands: &[&str]| {
            let mut user = s.me.as_ref().unwrap().user.clone();
            (user.id, user.username, user.bot) = (Id(id), name.into(), Some(user.id));
            user.discriminator = None;
            user.display_name = None;
            SpaceBot {
                bot: BotProfile {
                    owner: user.clone(),
                    user,
                    about: None,
                    commands: commands
                        .iter()
                        .map(|name| BotCommand {
                            name: (*name).into(),
                            ..BotCommand::default()
                        })
                        .collect(),
                    addable: false,
                },
                added_by: Id(1),
                permissions: Permissions::empty(),
                effective: Permissions::empty(),
                hears: Hears::default(),
                reads: Vec::new(),
                lacks_key: Vec::new(),
            }
        };
        let bots = vec![
            bot(90, "dice", &["roll", "stats"]),
            bot(91, "sushi", &["roll"]),
        ];
        s.space_bots.insert(space, bots);
        let offered = |typed: &str| -> Vec<String> {
            suggest(&s, channel, typed)
                .into_iter()
                .map(|s| s.insert)
                .collect()
        };
        assert_eq!(offered("st"), ["/stats "]);
        assert_eq!(offered("ro"), ["/roll@dice ", "/roll@sushi "]);
        assert_eq!(offered("roll@s"), ["/roll@sushi "]);
        assert!(offered("x").is_empty() && offered("roll ").is_empty());
        let why = find_command(&s, channel, "roll").unwrap_err();
        assert!(why.contains("/roll@dice, /roll@sushi"), "{why}");
        let (bot, _) = find_command(&s, channel, "ROLL@sushi").unwrap().unwrap();
        assert_eq!(bot.user.id, Id(91));
        assert_eq!(find_command(&s, channel, "stop"), Ok(None));
    }

    #[test]
    fn an_answer_in_the_channel_leaves_room_for_one_for_me() {
        let mut s = crate::testing::fixtures::store();
        let (channel, bot) = (Id(11), Id(90));
        let mut press = Aside::new(bot, "Yes".into());
        press.pressed = Some((Id(500), "yes".into()));
        press.quiet = true;
        s.asides.insert(channel, vec![press.clone()]);
        assert!(!press.shows());
        assert!(s.is_pressed(channel, Id(500), "yes") && !s.is_pressed(channel, Id(500), "no"));
        s.bot_wrote(channel, bot);
        assert!(!s.is_pressed(channel, Id(500), "yes"));
        let (_, aside) = s.aside(&press.call).unwrap();
        assert_eq!(aside.state, AsideState::Passed);
        aside.state = AsideState::Answered("only you".into());
        assert!(aside.shows());
    }

    fn parse_options(
        command: &BotCommand,
        typed: &str,
    ) -> std::result::Result<BTreeMap<String, Value>, String> {
        super::parse_options(command, typed, &|id| {
            (id == Id(7)).then(|| Person {
                id,
                name: "Bob".into(),
                username: "bob".into(),
            })
        })
    }

    #[test]
    fn what_is_typed_becomes_options() {
        use OptionKind::*;
        let c = command(&[("who", User, true, &[]), ("why", Text, false, &[])]);
        let ok = parse_options(&c, "<@7> being loud").unwrap();
        assert_eq!(ok["who"]["id"], Value::from("7"));
        assert_eq!(ok["who"]["name"], Value::from("Bob"));
        for who in ["<@8>", "bob", "@bob", "7"] {
            let why = parse_options(&c, who).unwrap_err();
            assert!(why.contains("someone here"), "{why}");
        }
        let c = command(&[
            ("in", Number, true, &[]),
            ("loud", YesNo, true, &[]),
            ("what", Text, false, &[]),
        ]);
        let ok = parse_options(&c, " 2,5 yes  feed the cat ").unwrap();
        assert_eq!(ok["in"], Value::from(2.5));
        assert_eq!(ok["loud"], Value::from(true));
        assert_eq!(ok["what"], Value::from("feed the cat"));
        assert_eq!(parse_options(&c, "20 no").unwrap()["in"], Value::from(20));
        assert_eq!(
            parse_options(&c, "20").unwrap_err(),
            "Usage: /do <in> <loud> [what]"
        );
        assert!(parse_options(&c, "x no").unwrap_err().contains("number"));
        assert!(parse_options(&c, "NaN no").unwrap_err().contains("number"));

        let c = command(&[
            ("who", Text, true, &[]),
            ("how", Choice, false, &["Very much", "no"]),
        ]);
        let ok = parse_options(&c, "\"old fox\" very much").unwrap();
        assert_eq!(ok["who"], Value::from("old fox"));
        assert_eq!(ok["how"], Value::from("Very much"));
        assert!(
            parse_options(&c, "fox maybe")
                .unwrap_err()
                .contains("one of")
        );

        let none = command(&[]);
        assert!(parse_options(&none, "").unwrap().is_empty());
        assert!(parse_options(&none, "more").is_err());
    }
}
