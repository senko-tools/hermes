//! Searching what is encrypted (docs/e2ee.md). The server cannot read these messages, so each
//! device keeps its own index of the words in them: word to message IDs, never the messages
//! themselves. On disk it is compressed and encrypted with a key from the OS credential store. It
//! is loaded by the first search and let go when idle; a slow pass over the history fills it in.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hermes_proto::api::{HistoryQuery, SearchHas, SearchQuery, SearchResponse, SearchSort};
use hermes_proto::e2ee::MessageLock;
use hermes_proto::id::Id;
use hermes_proto::models::Message;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::config::write_atomic;
use crate::core::{Core, now_ms};
use crate::e2ee;
use crate::rest::{self, Rest};
use crate::secure::AccountKeys;
use crate::sync::LockAny;

/// Longest word indexed, in characters; longer ones are cut.
const MAX_WORD_CHARS: usize = 64;
/// Operations kept while the index is not in memory. What falls off is found by the next pass
/// over the history.
const MAX_PENDING: usize = 5_000;
/// The index is let go after this long without a search.
const IDLE_MS: i64 = 5 * 60 * 1000;
/// Messages asked for at once, and the pause after each page, so the server hardly notices.
const SYNC_PAGE: u32 = 100;
const SYNC_PAUSE: Duration = Duration::from_millis(100);
/// How long after connecting the pass over the history starts (the first moments are busy
/// with loading what is on screen).
const SYNC_DELAY: Duration = Duration::from_secs(5);
/// Pages of found messages asked for at the same time.
const FETCH_AT_ONCE: usize = 4;
const ZSTD_LEVEL: i32 = 3;

/// How far the pass over a channel's history has got.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct Progress {
    newest: Option<Id>,
    oldest: Option<Id>,
    /// Everything older than `oldest` is done: there is nothing more.
    complete: bool,
    /// Some of it could not be opened, for lack of a key: read again once one arrives.
    #[serde(default)]
    missed: bool,
}

/// The index is written after this many pages of old messages.
const SAVE_EVERY_PAGES: u32 = 10;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    words: BTreeMap<String, Vec<Id>>,
    /// Each message's channel and author.
    messages: HashMap<Id, (Id, Id)>,
    progress: HashMap<Id, Progress>,
    /// What messages have is noted too ([`marker`]). An index from before that reads the history
    /// once more.
    #[serde(default)]
    kinds: bool,
    /// The words of each message, so that removing one does not look through the whole index.
    #[serde(skip)]
    by_message: HashMap<Id, Vec<String>>,
}

impl Data {
    fn add(&mut self, id: Id, channel: Id, author: Id, words: &BTreeSet<String>) {
        self.remove(id);
        self.messages.insert(id, (channel, author));
        self.by_message.insert(id, words.iter().cloned().collect());
        for word in words {
            let ids = self.words.entry(word.clone()).or_default();
            if let Err(at) = ids.binary_search(&id) {
                ids.insert(at, id);
            }
        }
    }

    fn remove(&mut self, id: Id) {
        if !self.messages.contains_key(&id) {
            return;
        }
        // Not kept in the file: made once, the first time something is removed after a load.
        if self.by_message.len() != self.messages.len() {
            self.by_message.clear();
            for (word, ids) in &self.words {
                for message in ids {
                    self.by_message
                        .entry(*message)
                        .or_default()
                        .push(word.clone());
                }
            }
        }
        self.messages.remove(&id);
        for word in self.by_message.remove(&id).unwrap_or_default() {
            if let Some(ids) = self.words.get_mut(&word) {
                if let Ok(at) = ids.binary_search(&id) {
                    ids.remove(at);
                }
                if ids.is_empty() {
                    self.words.remove(&word);
                }
            }
        }
    }

    /// The messages holding a word that starts with `prefix`.
    fn with_prefix(&self, prefix: &str) -> BTreeSet<Id> {
        self.words
            .range(prefix.to_owned()..)
            .take_while(|(word, _)| word.starts_with(prefix))
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect()
    }

    /// The messages holding a word with `part` anywhere in it (a pass over every word known).
    fn with_part(&self, part: &str) -> BTreeSet<Id> {
        self.words
            .iter()
            .filter(|(word, _)| word.contains(part))
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect()
    }

    /// The messages with every word: a word of three letters or more anywhere in a word (like
    /// the server's search), a shorter one as the start of a word. Newest first.
    fn find(&self, query: &str) -> Vec<Id> {
        let mut found: Option<BTreeSet<Id>> = None;
        for word in words_of(query) {
            let ids = if word.chars().count() >= 3 {
                self.with_part(&word)
            } else {
                self.with_prefix(&word)
            };
            found = Some(match found {
                Some(have) => have.intersection(&ids).copied().collect(),
                None => ids,
            });
        }
        let mut found: Vec<Id> = found.unwrap_or_default().into_iter().collect();
        found.reverse();
        found
    }
}

/// The words of a text, in lower case.
fn words_of(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.chars().take(MAX_WORD_CHARS).collect::<String>())
        .map(|word| word.to_lowercase())
        .collect()
}

/// The word that notes what a message has: no text holds such a one. Pins come and go, so they are
/// not noted.
fn marker(has: SearchHas) -> Option<&'static str> {
    Some(match has {
        SearchHas::File => "\u{1}f",
        SearchHas::Image => "\u{1}i",
        SearchHas::Link => "\u{1}l",
        SearchHas::Video => "\u{1}v",
        SearchHas::Sound => "\u{1}s",
        SearchHas::Poll => "\u{1}p",
        SearchHas::Pinned => return None,
    })
}

enum Pending {
    Add {
        id: Id,
        channel: Id,
        author: Id,
        words: BTreeSet<String>,
    },
    Remove(Id),
}

pub(crate) struct SearchIndex {
    path: Option<PathBuf>,
    key: Zeroizing<[u8; 32]>,
    data: Option<Data>,
    pending: Vec<Pending>,
    dirty: bool,
    used: i64,
    syncing: bool,
}

impl SearchIndex {
    pub(crate) fn new(path: Option<PathBuf>, key: Zeroizing<[u8; 32]>) -> SearchIndex {
        SearchIndex {
            path,
            key,
            data: None,
            pending: Vec::new(),
            dirty: false,
            used: 0,
            syncing: false,
        }
    }

    fn read_file(&self) -> Option<Data> {
        let sealed = std::fs::read(self.path.as_ref()?).ok()?;
        let packed = e2ee::open_local(&self.key, &sealed).ok()?;
        let json = Zeroizing::new(zstd::stream::decode_all(packed.as_slice()).ok()?);
        serde_json::from_slice(&json).ok()
    }

    /// The index, in memory from now on, with what happened while it was not.
    fn load(&mut self) -> &mut Data {
        if self.data.is_none() {
            let mut data = self.read_file().unwrap_or_default();
            if !data.kinds {
                data.kinds = true;
                data.progress.clear();
                self.dirty = true;
            }
            for op in self.pending.drain(..) {
                match op {
                    Pending::Add {
                        id,
                        channel,
                        author,
                        words,
                    } => data.add(id, channel, author, &words),
                    Pending::Remove(id) => data.remove(id),
                }
                self.dirty = true;
            }
            self.data = Some(data);
        }
        self.used = now_ms();
        self.data.as_mut().expect("just loaded")
    }

    fn apply(&mut self, op: Pending) {
        match (&mut self.data, op) {
            (
                Some(data),
                Pending::Add {
                    id,
                    channel,
                    author,
                    words,
                },
            ) => {
                data.add(id, channel, author, &words);
                self.dirty = true;
            }
            (Some(data), Pending::Remove(id)) => {
                data.remove(id);
                self.dirty = true;
            }
            (None, op) => {
                if self.pending.len() < MAX_PENDING {
                    self.pending.push(op);
                }
            }
        }
    }

    fn save(&mut self) {
        let (Some(path), Some(data), true) = (&self.path, &self.data, self.dirty) else {
            return;
        };
        let Ok(json) = serde_json::to_vec(data).map(Zeroizing::new) else {
            return;
        };
        let Ok(packed) = zstd::stream::encode_all(json.as_slice(), ZSTD_LEVEL).map(Zeroizing::new)
        else {
            return;
        };
        let Ok(sealed) = e2ee::seal_local(&self.key, &packed) else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match write_atomic(path, &sealed) {
            Ok(()) => self.dirty = false,
            Err(err) => tracing::warn!("could not keep the search index: {err}"),
        }
    }

    /// Saves it and lets it go, unless it was used a moment ago or the history pass needs it.
    /// Forgets everything; it is built again from the conversations.
    fn wipe(&mut self) {
        self.data = None;
        self.pending.clear();
        self.dirty = false;
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }

    fn unload_if_idle(&mut self) {
        if !self.syncing && now_ms() - self.used >= IDLE_MS {
            self.save();
            self.data = None;
        }
    }
}

impl Core {
    /// Empties this device's search index for an instance; it fills up again by itself.
    pub fn clear_search_index(&self, inst: &str) {
        if let Some(keys) = self.account_keys(inst) {
            keys.index.lock_any().wipe();
        }
    }

    /// Notes the words of a message just opened.
    pub(crate) fn index_message(&self, keys: &AccountKeys, message: &Message) {
        let mut text = message.content.clone();
        for attachment in &message.attachments {
            text.push(' ');
            text.push_str(&attachment.filename);
        }
        let mut words = words_of(&text);
        words.extend(
            (SearchHas::ALL.into_iter())
                .filter(|has| has.matches(message))
                .filter_map(marker)
                .map(str::to_owned),
        );
        keys.index.lock_any().apply(Pending::Add {
            id: message.id,
            channel: message.channel_id,
            author: message.author.id,
            words,
        });
    }

    /// A message was deleted.
    pub(crate) fn index_remove(&self, inst: &str, id: Id) {
        if let Some(keys) = self.account_keys(inst) {
            keys.index.lock_any().apply(Pending::Remove(id));
        }
    }

    /// Searches the encrypted messages here and the plain ones on the server, newest first. Like
    /// the server's answer, the messages have yet to be opened.
    pub async fn search_with(
        &self,
        rest: &Rest,
        inst: &str,
        query: &SearchQuery,
    ) -> rest::Result<SearchResponse> {
        let limit = query.limit.unwrap_or(25).max(1) as usize;
        // The server can only search what it can read; where that is nothing, it need not
        // learn what is being looked for.
        // An older server needs words: filters alone are searched here only.
        let wordless_unsupported = query.q.trim().is_empty()
            && !self
                .store()
                .instance(inst)
                .is_some_and(|s| s.has_feature(hermes_proto::compat::features::SEARCH_FILTERS));
        let sealed = self.config().privacy.local_search_only
            || wordless_unsupported
            || self
                .store()
                .instance(inst)
                .is_some_and(|s| s.search_only_sealed(query));
        let mut merged = if sealed {
            SearchResponse {
                messages: Vec::new(),
                total: 0,
            }
        } else {
            let mut asked = query.clone();
            let kinds = (self.store().instance(inst))
                .is_some_and(|s| s.has_feature(hermes_proto::compat::features::SEARCH_KINDS));
            if !kinds {
                asked.has = asked.has.and_then(SearchHas::for_older_servers);
            }
            rest.search(&asked).await?
        };
        let Some(keys) = self.account_keys(inst) else {
            return Ok(merged);
        };
        let ranked = query.sort == Some(SearchSort::Relevance);
        // Sorted by relevance, later pages are the server's alone: the hits here (which have no
        // rank) all come with the first page.
        if ranked && query.offset.unwrap_or(0) > 0 {
            return Ok(merged);
        }
        let hits = self.local_hits(inst, &keys, query).await;
        merged.total += hits.len() as u64;
        // Whether a message is pinned is only known once it is here: look at more, the caller
        // sorts out the rest.
        let local_limit = if query.has.is_some_and(|has| marker(has).is_none()) {
            limit * 4
        } else {
            limit
        };
        // Messages already in memory need no request.
        let mut by_channel: BTreeMap<Id, BTreeSet<Id>> = BTreeMap::new();
        let mut found: Vec<Message> = Vec::new();
        {
            let store = self.store();
            let s = store.instance(inst);
            for (channel, id) in hits.into_iter().take(local_limit) {
                match s.and_then(|s| s.window(channel)?.get(id)) {
                    Some(m) if !m.deleted => found.push(m.clone()),
                    Some(_) => {}
                    None => {
                        by_channel.entry(channel).or_default().insert(id);
                    }
                }
            }
        }
        // Whole pages around the rest: fewer requests, and the server cannot tell which of the
        // messages on a page was the match. A few channels at a time.
        use futures_util::StreamExt as _;
        let jobs = by_channel
            .into_iter()
            .map(|(channel, mut wanted)| async move {
                let mut out = Vec::new();
                while let Some(first) = wanted.iter().next().copied() {
                    let around = HistoryQuery {
                        around: Some(first),
                        limit: Some(SYNC_PAGE),
                        ..HistoryQuery::default()
                    };
                    wanted.remove(&first);
                    for message in rest.messages(channel, &around).await? {
                        if (message.id == first || wanted.remove(&message.id)) && !message.deleted {
                            out.push(message);
                        }
                    }
                }
                rest::Result::Ok(out)
            });
        let answers: Vec<rest::Result<Vec<Message>>> = futures_util::stream::iter(jobs)
            .buffer_unordered(FETCH_AT_ONCE)
            .collect()
            .await;
        for answer in answers {
            found.extend(answer?);
        }
        found.sort_by_key(|m| std::cmp::Reverse(m.id));
        if ranked {
            // The server's best matches first, then the ones found here, newest first.
            let seen: BTreeSet<Id> = merged.messages.iter().map(|m| m.id).collect();
            merged
                .messages
                .extend(found.into_iter().filter(|m| !seen.contains(&m.id)));
            return Ok(merged);
        }
        // Without words the server names encrypted messages too: the ones found here again.
        let seen: BTreeSet<Id> = merged.messages.iter().map(|m| m.id).collect();
        merged
            .messages
            .extend(found.into_iter().filter(|m| !seen.contains(&m.id)));
        merged.messages.sort_by_key(|m| std::cmp::Reverse(m.id));
        merged.messages.truncate(limit);
        Ok(merged)
    }

    /// The indexed messages that match, newest first, in channels I can still see.
    async fn local_hits(
        &self,
        inst: &str,
        keys: &Arc<AccountKeys>,
        query: &SearchQuery,
    ) -> Vec<(Id, Id)> {
        let found = {
            let keys = keys.clone();
            let q = query.clone();
            let core = self.clone();
            let inst = inst.to_owned();
            tokio::task::spawn_blocking(move || {
                let mut index = keys.index.lock_any();
                let data = index.load();
                // No words, only filters: every message noted here, newest first.
                let ids = if q.q.trim().is_empty() {
                    let mut all: Vec<Id> = data.messages.keys().copied().collect();
                    all.sort_unstable_by(|a, b| b.cmp(a));
                    all
                } else {
                    data.find(&q.q)
                };
                let kind = q.has.and_then(marker).map(|m| data.with_prefix(m));
                let hits: Vec<(Id, Id, Id)> = ids
                    .into_iter()
                    .filter(|id| kind.as_ref().is_none_or(|with| with.contains(id)))
                    .filter(|id| q.before.is_none_or(|before| *id < before))
                    .filter(|id| q.after.is_none_or(|after| *id > after))
                    .filter_map(|id| data.messages.get(&id).map(|(c, a)| (id, *c, *a)))
                    .collect();
                index.save();
                drop(index);
                let store = core.store();
                let s = store.instance(&inst);
                hits.into_iter()
                    .filter(|(_, channel, author)| {
                        q.channel_id.is_none_or(|wanted| wanted == *channel)
                            && q.author_id.is_none_or(|wanted| wanted == *author)
                            && s.is_some_and(|s| {
                                s.channel(*channel).is_some()
                                    && q.space_id.is_none_or(|w| s.space_of(*channel) == Some(w))
                            })
                    })
                    .map(|(id, channel, _)| (channel, id))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        };
        let (keys, _) = (keys.clone(), ());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(IDLE_MS as u64 + 1000)).await;
            keys.index.lock_any().unload_if_idle();
        });
        found
    }

    /// Starts the slow pass over the history, once per connection.
    pub(crate) fn start_index_sync(&self, inst: &str, keys: &Arc<AccountKeys>) {
        {
            let mut index = keys.index.lock_any();
            if index.syncing {
                return;
            }
            index.syncing = true;
        }
        let (core, inst, keys) = (self.clone(), inst.to_owned(), keys.clone());
        tokio::spawn(async move {
            tokio::time::sleep(SYNC_DELAY).await;
            core.sync_search_index(&inst, &keys).await;
        });
    }

    /// Keys came, for `channel` and its threads or (`None`) for anything: reads again what could
    /// not be opened before.
    pub(crate) fn search_again(&self, inst: &str, keys: &Arc<AccountKeys>, channel: Option<Id>) {
        let mut missed: Vec<Id> = (keys.index.lock_any().load().progress.iter())
            .filter(|(_, at)| at.missed)
            .map(|(id, _)| *id)
            .collect();
        missed.retain(|id| channel.is_none_or(|c| self.ruling_channel(inst, *id) == c));
        let mut index = keys.index.lock_any();
        for id in &missed {
            index.load().progress.remove(id);
        }
        index.dirty |= !missed.is_empty();
        drop(index);
        if !missed.is_empty() {
            self.start_index_sync(inst, keys);
        }
    }

    /// Reads every encrypted channel's history it has not seen yet, a page at a time.
    pub async fn index_history(&self, inst: &str) {
        if let Some(keys) = self.account_keys(inst) {
            keys.index.lock_any().syncing = true;
            self.sync_search_index(inst, &keys).await;
        }
    }

    async fn sync_search_index(&self, inst: &str, keys: &Arc<AccountKeys>) {
        keys.index.lock_any().load();
        let channels: Vec<Id> = {
            let store = self.store();
            store.instance(inst).map_or_else(Vec::new, |s| {
                s.spaces
                    .values()
                    .flat_map(|space| space.channels.keys().copied())
                    .chain(s.dms.keys().copied())
                    .chain(s.threads.keys().copied())
                    .collect()
            })
        };
        for channel in channels {
            // Feeds too: a search over everything runs on this device.
            let feed = (self.store().instance(inst)).is_some_and(|s| s.is_feed(channel));
            if (feed || self.channel_is_encrypted(inst, channel))
                && let Err(err) = self.sync_channel(inst, keys, channel).await
            {
                tracing::debug!("could not index channel {channel}: {err}");
            }
        }
        let mut index = keys.index.lock_any();
        index.save();
        index.syncing = false;
        index.unload_if_idle();
    }

    async fn sync_channel(
        &self,
        inst: &str,
        keys: &AccountKeys,
        channel: Id,
    ) -> crate::core::Result<()> {
        let rest = self.rest(inst)?;
        let progress = |keys: &AccountKeys| -> Progress {
            let mut index = keys.index.lock_any();
            index
                .load()
                .progress
                .get(&channel)
                .copied()
                .unwrap_or_default()
        };
        // Nothing new and nothing older to read: no need to ask.
        let last = self
            .store()
            .instance(inst)
            .and_then(|s| s.channel(channel).and_then(|c| c.last_message_id));
        let at = progress(keys);
        if at.complete && last.is_some() && last == at.newest {
            return Ok(());
        }
        // What arrived since last time first, then further into the past.
        loop {
            let at = progress(keys);
            let query = HistoryQuery {
                after: at.newest,
                limit: Some(SYNC_PAGE),
                ..HistoryQuery::default()
            };
            let page = self.index_page(&rest, inst, channel, query).await?;
            if page < SYNC_PAGE as usize {
                break;
            }
            tokio::time::sleep(SYNC_PAUSE).await;
        }
        let mut pages = 0;
        loop {
            let at = progress(keys);
            if at.complete || at.oldest.is_none() {
                break;
            }
            let query = HistoryQuery {
                before: at.oldest,
                limit: Some(SYNC_PAGE),
                ..HistoryQuery::default()
            };
            let page = self.index_page(&rest, inst, channel, query).await?;
            if page < SYNC_PAGE as usize {
                let mut index = keys.index.lock_any();
                index.load().progress.entry(channel).or_default().complete = true;
                index.dirty = true;
                break;
            }
            // Writing the whole index is the slow part, so not after every page.
            pages += 1;
            if pages % SAVE_EVERY_PAGES == 0 {
                keys.index.lock_any().save();
            }
            tokio::time::sleep(SYNC_PAUSE).await;
        }
        Ok(())
    }

    /// Opens a page of history, which indexes it, and notes how far that got. Its length.
    async fn index_page(
        &self,
        rest: &Rest,
        inst: &str,
        channel: Id,
        query: HistoryQuery,
    ) -> crate::core::Result<usize> {
        let mut page = rest.messages(channel, &query).await?;
        let (Some(oldest), Some(newest)) = (
            page.iter().map(|m| m.id).min(),
            page.iter().map(|m| m.id).max(),
        ) else {
            return Ok(0);
        };
        self.open_messages(inst, &mut page).await;
        let missed = page.iter().any(|m| m.lock == MessageLock::NotForThisDevice);
        if let Some(keys) = self.account_keys(inst) {
            let mut index = keys.index.lock_any();
            let at = index.load().progress.entry(channel).or_default();
            at.missed |= missed;
            at.newest = at.newest.max(Some(newest));
            at.oldest = Some(at.oldest.map_or(oldest, |have| have.min(oldest)));
            index.dirty = true;
        }
        Ok(page.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANNEL: Id = Id(10);
    const AUTHOR: Id = Id(20);

    fn data(messages: &[(u64, &str)]) -> Data {
        let mut data = Data::default();
        for (id, text) in messages {
            data.add(Id(*id), CHANNEL, AUTHOR, &words_of(text));
        }
        data
    }

    #[test]
    fn words_are_lower_case_and_split_on_anything_else() {
        let words: Vec<String> = words_of("Hello, wörld! it's 2 o'clock")
            .into_iter()
            .collect();
        assert_eq!(words, ["2", "clock", "hello", "it", "o", "s", "wörld"]);
    }

    #[test]
    fn every_word_has_to_match_somewhere_in_a_word() {
        let data = data(&[
            (1, "encrypted channels"),
            (2, "encrypted files"),
            (3, "channels"),
        ]);
        assert_eq!(data.find("encr"), vec![Id(2), Id(1)]);
        assert_eq!(data.find("ENCRYPTED chan"), vec![Id(1)]);
        assert_eq!(data.find("crypted"), vec![Id(2), Id(1)], "parts of words");
        assert_eq!(data.find("nnel"), vec![Id(3), Id(1)]);
        assert_eq!(
            data.find("ls"),
            Vec::<Id>::new(),
            "short: only the start of a word"
        );
        assert_eq!(data.find("  "), Vec::<Id>::new());
    }

    #[test]
    fn an_edit_replaces_the_old_words_and_a_delete_removes_them() {
        let mut d = data(&[(1, "old words here"), (2, "old words too")]);
        d.add(Id(1), CHANNEL, AUTHOR, &words_of("new text"));
        assert_eq!(d.find("old"), vec![Id(2)]);
        assert_eq!(d.find("new"), vec![Id(1)]);
        d.remove(Id(2));
        assert_eq!(d.find("old"), Vec::<Id>::new());
        assert!(!d.words.contains_key("too"), "words nobody uses are gone");
    }

    #[test]
    fn what_happens_while_it_is_not_in_memory_is_applied_when_it_loads() {
        let mut index = SearchIndex::new(None, e2ee::new_channel_key());
        index.apply(Pending::Add {
            id: Id(1),
            channel: CHANNEL,
            author: AUTHOR,
            words: words_of("later"),
        });
        assert!(index.data.is_none());
        assert_eq!(index.load().find("later"), vec![Id(1)]);
    }

    #[test]
    fn the_file_opens_only_with_its_key_and_holds_no_readable_words() {
        let dir = std::env::temp_dir().join(format!("hermes-index-{}", std::process::id()));
        let path = dir.join("index.bin");
        let key = e2ee::new_channel_key();
        let mut index = SearchIndex::new(Some(path.clone()), key.clone());
        index
            .load()
            .add(Id(1), CHANNEL, AUTHOR, &words_of("topsecretword"));
        index.dirty = true;
        index.save();
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.windows(13).any(|w| w == b"topsecretword"));

        let mut same = SearchIndex::new(Some(path.clone()), key);
        assert_eq!(same.load().find("topsecret"), vec![Id(1)]);
        let mut wrong = SearchIndex::new(Some(path), e2ee::new_channel_key());
        assert_eq!(wrong.load().find("topsecret"), Vec::<Id>::new());
        let _ = std::fs::remove_dir_all(dir);
    }
}
