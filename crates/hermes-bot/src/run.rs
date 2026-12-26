//! Runs a bot: its connection to the server, its script, and what passes between them.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use hermes_client_core::bot_key::BotKey;
use hermes_client_core::gateway::{ConnStatus, Gateway, GatewayEvent, client_info};
use hermes_client_core::plugin_net;
use hermes_client_core::tls::Trust;
use hermes_plugins::manifest::Permission;
use hermes_plugins::protocol::{FromPlugin, ToPlugin};
use hermes_plugins::run::{Caller, Event, Running, start_bot};
use hermes_proto::api::{BanRequest, TimeoutRequest};
use hermes_proto::bots::{
    BotCallEvent, BotCommand, BotEvent, BotRead, BotReadEvent, Control, Happened,
    SetCommandsRequest, check_commands, check_controls,
};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::id::Id;
use hermes_proto::models::{Message, User};
use hermes_proto::permissions::Permissions;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use crate::folder::Folder;
use crate::link::{Link, Opened, Place, Places, Result, Writing};

/// How long a command may keep the script busy at a time; waiting does not count.
const TURN_MS: u64 = 1000;
/// What was written in channels the bot reads, waiting to be opened. More is left out: a bot that
/// is behind by so much does not catch up.
const UNREAD: usize = 2000;
/// Requests to websites at once.
const FETCHES: usize = 8;
/// A script that ran this long before it broke starts again at once.
const STEADY: Duration = Duration::from_secs(60);
const MAX_PAUSE: Duration = Duration::from_secs(60);

struct Bot {
    folder: Folder,
    link: Link,
    places: Places,
    fetches: Semaphore,
    /// The longest message the server takes.
    max_text: std::sync::atomic::AtomicUsize,
}

/// How the script gets run.
#[derive(Debug, Clone)]
pub struct Options {
    /// The program that knows [`hermes_plugins::HOST_FLAG`]: this one.
    pub exe: PathBuf,
    /// A program to run instead of the folder's Luau, with what it is started with. It is not
    /// locked in.
    pub program: Vec<String>,
}

/// Runs the bot in `folder` until the server turns it away. Returns why.
pub async fn run(folder: Folder, key: BotKey, options: Options) -> Result<()> {
    if options.program.is_empty() {
        folder.has_main()?;
    }
    folder.make_data()?;
    let link = Link::new(&key, &folder.data())?;
    let trust = key.pin.map_or(Trust::Ca, Trust::Pinned);
    let bot = Arc::new(Bot {
        folder,
        link,
        places: Places::default(),
        fetches: Semaphore::new(FETCHES),
        max_text: 4000.into(),
    });
    let mut script = Script::start(&bot, &options)?;
    let (reads, unread) = mpsc::channel(UNREAD);
    tokio::spawn(read_on(Arc::downgrade(&bot), unread));
    let (events, mut received) = mpsc::unbounded_channel();
    // Only once the script stands: commands would come before it can do them.
    script.ready(&bot).await?;
    let _gateway = Gateway::spawn(
        key.server.clone(),
        trust,
        key.token.clone(),
        client_info("hermes-bot"),
        events,
        false,
    );
    loop {
        tokio::select! {
            event = received.recv() => match event {
                Some(event) => bot.heard(&script, &reads, event).await?,
                None => return Err("the connection ended".into()),
            },
            event = script.events.recv() => {
                let ended = match event {
                    Some(Event::Said(message)) => {
                        script.said(&bot, message);
                        continue;
                    }
                    Some(Event::Ended(why)) => why,
                    None => None,
                };
                let why = ended.unwrap_or_else(|| "it ended".into());
                tracing::error!("the bot's script stopped: {why}");
                script = script.again(&bot, &options).await?;
                bot.say_commands(&script).await;
            }
        }
    }
}

/// Opens what was written one after the other, so the script gets it in order.
async fn read_on(bot: Weak<Bot>, mut unread: mpsc::Receiver<(BotReadEvent, Caller)>) {
    while let Some((event, caller)) = unread.recv().await {
        let Some(bot) = bot.upgrade() else { return };
        bot.read(event, &caller).await;
    }
}

/// A command, and what somebody has to be allowed to use it.
#[derive(Debug, Clone)]
struct Known {
    command: BotCommand,
    needs: Permissions,
}

struct Script {
    running: Arc<Running>,
    caller: Caller,
    events: mpsc::Receiver<Event>,
    commands: Vec<Known>,
    since: Instant,
    pause: Duration,
}

impl Script {
    fn start(bot: &Bot, options: &Options) -> Result<Script> {
        let first = ToPlugin::Start {
            id: bot.link.me.to_string(),
            version: String::new(),
            main: bot.folder.settings.main.clone(),
            files: bot.folder.code.clone(),
            allowed: [Permission::Network, Permission::Storage].into(),
            settings: Value::Null,
            storage: bot.folder.storage()?,
            bot: true,
        };
        let (running, events) = start_bot(&options.exe, program(&bot.folder.dir, options), first)
            .map_err(|e| format!("the script could not start: {e}"))?;
        Ok(Script {
            caller: running.caller(),
            running: Arc::new(running),
            events,
            commands: Vec::new(),
            since: Instant::now(),
            pause: Duration::ZERO,
        })
    }

    /// Waits until its main file has run.
    async fn ready(&mut self, bot: &Arc<Bot>) -> Result<()> {
        loop {
            match self.events.recv().await {
                Some(Event::Said(FromPlugin::Ready)) => break,
                Some(Event::Said(FromPlugin::Failed { error })) => return Err(error),
                Some(Event::Said(message)) => self.said(bot, message),
                Some(Event::Ended(why)) => return Err(why.unwrap_or_else(|| "it ended".into())),
                None => return Err("it ended".into()),
            }
        }
        check_commands(&self.commands())
    }

    fn commands(&self) -> Vec<BotCommand> {
        self.commands.iter().map(|k| k.command.clone()).collect()
    }

    /// Starts it again after it broke, with a longer pause each time it does so soon.
    async fn again(self, bot: &Arc<Bot>, options: &Options) -> Result<Script> {
        let mut pause = if self.since.elapsed() > STEADY {
            Duration::ZERO
        } else {
            self.pause
        };
        loop {
            pause = (pause * 2).clamp(Duration::from_secs(1), MAX_PAUSE);
            tokio::time::sleep(pause).await;
            let mut script = Script::start(bot, options)?;
            match script.ready(bot).await {
                Ok(()) => {
                    script.pause = pause;
                    return Ok(script);
                }
                Err(why) => tracing::error!("the bot's script does not start: {why}"),
            }
        }
    }

    fn said(&mut self, bot: &Arc<Bot>, message: FromPlugin) {
        match message {
            FromPlugin::Log { text } => println!("{text}"),
            FromPlugin::Failed { error } => tracing::error!("in the bot's script: {error}"),
            FromPlugin::Store { data } => {
                if let Err(err) = bot.folder.store(&data) {
                    tracing::error!("could not keep what the bot stores: {err}");
                }
            }
            FromPlugin::Bot {
                request: None,
                what,
                data,
            } if what == "command" => match command_of(data) {
                Ok(command) => {
                    self.commands
                        .retain(|c| c.command.name != command.command.name);
                    self.commands.push(command);
                }
                Err(err) => tracing::error!("a command is not right: {err}"),
            },
            FromPlugin::Bot {
                request: Some(request),
                what,
                data,
            } => {
                let (bot, running) = (bot.clone(), self.running.clone());
                tokio::spawn(async move {
                    let result = bot.asked(&what, data).await;
                    running.reply(request, result);
                });
            }
            FromPlugin::Fetch {
                request,
                url,
                method,
                headers,
                body,
            } => {
                let asked = plugin_net::Request {
                    url,
                    method,
                    headers,
                    body,
                };
                let (bot, running) = (bot.clone(), self.running.clone());
                tokio::spawn(async move {
                    running.reply(request, bot.fetch(asked).await);
                });
            }
            _ => {}
        }
    }
}

/// Stands for the message's ID when only whoever asked got the answer.
const PRIVATE: &str = "private";

/// Luau has one kind of table, so an empty list may come as an object.
fn command_of(mut data: Value) -> std::result::Result<Known, String> {
    fn lists(value: &mut Value, name: &str) {
        if let Some(list) = value.get_mut(name)
            && (list.is_null() || list.as_object().is_some_and(serde_json::Map::is_empty))
        {
            *list = json!([]);
        }
    }
    if let Some(object) = data.as_object_mut() {
        object.retain(|_, v| !v.is_null());
    }
    lists(&mut data, "options");
    for option in data["options"].as_array_mut().into_iter().flatten() {
        lists(option, "choices");
    }
    if data["options"].is_null()
        && let Some(object) = data.as_object_mut()
    {
        object.remove("options");
    }
    let needs = match data["needs"].as_str() {
        Some(name) => Permissions::from_name(&name.to_uppercase())
            .ok_or_else(|| format!("there is no right called {name:?}"))?,
        None if data["needs"].is_null() => Permissions::empty(),
        None => return Err("needs is the name of a right".into()),
    };
    let command = serde_json::from_value(data).map_err(|e| e.to_string())?;
    Ok(Known { command, needs })
}

fn program(dir: &Path, options: &Options) -> Option<std::process::Command> {
    let (first, rest) = options.program.split_first()?;
    let mut command = std::process::Command::new(first);
    // It never needs the bot's key: hermes-bot does the talking.
    command
        .args(rest)
        .current_dir(dir)
        .env_remove("HERMES_BOT_KEY");
    Some(command)
}

/// The rights somebody has, by name.
fn names(permissions: Permissions) -> Vec<String> {
    (permissions.iter_names())
        .map(|(name, _)| name.to_lowercase())
        .collect()
}

/// What is under a message, as the script says it.
fn controls_of(data: &Value) -> std::result::Result<Vec<Control>, String> {
    let list = match &data["buttons"] {
        Value::Array(list) => list.clone(),
        _ => return Ok(Vec::new()),
    };
    let controls = list
        .into_iter()
        .map(|mut one| {
            if let Some(object) = one.as_object_mut() {
                object.retain(|_, v| !v.is_null());
            }
            serde_json::from_value(one).map_err(|e| format!("a button is not right: {e}"))
        })
        .collect::<std::result::Result<Vec<Control>, String>>()?;
    check_controls(&controls)?;
    Ok(controls)
}

fn person(user: &User) -> Value {
    json!({
        "mention": format!("<@{}>", user.id),
        "id": user.id,
        "name": user.display_name.as_deref().unwrap_or(&user.username),
        "username": user.handle(),
    })
}

/// Tells the script what happened in a server.
async fn happened(event: BotEvent, caller: Caller) {
    let (what, by, more) = match &event.what {
        Happened::Joined => ("joined", None, Value::Null),
        Happened::Left => ("left", None, Value::Null),
        Happened::Kicked { by } => ("kicked", Some(by), Value::Null),
        Happened::Banned { by, reason } => ("banned", Some(by), json!(reason)),
        Happened::Unbanned { by } => ("unbanned", Some(by), Value::Null),
        Happened::TimedOut { by, seconds } => ("timed_out", Some(by), json!(seconds)),
        Happened::Unknown => return,
    };
    let mut data = json!({
        "what": what,
        "server": event.space_id,
        "user": person(&event.user),
    });
    if let Some(by) = by {
        data["by"] = person(by);
    }
    match what {
        "banned" => data["reason"] = more,
        "timed_out" => data["seconds"] = more,
        _ => {}
    }
    if let Err(err) = caller.call("event", data, TURN_MS).await {
        tracing::error!("an event went wrong: {err}");
    }
}

/// Hands the script something at once, in this order, and says later if it went wrong.
fn tell(caller: &Caller, what: &'static str, data: Value) {
    let done = caller.call(what, data, TURN_MS);
    tokio::spawn(async move {
        if let Err(err) = done.await {
            tracing::error!("{what} went wrong: {err}");
        }
    });
}

impl Bot {
    async fn heard(
        self: &Arc<Self>,
        script: &Script,
        reads: &mpsc::Sender<(BotReadEvent, Caller)>,
        event: GatewayEvent,
    ) -> Result<()> {
        match event {
            GatewayEvent::Status(ConnStatus::LoggedOut) => {
                return Err(
                    "the server does not know this key any more. If the bot was given a new one, \
                     use that."
                        .into(),
                );
            }
            GatewayEvent::Status(ConnStatus::Failed { reason }) => return Err(reason),
            GatewayEvent::Status(ConnStatus::Reconnecting { attempt }) => {
                tracing::warn!("not connected, trying again (attempt {attempt})");
            }
            GatewayEvent::Status(_) | GatewayEvent::Resumed => {}
            GatewayEvent::Ready(ready) => {
                let max = ready.instance.limits.max_message_length as usize;
                self.max_text
                    .store(max, std::sync::atomic::Ordering::Relaxed);
                self.say_commands(script).await;
                tracing::info!("{} is running", ready.user.user.handle());
            }
            GatewayEvent::Dispatch(event) => match *event {
                ServerEvent::BotCall(call) => {
                    let (bot, caller) = (self.clone(), script.caller.clone());
                    let known = script.commands.clone();
                    tokio::spawn(async move { bot.called(*call, &known, caller).await });
                }
                ServerEvent::MessageCreate(message) if message.author.id != self.link.me => {
                    let (bot, caller) = (self.clone(), script.caller.clone());
                    tokio::spawn(async move { bot.written_to(message, caller).await });
                }
                ServerEvent::BotEvent(event) => {
                    let caller = script.caller.clone();
                    tokio::spawn(async move { happened(*event, caller).await });
                }
                ServerEvent::BotRead(event) => {
                    if reads.try_send((*event, script.caller.clone())).is_err() {
                        tracing::warn!("too much is written at once: the bot skips some of it");
                    }
                }
                ServerEvent::DevicesUpdate { user_id, devices } => {
                    self.link.devices_changed(user_id, devices);
                }
                _ => {}
            },
        }
        Ok(())
    }

    async fn say_commands(&self, script: &Script) {
        let req = SetCommandsRequest {
            commands: script.commands(),
        };
        if let Err(err) = self.link.rest.set_bot_commands(&req).await {
            tracing::error!("the server did not take the bot's commands: {err}");
        }
    }

    async fn called(self: Arc<Self>, event: BotCallEvent, known: &[Known], caller: Caller) {
        let from = event.user.handle();
        let (what, name, place, more) = match self.link.open_call(&event).await {
            Ok(Opened::Letterbox {
                channel,
                user,
                letterbox,
            }) => {
                self.places.letterbox(channel, user, &letterbox);
                return;
            }
            Ok(Opened::Press {
                message,
                id,
                choice,
                place,
            }) => {
                let more = json!({ "id": id, "choice": choice, "message": message });
                ("press", format!("the button {id:?}"), place, more)
            }
            Ok(Opened::Mention {
                message,
                text,
                place,
            }) => {
                let me = format!("<@{}>", self.link.me);
                let text = text.replacen(&me, "", 1);
                let more = json!({ "id": message, "text": text.trim() });
                ("mention", "a mention".to_owned(), place, more)
            }
            Ok(Opened::Command {
                name,
                options,
                place,
            }) => {
                let Some(known) = known.iter().find(|k| k.command.name == name) else {
                    tracing::warn!("{from} used /{name}, which the bot does not have any more");
                    return;
                };
                if !event.permissions.contains(known.needs) {
                    let needs = names(known.needs.difference(event.permissions)).join(", ");
                    let sorry = format!("You can't use this here: it needs {needs}.");
                    if let Err(err) = self.link.whisper(&place, &sorry).await {
                        tracing::warn!("could not say so to {from}: {err}");
                    }
                    return;
                }
                let more = json!({ "name": name, "options": options });
                ("command", format!("/{name}"), place, more)
            }
            Err(err) => {
                tracing::warn!("a command of {from} was ignored: {err}");
                return;
            }
        };
        let mut data = json!({
            "user": person(&event.user),
            "channel": place.channel,
            "server": event.space_id,
            "private": place.private(),
            "may": names(event.permissions),
        });
        let at = self.places.keep(place);
        data["at"] = json!(at);
        if let (Some(data), Value::Object(more)) = (data.as_object_mut(), more) {
            data.extend(more);
        }
        let result = caller.call(what, data, TURN_MS).await;
        let Some(place) = self.places.get(&at) else {
            return;
        };
        let said = match &result {
            Ok(_) => self.link.done(&place).await,
            Err(err) => {
                tracing::error!("{name} went wrong: {err}");
                let sorry = "Something went wrong in this bot.";
                self.link.whisper(&place, sorry).await
            }
        };
        if let Err(err) = said {
            tracing::warn!("could not say so to {from}: {err}");
        }
    }

    /// Tells the script what was written in a channel it reads. Does not wait for it.
    async fn read(&self, event: BotReadEvent, caller: &Caller) {
        let (message, permissions, edited) = match event.what {
            BotRead::Written {
                message,
                permissions,
            } => (message, permissions, false),
            BotRead::Edited {
                message,
                permissions,
            } => (message, permissions, true),
            BotRead::Deleted {
                channel_id,
                messages,
            } => {
                for id in messages {
                    let data = json!({
                        "id": id,
                        "channel": channel_id,
                        "server": event.space_id,
                    });
                    tell(caller, "deleted", data);
                }
                return;
            }
            BotRead::Unknown => return,
        };
        if message.author.id == self.link.me {
            return;
        }
        let (inner, place) = match self.link.open_read(event.keys_of, &message).await {
            Ok(opened) => opened,
            Err(err) => {
                let from = message.author.handle();
                tracing::warn!("a message of {from} in a channel it reads did not open: {err}");
                return;
            }
        };
        let files: Vec<Value> = (inner.attachments.iter())
            .map(|f| json!({ "name": f.filename, "size": f.size }))
            .collect();
        let data = json!({
            "at": self.places.keep(place),
            "id": message.id,
            "text": inner.content,
            "files": files,
            "edited": edited,
            "answers": inner.reply_to,
            "user": person(&message.author),
            "channel": message.channel_id,
            "thread_of": Some(event.keys_of).filter(|of| *of != message.channel_id),
            "server": event.space_id,
            "may": names(permissions),
        });
        tell(caller, "read", data);
    }

    async fn written_to(self: Arc<Self>, message: Message, caller: Caller) {
        let from = message.author.handle();
        // Two bots would never stop answering each other.
        if message.author.bot.is_some() || message.webhook {
            return;
        }
        match self.link.open_message(&message).await {
            Ok((text, place)) => {
                let at = self.places.keep(place);
                let data = json!({
                    "at": at,
                    "id": message.id,
                    "text": text,
                    "user": person(&message.author),
                    "channel": message.channel_id,
                });
                if let Err(err) = caller.call("message", data, TURN_MS).await {
                    tracing::error!("a message went wrong: {err}");
                }
            }
            Err(err) => tracing::warn!("a message of {from} was ignored: {err}"),
        }
    }

    /// Something the script wants done.
    async fn asked(&self, what: &str, data: Value) -> std::result::Result<Value, String> {
        let id = |name: &str| -> std::result::Result<Id, String> {
            let id = data[name].as_str().and_then(|id| id.parse().ok());
            id.ok_or_else(|| format!("it does not say which {name}"))
        };
        let number = |name: &str| -> std::result::Result<Option<u32>, String> {
            let value = &data[name];
            if value.is_null() {
                return Ok(None);
            }
            let whole = value.as_f64().filter(|n| *n >= 0. && *n <= 4e9);
            let whole = whole.ok_or_else(|| format!("{name} is a number"))?;
            Ok(Some(whole.round() as u32))
        };
        match what {
            "channels" => return self.channels().await,
            "kick" | "timeout" | "ban" | "unban" => {
                let (space, user) = (id("server")?, id("user")?);
                let rest = &self.link.rest;
                match what {
                    "kick" => rest.bot_kick(space, user).await,
                    "timeout" => {
                        let seconds = number("seconds")?.ok_or("it does not say how long")?;
                        let req = TimeoutRequest {
                            seconds,
                            reason: None,
                        };
                        rest.bot_timeout(space, user, &req).await
                    }
                    "ban" => {
                        let req = BanRequest {
                            reason: data["reason"].as_str().map(str::to_owned),
                            duration_hours: number("hours")?,
                            delete_messages_hours: number("delete_hours")?,
                        };
                        rest.bot_ban(space, user, &req).await
                    }
                    _ => rest.bot_unban(space, user).await,
                }
                .map_err(|e| e.to_string())?;
                return Ok(Value::Null);
            }
            _ => {}
        }
        let message = || id("message");
        if what == "delete" && data["message"] != PRIVATE {
            let channel = match data["channel"].as_str() {
                Some(_) => id("channel")?,
                None => self.asked_at(&data)?.channel,
            };
            self.link.delete(channel, message()?).await?;
            return Ok(Value::Null);
        }
        let place = match (data["at"].as_str(), data["channel"].as_str()) {
            (None, Some(channel)) => Arc::new(self.link.channel(channel).await?),
            _ => self.asked_at(&data)?,
        };
        let writing = || {
            let text = data["text"].as_str().unwrap_or_default();
            let max = self.max_text.load(std::sync::atomic::Ordering::Relaxed);
            match text.chars().count() {
                _ if text.trim().is_empty() => Err("a message cannot be empty".to_owned()),
                n if n > max => Err(format!("a message has at most {max} characters, not {n}")),
                _ => Ok(Writing {
                    text: text.to_owned(),
                    controls: controls_of(&data)?,
                }),
            }
        };
        match what {
            "post" => {
                let sent = self.link.post(&place, writing()?).await?;
                let id = sent.map_or(json!(PRIVATE), |sent| json!(sent.id));
                Ok(json!({ "id": id, "channel": place.channel }))
            }
            // The app shows the last one in place of the one before.
            "edit" if data["message"] == PRIVATE => {
                self.link.whisper(&place, &writing()?.text).await?;
                Ok(Value::Null)
            }
            "delete" => Ok(Value::Null),
            "edit" => {
                self.link.edit(&place, message()?, writing()?).await?;
                Ok(Value::Null)
            }
            "whisper" => {
                self.link.whisper(&place, &writing()?.text).await?;
                Ok(Value::Null)
            }
            other => Err(format!(
                "this version of hermes-bot does not know {other:?}"
            )),
        }
    }

    fn asked_at(&self, data: &Value) -> std::result::Result<Arc<Place>, String> {
        let at = data["at"].as_str().unwrap_or_default();
        (self.places.get(at)).ok_or_else(|| "this is too long ago to be answered".to_owned())
    }

    /// The channels it may write in or reads.
    async fn channels(&self) -> std::result::Result<Value, String> {
        let all = self.link.whereabouts().await?;
        let list = (all.spaces.iter()).flat_map(|space| {
            space.channels.iter().map(move |c| {
                json!({
                    "id": c.id,
                    "name": c.name,
                    "reads": c.reads,
                    "server": { "id": space.id, "name": space.name },
                })
            })
        });
        Ok(list.collect())
    }

    async fn fetch(&self, request: plugin_net::Request) -> std::result::Result<Value, String> {
        let _one = self.fetches.acquire().await.map_err(|e| e.to_string())?;
        let settings = &self.folder.settings;
        let near = plugin_net::is_nearby_text(&request.url, &settings.home_network);
        let answer = if near {
            plugin_net::fetch_nearby(request, &settings.home_network).await
        } else {
            plugin_net::fetch(request, settings.websites.clone()).await
        };
        answer
            .map(|a| json!({ "status": a.status, "content_type": a.content_type, "body": a.body }))
            .map_err(|e| format!("{e}. What it may reach is in bot.json."))
    }
}
