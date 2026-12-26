//! The bot's side of the encryption: whose keys it knows, opening what people send it, sealing
//! what it answers.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hermes_client_core::bot_key::BotKey;
use hermes_client_core::disk::{WriteOptions, write_atomic_with};
use hermes_client_core::e2ee::{self, BotMail, Directory, Identity, Inner};
use hermes_client_core::rest::{self, Rest};
use hermes_client_core::tls::Trust;
use hermes_proto::ErrorCode;
use hermes_proto::bots::{
    BotCallEvent, BotChannel, BotChannelKeys, BotEditRequest, BotReplyRequest, BotSelf,
    BotSendRequest, Call, CallBody, Control, Reply, ReplyBody,
};
use hermes_proto::e2ee::{DeviceKeys, Envelope, Letterbox};
use hermes_proto::id::Id;
use hermes_proto::markup::extract_mentions;
use hermes_proto::models::Message;
use tokio::sync::watch;

type Key = hermes_client_core::e2ee::Zeroizing<[u8; 32]>;

/// How far a call's own clock may be from this computer's. An older one may be the server
/// passing on something it kept.
const CLOCK_MS: i64 = 10 * 60 * 1000;
/// How long an answer waits for the letterbox of a channel's new key.
const LETTERBOX_WAIT: Duration = Duration::from_secs(15);
/// Someone's keys are asked for again no sooner than this.
const ASK_AGAIN_MS: i64 = 5_000;
/// A key the bot was not handed is asked for again after this long.
const MISSING_FOR_MS: i64 = 60_000;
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

/// Where an answer goes: a command somebody used, a message somebody wrote to the bot, or a
/// channel it writes in by itself.
#[derive(Debug)]
pub struct Place {
    pub channel: Id,
    pub user: Id,
    /// Of a command.
    pub call: Option<String>,
    pub since: Instant,
    /// Whether anything was answered yet.
    pub answered: AtomicBool,
    /// Of the channel, as the asker's app said; none in a direct message.
    letterbox: watch::Sender<Option<Letterbox>>,
    /// The channel whose keys are used, when the bot has them itself.
    keys_of: Option<Id>,
}

impl Place {
    fn new(channel: Id, user: Id, call: Option<String>, letterbox: Option<Letterbox>) -> Place {
        Place {
            channel,
            user,
            call,
            since: Instant::now(),
            answered: AtomicBool::new(false),
            letterbox: watch::Sender::new(letterbox),
            keys_of: None,
        }
    }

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
    Press {
        message: Id,
        id: String,
        choice: Option<String>,
        place: Place,
    },
    Mention {
        message: Id,
        text: String,
        place: Place,
    },
    /// Only the letterbox of a new key, for what is being answered there.
    Letterbox {
        channel: Id,
        user: Id,
        letterbox: Letterbox,
    },
}

/// What was answered already, and when, oldest first. Kept in the bot's folder: after a restart
/// the server must not be able to send it all once more.
struct Seen {
    all: HashSet<String>,
    order: VecDeque<(i64, String)>,
    path: PathBuf,
    file: std::fs::File,
    /// Lines in the file; written anew when most of them are too old to matter.
    lines: usize,
}

/// How long something is remembered: longer than it would be taken for new.
const SEEN_FOR_MS: i64 = 3 * 60 * 60 * 1000;

impl Seen {
    fn load(path: PathBuf, now: i64) -> std::io::Result<Seen> {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let order: VecDeque<(i64, String)> = (text.lines())
            // The last line of a crash may be cut off.
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(at, id)| Some((at.parse().ok()?, id.to_owned())))
            .filter(|(at, _)| now - at <= SEEN_FOR_MS)
            .collect();
        let file = Self::write(&path, &order)?;
        Ok(Seen {
            all: order.iter().map(|(_, id)| id.clone()).collect(),
            lines: order.len(),
            order,
            path,
            file,
        })
    }

    fn write(path: &Path, order: &VecDeque<(i64, String)>) -> std::io::Result<std::fs::File> {
        let text: String = order
            .iter()
            .map(|(at, id)| format!("{at} {id}\n"))
            .collect();
        let options = WriteOptions {
            durable: false,
            private: true,
        };
        write_atomic_with(path, text.as_bytes(), options)?;
        std::fs::OpenOptions::new().append(true).open(path)
    }

    /// Whether `id` was not here before. Noted before anything is done about it.
    fn first_time(&mut self, id: &str, now: i64) -> std::io::Result<bool> {
        while let Some((_, old)) = self.order.pop_front_if(|(at, _)| now - *at > SEEN_FOR_MS) {
            self.all.remove(&old);
        }
        if !self.all.insert(id.to_owned()) {
            return Ok(false);
        }
        self.order.push_back((now, id.to_owned()));
        if self.lines > 1000 && self.lines > 2 * self.order.len() {
            self.file = Self::write(&self.path, &self.order)?;
            self.lines = self.order.len();
        } else {
            use std::io::Write as _;
            self.file.write_all(format!("{now} {id}\n").as_bytes())?;
            self.lines += 1;
        }
        Ok(true)
    }
}

/// What is written: its text and what can be pressed under it.
#[derive(Debug, Clone, Default)]
pub struct Writing {
    pub text: String,
    pub controls: Vec<Control>,
}

pub struct Link {
    pub rest: Rest,
    pub me: Id,
    identity: Identity,
    directory: Mutex<Directory>,
    /// The calls and messages seen lately, so that nothing is done twice.
    seen: Mutex<Seen>,
    /// The newest letterbox seen of each channel. The server cannot go back to an older one,
    /// whose key somebody who left may have. Kept in the bot's folder.
    letterboxes: Mutex<HashMap<Id, Letterbox>>,
    letterboxes_path: PathBuf,
    /// The keys of the channels it reads, by channel and number. The server keeps them, sealed
    /// for the bot, so they are not written down here.
    keys: Mutex<BTreeMap<(Id, u32), Key>>,
    /// The keys it asked for and was not handed, and when.
    keys_missing: Mutex<HashMap<(Id, u32), i64>>,
}

/// What went wrong, in words for whoever runs the bot.
pub type Result<T> = std::result::Result<T, String>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The letterboxes seen before. A file that can't be read is not taken for none.
fn kept(path: &Path) -> Result<HashMap<Id, Letterbox>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn words(err: impl std::fmt::Display) -> String {
    err.to_string()
}

impl Link {
    /// `data`: where it keeps the keys it has seen.
    pub fn new(key: &BotKey, data: &Path) -> Result<Link> {
        let path = data.join("letterboxes.json");
        let trust = key.pin.map_or(Trust::Ca, Trust::Pinned);
        Ok(Link {
            rest: Rest::new(&key.server, trust)
                .map_err(words)?
                .with_token(&key.token),
            me: key.bot,
            identity: Identity::from_secret(&key.secret)
                .ok_or("the bot key is damaged: make a new one in Settings, Bots")?,
            directory: Mutex::new(Directory::load(Some(data.join("devices.json")))),
            seen: Mutex::new(
                Seen::load(data.join("seen.txt"), now_ms())
                    .map_err(|e| format!("seen.txt: {e}"))?,
            ),
            letterboxes: Mutex::new(kept(&path)?),
            letterboxes_path: path,
            keys: Mutex::default(),
            keys_missing: Mutex::default(),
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

    /// Refuses what was here before.
    fn only_once(&self, id: &str) -> Result<()> {
        match lock(&self.seen).first_time(id, now_ms()) {
            Ok(true) => Ok(()),
            Ok(false) => Err("it was here before".into()),
            Err(err) => Err(format!("it could not be noted in seen.txt: {err}")),
        }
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
        let now = self.rest.now_ms();
        if body.call != event.call {
            return Err("the server gave it another number".into());
        }
        if (now - body.at).abs() > CLOCK_MS {
            return Err(
                "it was sent more than ten minutes ago, or a clock is wrong: check this computer's"
                    .into(),
            );
        }
        self.only_once(&body.call)?;
        let place =
            |letterbox| Place::new(event.channel_id, user, Some(event.call.clone()), letterbox);
        match (body.what, body.letterbox) {
            (Call::Command { name, options }, letterbox) => Ok(Opened::Command {
                name,
                options: serde_json::to_value(options).unwrap_or_default(),
                place: place(letterbox),
            }),
            (
                Call::Press {
                    message,
                    id,
                    choice,
                },
                letterbox,
            ) => Ok(Opened::Press {
                message,
                id,
                choice,
                place: place(letterbox),
            }),
            (Call::Mention { message, text }, letterbox) => Ok(Opened::Mention {
                message,
                text,
                place: place(letterbox),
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
        // The same words under another number are the same message sent again by the server.
        self.only_once(&envelope.sig)?;
        Ok((
            inner.content,
            Place::new(message.channel_id, user, None, None),
        ))
    }

    /// A key of a channel the bot reads. Only what a member's device signed for this bot counts,
    /// and one held already is never replaced.
    async fn channel_key(&self, channel: Id, epoch: u32) -> Result<Key> {
        let held = |link: &Link| lock(&link.keys).get(&(channel, epoch)).cloned();
        if let Some(key) = held(self) {
            return Ok(key);
        }
        let refused = lock(&self.keys_missing).get(&(channel, epoch)).copied();
        if refused.is_none_or(|at| now_ms() - at > MISSING_FOR_MS) {
            for wait in [0, 500, 2000] {
                // In a big channel the bot's may come after the first ones.
                tokio::time::sleep(Duration::from_millis(wait)).await;
                self.fetch_keys(channel).await?;
                if let Some(key) = held(self) {
                    return Ok(key);
                }
            }
            lock(&self.keys_missing).insert((channel, epoch), now_ms());
        }
        Err({
            "the bot was not handed the key it was written with. Somebody who manages the server \
             can let it read the channel again."
                .to_owned()
        })
    }

    async fn fetch_keys(&self, channel: Id) -> Result<()> {
        let device = self.identity.device_id();
        let BotChannelKeys { keys, checks } = self
            .rest
            .bot_channel_keys(channel, device)
            .await
            .map_err(words)?;
        for sealed in keys {
            let place = (channel, sealed.epoch);
            if lock(&self.keys).contains_key(&place) {
                continue;
            }
            let sender = match self.sender(sealed.sender_id, &sealed.sender_device).await {
                Ok(sender) if sealed.user_id == self.me => sender,
                _ => continue,
            };
            let Ok(key) = e2ee::open_channel_key(&self.identity, channel, &sealed, &sender) else {
                tracing::warn!("a key of channel {channel} did not open");
                continue;
            };
            if let Some(check) = checks.iter().find(|c| c.epoch == sealed.epoch)
                && let Ok(maker) = self.sender(check.user_id, &check.device).await
                && e2ee::contradicts_check(&key, channel, check, &maker)
            {
                tracing::warn!("a wrong key of channel {channel} was turned down");
                continue;
            }
            lock(&self.keys).entry(place).or_insert(key);
        }
        Ok(())
    }

    /// Something written in a channel the bot reads, and where an answer to it goes.
    pub async fn open_read(&self, keys_of: Id, message: &Message) -> Result<(Inner, Place)> {
        let author = message.author.id;
        let envelope = message.e2ee.as_ref().ok_or("it is not encrypted")?;
        let epoch = envelope.epoch.ok_or("it is not for a channel")?;
        let sender = self.sender(author, &envelope.device).await?;
        let key = self.channel_key(keys_of, epoch).await?;
        let channel = message.channel_id;
        let (inner, _) =
            e2ee::open_channel_message(author, channel, &sender, envelope, &key).map_err(words)?;
        if e2ee::replayed(&inner, message.id, message.edited_at) {
            return Err("it does not match where the server put it".into());
        }
        let letterbox = e2ee::letterbox(&key, channel, epoch);
        let mut place = Place::new(channel, author, None, Some(letterbox));
        place.keys_of = Some(keys_of);
        Ok((inner, place))
    }

    /// The letterbox of the newest key the bot has for where it answers.
    async fn own_letterbox(&self, place: &Place, keys_of: Id) -> Result<Letterbox> {
        self.fetch_keys(keys_of).await?;
        let keys = lock(&self.keys);
        let newest = keys.range((keys_of, 0)..=(keys_of, u32::MAX)).next_back();
        let ((_, epoch), key) = newest.ok_or("the bot has no key of this channel")?;
        Ok(e2ee::letterbox(key, place.channel, *epoch))
    }

    /// Where the bot is and may write.
    pub async fn whereabouts(&self) -> Result<BotSelf> {
        self.rest.bot_self().await.map_err(words)
    }

    /// A channel to write in without being asked: by its ID, `#name`, or `server/name`.
    pub async fn channel(&self, wanted: &str) -> Result<Place> {
        let all = self.whereabouts().await?;
        let found = find_channel(&all, wanted)?;
        let letterbox = self.letterbox_of(found).await?;
        Ok(Place::new(found.id, self.me, None, Some(letterbox)))
    }

    /// The letterbox the server names, once a member's device stands for it. Nobody asked the
    /// bot, so there is no app to say it: a server could make up a member (docs/e2ee.md).
    async fn letterbox_of(&self, channel: &BotChannel) -> Result<Letterbox> {
        let signed = (channel.letterbox.as_ref())
            .filter(|l| l.user_id != self.me)
            .ok_or("nobody has written in this channel yet, so it has no key to seal to")?;
        let signer = self.sender(signed.user_id, &signed.device).await?;
        if !e2ee::letterbox_is_signed(channel.id, signed, &signer) {
            return Err("the channel's key is not confirmed by a member".into());
        }
        let mut all = lock(&self.letterboxes);
        let known = all.entry(channel.id).or_insert(signed.letterbox.clone());
        if known.epoch > signed.letterbox.epoch
            || (known.epoch == signed.letterbox.epoch && known.key != signed.letterbox.key)
        {
            return Err(format!(
                "the server named an older or another key than before. If someone who manages the \
                 server has corrected it, delete {}",
                self.letterboxes_path.display()
            ));
        }
        *known = signed.letterbox.clone();
        let (found, bytes) = (known.clone(), serde_json::to_vec(&*all).map_err(words)?);
        let options = WriteOptions {
            durable: true,
            private: true,
        };
        write_atomic_with(&self.letterboxes_path, &bytes, options).map_err(words)?;
        Ok(found)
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
        place.answered.store(true, Ordering::Relaxed);
        // Of the people it names, the server only learns who: to tell them.
        let named = (!place.private()).then(|| extract_mentions(&inner.content));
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
                        mentions: named.clone(),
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
                    if place.call.is_some() {
                        self.ask_letterbox(place).await?;
                    } else if let Some(keys_of) = place.keys_of {
                        let newer = self.own_letterbox(place, keys_of).await?;
                        Self::new_letterbox(place, newer);
                    } else {
                        let newer = self.channel(&place.channel.to_string()).await?;
                        if let Some(letterbox) = newer.letterbox.borrow().clone() {
                            Self::new_letterbox(place, letterbox);
                        }
                    }
                }
                Err(err) => wait_out(err, until).await?,
            }
        }
    }

    /// `None` when the bot was not allowed to write there: only whoever asked has the answer then.
    pub async fn post(&self, place: &Place, what: Writing) -> Result<Option<Message>> {
        let text = what.text.clone();
        let sent = self
            .write(place, inner(what, None, self.rest.now_ms()))
            .await?;
        if sent.is_none() {
            if place.call.is_none() {
                return Err("the bot is not allowed to write there".into());
            }
            self.reply(place, Reply::Text { text }).await?;
        }
        Ok(sent)
    }

    pub async fn edit(&self, place: &Place, message: Id, what: Writing) -> Result<()> {
        match self
            .write(place, inner(what, Some(message), self.rest.now_ms()))
            .await?
        {
            Some(_) => Ok(()),
            None => Err("the bot is not allowed to write there".into()),
        }
    }

    pub async fn delete(&self, channel: Id, message: Id) -> Result<()> {
        self.rest.bot_delete(channel, message).await.map_err(words)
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
            at: self.rest.now_ms(),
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
        let text = text.to_owned();
        if place.call.is_none() {
            let controls = Vec::new();
            return self.post(place, Writing { text, controls }).await.map(drop);
        }
        place.answered.store(true, Ordering::Relaxed);
        self.reply(place, Reply::Text { text }).await
    }

    /// The bot is done with a call. Whoever asked is told if nothing else was said.
    pub async fn done(&self, place: &Place) -> Result<()> {
        if place.call.is_none() || place.answered.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.reply(place, Reply::Done).await
    }
}

/// The one channel that `wanted` means.
fn find_channel<'a>(all: &'a BotSelf, wanted: &str) -> Result<&'a BotChannel> {
    let id = wanted.parse::<Id>().ok();
    let name = wanted.trim_start_matches('#').to_lowercase();
    let (server, name) = match name.split_once('/') {
        Some((server, name)) => (Some(server), name.trim_start_matches('#')),
        None => (None, name.as_str()),
    };
    let everywhere =
        || (all.spaces.iter()).flat_map(|space| space.channels.iter().map(move |c| (space, c)));
    if let Some((_, channel)) = everywhere().find(|(_, c)| Some(c.id) == id) {
        return Ok(channel);
    }
    let found: Vec<_> = everywhere()
        .filter(|(space, c)| {
            c.name.to_lowercase() == name
                && server.is_none_or(|server| space.name.to_lowercase() == server)
        })
        .collect();
    match found.as_slice() {
        [(_, one)] => Ok(one),
        [] => Err(format!(
            "the bot may not write in a channel called {wanted}, or is not there"
        )),
        several => {
            let ways: Vec<String> = (several.iter())
                .map(|(space, c)| format!("{}/{} ({})", space.name, c.name, c.id))
                .collect();
            Err(format!(
                "several channels are called that: {}",
                ways.join(", ")
            ))
        }
    }
}

fn inner(what: Writing, edits: Option<Id>, sent_at: i64) -> Inner {
    Inner {
        content: what.text,
        controls: what.controls,
        sent_at: Some(sent_at),
        edits,
        ..Inner::default()
    }
}

#[cfg(test)]
#[test]
fn what_was_answered_is_known_after_a_restart() {
    let dir = std::env::temp_dir().join(format!("hermes-bot-seen-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("seen.txt");
    let mut seen = Seen::load(path.clone(), 1000).unwrap();
    assert!(seen.first_time("one", 1000).unwrap());
    assert!(!seen.first_time("one", 1001).unwrap());
    drop(seen);
    let mut seen = Seen::load(path.clone(), 2000).unwrap();
    assert!(!seen.first_time("one", 2000).unwrap());
    // Forgotten once its time says itself that it is old, and the file does not grow for ever.
    for n in 0..5000 {
        let at = n * SEEN_FOR_MS / 100;
        assert!(seen.first_time(&format!("n{n}"), 3000 + at).unwrap());
    }
    assert!(seen.lines < 1200, "{}", seen.lines);
    let _ = std::fs::remove_dir_all(&dir);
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
