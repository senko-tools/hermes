//! Runs a bot: its connection to the server, its script, and what passes between them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_client_core::bot_key::BotKey;
use hermes_client_core::gateway::{ConnStatus, Gateway, GatewayEvent, client_info};
use hermes_client_core::plugin_net;
use hermes_client_core::tls::Trust;
use hermes_plugins::manifest::Permission;
use hermes_plugins::protocol::{FromPlugin, ToPlugin};
use hermes_plugins::run::{Caller, Event, Running, start_bot};
use hermes_proto::bots::{BotCallEvent, BotCommand, SetCommandsRequest, check_commands};
use hermes_proto::gateway::ServerEvent;
use hermes_proto::models::{Message, User};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use crate::folder::Folder;
use crate::link::{Link, Opened, Place, Places, Result};

/// How long a command may keep the script busy at a time; waiting does not count.
const TURN_MS: u64 = 1000;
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
}

/// Runs the bot in `folder` until the server turns it away. Returns why.
pub async fn run(folder: Folder, key: BotKey, options: Options) -> Result<()> {
    folder.has_main()?;
    folder.make_data()?;
    let link = Link::new(&key, folder.devices())?;
    let trust = key.pin.map_or(Trust::Ca, Trust::Pinned);
    let bot = Arc::new(Bot {
        folder,
        link,
        places: Places::default(),
        fetches: Semaphore::new(FETCHES),
        max_text: 4000.into(),
    });
    let mut script = Script::start(&bot, &options.exe)?;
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
                Some(event) => bot.heard(&script, event).await?,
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
                script = script.again(&bot, &options.exe).await?;
                bot.say_commands(&script).await;
            }
        }
    }
}

struct Script {
    running: Arc<Running>,
    caller: Caller,
    events: mpsc::Receiver<Event>,
    commands: Vec<BotCommand>,
    since: Instant,
    pause: Duration,
}

impl Script {
    fn start(bot: &Bot, exe: &Path) -> Result<Script> {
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
        let (running, events) =
            start_bot(exe, None, first).map_err(|e| format!("the script could not start: {e}"))?;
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
        check_commands(&self.commands)
    }

    /// Starts it again after it broke, with a longer pause each time it does so soon.
    async fn again(self, bot: &Arc<Bot>, exe: &Path) -> Result<Script> {
        let mut pause = if self.since.elapsed() > STEADY {
            Duration::ZERO
        } else {
            self.pause
        };
        loop {
            pause = (pause * 2).clamp(Duration::from_secs(1), MAX_PAUSE);
            tokio::time::sleep(pause).await;
            let mut script = Script::start(bot, exe)?;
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
                    self.commands.retain(|c| c.name != command.name);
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
fn command_of(mut data: Value) -> std::result::Result<BotCommand, String> {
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
    serde_json::from_value(data).map_err(|e| e.to_string())
}

fn person(user: &User) -> Value {
    json!({
        "id": user.id,
        "name": user.display_name.as_deref().unwrap_or(&user.username),
        "username": user.handle(),
    })
}

impl Bot {
    async fn heard(self: &Arc<Self>, script: &Script, event: GatewayEvent) -> Result<()> {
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
                    let known: Vec<String> =
                        script.commands.iter().map(|c| c.name.clone()).collect();
                    tokio::spawn(async move { bot.called(*call, &known, caller).await });
                }
                ServerEvent::MessageCreate(message) if message.author.id != self.link.me => {
                    let (bot, caller) = (self.clone(), script.caller.clone());
                    tokio::spawn(async move { bot.written_to(message, caller).await });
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
            commands: script.commands.clone(),
        };
        if let Err(err) = self.link.rest.set_bot_commands(&req).await {
            tracing::error!("the server did not take the bot's commands: {err}");
        }
    }

    async fn called(self: Arc<Self>, event: BotCallEvent, known: &[String], caller: Caller) {
        let from = event.user.handle();
        match self.link.open_call(&event).await {
            Ok(Opened::Letterbox {
                channel,
                user,
                letterbox,
            }) => self.places.letterbox(channel, user, &letterbox),
            Ok(Opened::Command {
                name,
                options,
                place,
            }) => {
                if !known.contains(&name) {
                    tracing::warn!("{from} used /{name}, which the bot does not have any more");
                    return;
                }
                let (channel, private) = (place.channel, place.private());
                let at = self.places.keep(place);
                let data = json!({
                    "at": at,
                    "name": name,
                    "options": options,
                    "user": person(&event.user),
                    "channel": channel,
                    "private": private,
                });
                if let Err(err) = caller.call("command", data, TURN_MS).await {
                    tracing::error!("/{name} went wrong: {err}");
                    if let Some(place) = self.places.get(&at) {
                        let sorry = "Something went wrong in this bot.";
                        if let Err(err) = self.link.whisper(&place, sorry).await {
                            tracing::warn!("could not say so to {from}: {err}");
                        }
                    }
                }
            }
            Err(err) => tracing::warn!("a command of {from} was ignored: {err}"),
        }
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
        let at = data["at"].as_str().unwrap_or_default();
        let place: Arc<Place> = self
            .places
            .get(at)
            .ok_or("this is too long ago to be answered")?;
        let text = || {
            let text = data["text"].as_str().unwrap_or_default();
            let max = self.max_text.load(std::sync::atomic::Ordering::Relaxed);
            match text.chars().count() {
                _ if text.trim().is_empty() => Err("a message cannot be empty".to_owned()),
                n if n > max => Err(format!("a message has at most {max} characters, not {n}")),
                _ => Ok(text),
            }
        };
        let message = || {
            let id = data["message"].as_str().and_then(|id| id.parse().ok());
            id.ok_or_else(|| "it does not say which message".to_owned())
        };
        match what {
            "post" => {
                let sent = self.link.post(&place, text()?).await?;
                Ok(match sent {
                    Some(sent) => json!({ "id": sent.id }),
                    None => json!({ "id": PRIVATE }),
                })
            }
            // The app shows the last one in place of the one before.
            "edit" if data["message"] == PRIVATE => {
                self.link.whisper(&place, text()?).await?;
                Ok(Value::Null)
            }
            "delete" if data["message"] == PRIVATE => Ok(Value::Null),
            "edit" => {
                self.link.edit(&place, message()?, text()?).await?;
                Ok(Value::Null)
            }
            "delete" => {
                self.link.delete(&place, message()?).await?;
                Ok(Value::Null)
            }
            "whisper" => {
                self.link.whisper(&place, text()?).await?;
                Ok(Value::Null)
            }
            other => Err(format!(
                "this version of hermes-bot does not know {other:?}"
            )),
        }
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
