//! The bot's side of the encryption: whose keys it knows, opening what people send it, sealing
//! what it answers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hermes_client_core::bot_key::BotKey;
use hermes_client_core::e2ee::{self, BotMail, Directory, Identity, Inner};
use hermes_client_core::rest::{self, Rest};
use hermes_client_core::tls::Trust;
use hermes_proto::ErrorCode;
use hermes_proto::bots::{
    BotCallEvent, BotEditRequest, BotReplyRequest, BotSendRequest, Call, CallBody, Reply, ReplyBody,
};
use hermes_proto::e2ee::{DeviceKeys, Envelope, Letterbox};
use hermes_proto::id::Id;
use hermes_proto::models::Message;
use tokio::sync::watch;

/// How far a call's own clock may be from this computer's. An older one may be the server
/// passing on something it kept.
const CLOCK_MS: i64 = 10 * 60 * 1000;
/// How long an answer waits for the letterbox of a channel's new key.
const LETTERBOX_WAIT: Duration = Duration::from_secs(15);
/// Someone's keys are asked for again no sooner than this.
const ASK_AGAIN_MS: i64 = 5_000;
/// How long the seconds of a rate limit are waited out.
const PATIENCE: Duration = Duration::from_secs(20);

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub fn new_id() -> String {
    let bytes: [u8; 16] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where an answer goes: a command somebody used, or a message somebody wrote to the bot.
#[derive(Debug)]
pub struct Place {
    pub channel: Id,
    pub user: Id,
    /// Of a command.
    pub call: Option<String>,
    pub since: Instant,
    /// Of the channel, as the asker's app said; none in a direct message.
    letterbox: watch::Sender<Option<Letterbox>>,
}

impl Place {
    pub fn private(&self) -> bool {
        self.letterbox.borrow().is_none()
    }
}

/// A call that was opened: what to do, and where to answer.
pub enum Opened {
    Command {
        name: String,
        options: serde_json::Value,
        place: Place,
    },
    /// Only the letterbox of a new key, for what is being answered there.
    Letterbox {
        channel: Id,
        user: Id,
        letterbox: Letterbox,
    },
}

/// The calls answered already, and when each was made, oldest first.
type Seen = (HashSet<String>, VecDeque<(i64, String)>);

pub struct Link {
    pub rest: Rest,
    pub me: Id,
    identity: Identity,
    directory: Mutex<Directory>,
    /// The calls seen lately, so that none is done twice.
    seen: Mutex<Seen>,
}

/// What went wrong, in words for whoever runs the bot.
pub type Result<T> = std::result::Result<T, String>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn words(err: impl std::fmt::Display) -> String {
    err.to_string()
}

impl Link {
    pub fn new(key: &BotKey, devices: std::path::PathBuf) -> Result<Link> {
        let trust = key.pin.map_or(Trust::Ca, Trust::Pinned);
        Ok(Link {
            rest: Rest::new(&key.server, trust)
                .map_err(words)?
                .with_token(&key.token),
            me: key.bot,
            identity: Identity::from_secret(&key.secret)
                .ok_or("the bot key is damaged: make a new one in Settings, Bots")?,
            directory: Mutex::new(Directory::load(Some(devices))),
            seen: Mutex::default(),
        })
    }

    pub fn devices_changed(&self, user: Id, devices: Vec<DeviceKeys>) {
        lock(&self.directory).update(user, devices, now_ms());
    }

    async fn ask_devices(&self, user: Id) -> Result<()> {
        let found = self
            .rest
            .query_devices_as_bot(&[user])
            .await
            .map_err(words)?;
        for of in found.into_iter().filter(|of| of.user_id == user) {
            self.devices_changed(user, of.devices);
        }
        Ok(())
    }

    /// The device that sealed something, unless it was removed since.
    async fn sender(&self, user: Id, device: &str) -> Result<DeviceKeys> {
        let known = |link: &Link| {
            let directory = lock(&link.directory);
            let known = directory.device(user, device).filter(|d| !d.revoked);
            (known.cloned(), directory.fetched_at(user))
        };
        let (found, asked) = known(self);
        if let Some(found) = found {
            return Ok(found);
        }
        if asked.is_none_or(|at| now_ms() - at > ASK_AGAIN_MS) {
            self.ask_devices(user).await?;
        }
        known(self)
            .0
            .ok_or_else(|| "it is from a device nobody knows".to_owned())
    }

    /// All of somebody's devices, for sealing something to them.
    async fn devices(&self, user: Id) -> Result<Vec<DeviceKeys>> {
        let fresh = lock(&self.directory)
            .fetched_at(user)
            .is_some_and(|at| now_ms() - at < 5 * 60 * 1000);
        if !fresh {
            self.ask_devices(user).await?;
        }
        let devices = lock(&self.directory).live_devices(user);
        if devices.is_empty() {
            return Err("they have no device that could open it".into());
        }
        Ok(devices)
    }

    /// Whether this call was not here before.
    fn first_time(&self, call: &str, now: i64) -> bool {
        let mut seen = lock(&self.seen);
        while let Some((at, _)) = seen.1.front()
            && now - at > 2 * CLOCK_MS
        {
            if let Some((_, old)) = seen.1.pop_front() {
                seen.0.remove(&old);
            }
        }
        if !seen.0.insert(call.to_owned()) {
            return false;
        }
        seen.1.push_back((now, call.to_owned()));
        true
    }

    pub async fn open_call(&self, event: &BotCallEvent) -> Result<Opened> {
        let user = event.user.id;
        let sender = self.sender(user, &event.sealed.device).await?;
        let body: CallBody = e2ee::open_bot_mail(
            &self.identity,
            BotMail::Call,
            user,
            self.me,
            event.channel_id,
            &sender,
            &event.sealed,
        )
        .map_err(words)?;
        let now = now_ms();
        if body.call != event.call {
            return Err("the server gave it another number".into());
        }
        if (now - body.at).abs() > CLOCK_MS {
            return Err(
                "it was sent more than ten minutes ago, or a clock is wrong: check this computer's"
                    .into(),
            );
        }
        if !self.first_time(&body.call, now) {
            return Err("it was here before".into());
        }
        match (body.what, body.letterbox) {
            (Call::Command { name, options }, letterbox) => Ok(Opened::Command {
                name,
                options: serde_json::to_value(options).unwrap_or_default(),
                place: Place {
                    channel: event.channel_id,
                    user,
                    call: Some(event.call.clone()),
                    since: Instant::now(),
                    letterbox: watch::Sender::new(letterbox),
                },
            }),
            (Call::Letterbox, Some(letterbox)) => Ok(Opened::Letterbox {
                channel: event.channel_id,
                user,
                letterbox,
            }),
            _ => Err("it is something this version of hermes-bot does not know".into()),
        }
    }

    /// What somebody wrote to the bot in a direct message.
    pub async fn open_message(&self, message: &Message) -> Result<(String, Place)> {
        let user = message.author.id;
        let envelope = message.e2ee.as_ref().ok_or("it is not encrypted")?;
        let sender = self.sender(user, &envelope.device).await?;
        let inner = e2ee::open_message(&self.identity, user, message.channel_id, &sender, envelope)
            .map_err(words)?;
        if e2ee::replayed(&inner, message.id, message.edited_at) {
            return Err("it does not match where the server put it".into());
        }
        let place = Place {
            channel: message.channel_id,
            user,
            call: None,
            since: Instant::now(),
            letterbox: watch::Sender::new(None),
        };
        Ok((inner.content, place))
    }

    pub fn new_letterbox(place: &Place, letterbox: Letterbox) {
        // Only ever to a newer key: an old one is one that somebody who left may have.
        place.letterbox.send_if_modified(|there| {
            let newer = there.as_ref().is_some_and(|l| l.epoch < letterbox.epoch);
            if newer {
                *there = Some(letterbox);
            }
            newer
        });
    }

    async fn seal(&self, place: &Place, inner: &Inner) -> Result<Envelope> {
        let letterbox = place.letterbox.borrow().clone();
        match letterbox {
            Some(letterbox) => {
                e2ee::seal_letter(&self.identity, self.me, place.channel, &letterbox, inner)
            }
            None => {
                let mut devices = self.devices(place.user).await?;
                devices.push(self.identity.public(self.me));
                e2ee::seal_message(&self.identity, self.me, place.channel, &devices, inner)
            }
        }
        .map_err(words)
    }

    /// Posts or changes a message, waiting out rate limits, and once for the letterbox of a new
    /// key when the channel got one meanwhile. `None`: the bot may not write there.
    async fn write(&self, place: &Place, inner: Inner) -> Result<Option<Message>> {
        let nonce = new_id();
        let until = Instant::now() + PATIENCE;
        let mut asked = false;
        loop {
            let e2ee = self.seal(place, &inner).await?;
            let sent = match inner.edits {
                Some(message) => {
                    let req = BotEditRequest { e2ee };
                    self.rest.bot_edit(place.channel, message, &req).await
                }
                None => {
                    let req = BotSendRequest {
                        nonce: nonce.clone(),
                        e2ee,
                        reply_to_id: None,
                        mentions: None,
                    };
                    self.rest.bot_send(place.channel, &req).await
                }
            };
            match sent {
                Ok(message) => return Ok(Some(message)),
                Err(rest::Error::Api(err)) if err.code == ErrorCode::MissingPermission => {
                    return Ok(None);
                }
                Err(rest::Error::Api(err)) if err.code == ErrorCode::Conflict && !asked => {
                    asked = true;
                    self.ask_letterbox(place).await?;
                }
                Err(err) => wait_out(err, until).await?,
            }
        }
    }

    /// `None` when the bot was not allowed to write there: only whoever asked has the answer then.
    pub async fn post(&self, place: &Place, text: &str) -> Result<Option<Message>> {
        let sent = self.write(place, inner(text, None)).await?;
        if sent.is_none() {
            if place.private() {
                return Err("the bot is not allowed to write there".into());
            }
            let text = text.to_owned();
            self.reply(place, Reply::Text { text }).await?;
        }
        Ok(sent)
    }

    pub async fn edit(&self, place: &Place, message: Id, text: &str) -> Result<()> {
        match self.write(place, inner(text, Some(message))).await? {
            Some(_) => Ok(()),
            None => Err("the bot is not allowed to write there".into()),
        }
    }

    pub async fn delete(&self, place: &Place, message: Id) -> Result<()> {
        self.rest
            .bot_delete(place.channel, message)
            .await
            .map_err(words)
    }

    /// Has the asker's app send the letterbox of the channel's new key.
    async fn ask_letterbox(&self, place: &Place) -> Result<()> {
        let mut changes = place.letterbox.subscribe();
        changes.mark_unchanged();
        self.reply(place, Reply::NeedsLetterbox).await?;
        let changed = tokio::time::timeout(LETTERBOX_WAIT, changes.changed()).await;
        changed
            .map_err(|_| {
                "the channel has a new key, and whoever asked is not there to pass it on".to_owned()
            })?
            .map_err(words)
    }

    async fn reply(&self, place: &Place, what: Reply) -> Result<()> {
        let Some(call) = &place.call else {
            return Err("only a command can be answered so that only one person sees it".into());
        };
        let body = ReplyBody {
            call: call.clone(),
            at: now_ms(),
            what,
        };
        let sealed = e2ee::seal_bot_mail(
            &self.identity,
            BotMail::Reply,
            self.me,
            place.user,
            place.channel,
            &self.devices(place.user).await?,
            &body,
        )
        .map_err(words)?;
        let req = BotReplyRequest {
            user_id: place.user,
            sealed,
        };
        self.rest.bot_reply(call, &req).await.map_err(words)
    }

    /// An answer only whoever asked sees. In a direct message everything is that.
    pub async fn whisper(&self, place: &Place, text: &str) -> Result<()> {
        if place.call.is_none() {
            return self.post(place, text).await.map(drop);
        }
        let text = text.to_owned();
        self.reply(place, Reply::Text { text }).await
    }
}

fn inner(text: &str, edits: Option<Id>) -> Inner {
    Inner {
        content: text.to_owned(),
        sent_at: Some(now_ms()),
        edits,
        ..Inner::default()
    }
}

/// Waits before another try, if one can help and is not too far off.
async fn wait_out(err: rest::Error, until: Instant) -> Result<()> {
    let wait = match &err {
        rest::Error::Api(api) if api.code == ErrorCode::RateLimited => {
            Duration::from_millis(api.retry_after_ms.unwrap_or(1000).max(100))
        }
        rest::Error::Network(_) => Duration::from_secs(2),
        _ => return Err(err.to_string()),
    };
    if Instant::now() + wait > until {
        return Err(err.to_string());
    }
    tokio::time::sleep(wait).await;
    Ok(())
}

/// The places something can still be answered at, by the name the script has for each.
#[derive(Default)]
pub struct Places(Mutex<HashMap<String, std::sync::Arc<Place>>>);

const PLACES_KEPT: usize = 10_000;
const PLACE_FOR: Duration = Duration::from_secs(24 * 60 * 60);

impl Places {
    pub fn keep(&self, place: Place) -> String {
        let mut all = lock(&self.0);
        if all.len() >= PLACES_KEPT {
            all.retain(|_, p| p.since.elapsed() < PLACE_FOR);
            if all.len() >= PLACES_KEPT
                && let Some(oldest) = all
                    .iter()
                    .min_by_key(|(_, p)| p.since)
                    .map(|(name, _)| name.clone())
            {
                all.remove(&oldest);
            }
        }
        let name = new_id();
        all.insert(name.clone(), std::sync::Arc::new(place));
        name
    }

    pub fn get(&self, name: &str) -> Option<std::sync::Arc<Place>> {
        lock(&self.0).get(name).cloned()
    }

    /// Gives what `user` asked in `channel` the letterbox of its new key.
    pub fn letterbox(&self, channel: Id, user: Id, letterbox: &Letterbox) {
        for place in lock(&self.0).values() {
            if place.channel == channel && place.user == user && place.call.is_some() {
                Link::new_letterbox(place, letterbox.clone());
            }
        }
    }
}
