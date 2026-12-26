//! Message lists with jump-to (PLAN.md section 15.1): Search (FTS over a space or a whole
//! instance), Mentions (recent mentions on every instance) and a channel's pinned messages.
//! Clicking a result opens its channel at that message. Parts: `query`, `load`, `render`.

use std::collections::HashMap;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, FontWeight, SharedString, Subscription, Window, div};
use hermes_client_core::gateway::ConnStatus;
use hermes_client_core::proto::api::{SearchHas, SearchQuery, SearchSort};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::Message as ChatMessage;
use hermes_client_core::{InstanceId, time, view};

use crate::shell::{Page, Shell};
use crate::theme::{self, px};
use crate::ui::HoverFill as _;

mod load;
mod query;
mod render;
use query::*;

pub const PAGE: u32 = 25;

/// Which list a results page shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// Search in a space, or (`None`) in every channel and DM of the instance.
    Search(InstanceId, Option<Id>),
    /// Search every account at once (#100), newest first.
    SearchAll,
    Mentions,
    Pins(InstanceId, Id),
    /// A channel's threads, by the messages they start from.
    Threads(InstanceId, Id),
    /// My saved messages on every instance (kept on this device).
    Saved,
}

impl Key {
    pub fn is_search(&self) -> bool {
        matches!(self, Key::Search(..) | Key::SearchAll)
    }
}

/// A list loaded over REST.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Remote<T> {
    #[default]
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Remote<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Remote::Ready(value) => Some(value),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Items {
    /// The query the results are for.
    pub searched: String,
    pub items: Remote<Vec<(InstanceId, ChatMessage)>>,
    /// All search matches (the list holds the loaded pages).
    pub total: Option<u64>,
    pub loading_more: bool,
    /// Best matches first: kept in the server's order, later pages by `next_offset`.
    pub ranked: bool,
    pub next_offset: u32,
}

impl Items {
    /// More search results exist than are loaded.
    pub fn has_more(&self) -> bool {
        match (self.total, self.items.ready()) {
            (Some(total), Some(items)) => (items.len() as u64) < total,
            _ => false,
        }
    }

    /// Adds results, newest first, without duplicates.
    pub fn add(&mut self, append: bool, items: Vec<(InstanceId, ChatMessage)>) {
        let mut list = match (append, std::mem::take(&mut self.items)) {
            (true, Remote::Ready(old)) => old,
            _ => Vec::new(),
        };
        for item in items {
            if !list.iter().any(|(i, m)| *i == item.0 && m.id == item.1.id) {
                list.push(item);
            }
        }
        if !self.ranked {
            list.sort_by_key(|(_, m)| std::cmp::Reverse(m.created_at()));
        }
        self.items = Remote::Ready(list);
    }
}

/// A results page: its list and, for a search, its field.
pub struct ResultsPage {
    pub list: Items,
    input: Option<Entity<InputState>>,
    _input_events: Option<Subscription>,
    /// The order a search asks for.
    sort: SearchSort,
    /// Counts what was typed: a search waits for a pause in typing.
    typed: u64,
    /// Where a search started (#100): the account and server its scope chips offer.
    origin: (Option<InstanceId>, Option<Id>),
}

/// The pages kept while the app runs.
pub type ResultsPages = HashMap<Key, ResultsPage>;

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_client_core::proto::models::{MessageKind, User};

    #[test]
    fn snippets_show_and_mark_the_words() {
        let words = search_words("Pizza from:bob \"friday!\"");
        assert_eq!(words, ["pizza", "friday"]);
        let (text, marks) = snippet("We had PIZZA on Friday, pizza again.", &words);
        assert_eq!(text, "We had PIZZA on Friday, pizza again.");
        let marked: Vec<&str> = marks.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(marked, ["PIZZA", "Friday", "pizza"]);
        // Far into a long text: the snippet starts near the word.
        let long = format!("{} needle here", "word ".repeat(100));
        let (text, marks) = snippet(&long, &["needle".to_owned()]);
        assert!(text.starts_with('\u{2026}'));
        assert_eq!(&text[marks[0].clone()], "needle");
        assert!(text.chars().count() <= SNIPPET_CHARS + 2);
    }

    #[test]
    fn filters_are_suggested_while_typed() {
        let s = hermes_client_core::store::InstanceStore::default();
        assert!(filter_suggestions(&s, None, "").contains(&"from:".to_owned()));
        assert!(!filter_suggestions(&s, None, "").contains(&"in:".to_owned()));
        assert_eq!(filter_suggestions(&s, None, "cats has:i"), ["has:image"]);
        assert_eq!(filter_suggestions(&s, None, "has:pi"), ["has:pinned"]);
        assert!(filter_suggestions(&s, None, "cats has:image ").is_empty());
        let f = filters(&s, "from:nobody soup", None, 0);
        assert_eq!(f.unresolved.len(), 1);
    }

    #[test]
    fn search_words_give_filters() {
        let s = hermes_client_core::store::InstanceStore::default();
        let f = filters(&s, "pizza has:image during:2026-10-31 HAS:nope", None, 0);
        assert_eq!(f.words, "pizza HAS:nope");
        assert_eq!(f.has, Some(SearchHas::Image));
        let (start, end) = time::parse_day("2026-10-31", 0).unwrap();
        assert_eq!(f.before, Some(Id::min_at_unix_ms(end as u64)));
        assert!(f.after.unwrap() < Id::min_at_unix_ms(start as u64));
        let f = filters(&s, "before:2026-13-01", None, 0);
        assert_eq!(f.words, "before:2026-13-01", "not a date: kept as words");
        assert!(!f.any());

        let mut m = msg(1);
        m.content = "see https://example.org".into();
        let link = Filters {
            has: Some(SearchHas::Link),
            ..Filters::default()
        };
        assert!(passes(&m, &link));
        let file = Filters {
            has: Some(SearchHas::File),
            ..Filters::default()
        };
        assert!(!passes(&m, &file));
    }

    #[test]
    fn people_are_found_by_the_name_they_show() {
        let mut s = hermes_client_core::store::InstanceStore::default();
        for (id, username, shown) in [
            (1, "bobby92", "Bob Smith"),
            (2, "al", "Twin"),
            (3, "bert", "Twin"),
        ] {
            let mut user = msg(id).author;
            user.id = Id(id);
            user.username = username.into();
            user.display_name = Some(shown.into());
            s.users.insert(user.id, user);
        }
        assert_eq!(
            split_words("soup from:\"Bob Smith\" x"),
            ["soup", "from:\"Bob Smith\"", "x"]
        );
        let f = filters(&s, "from:\"bob smith\" soup", None, 0);
        assert_eq!((f.author, f.words.as_str()), (Some(Id(1)), "soup"));
        assert_eq!(filters(&s, "from:bobby92", None, 0).author, Some(Id(1)));
        let f = filters(&s, "from:twin", None, 0);
        assert_eq!((f.author, f.unresolved.len()), (None, 1), "two of them");
        let suggested = |typed: &str| filter_suggestions(&s, None, typed);
        assert_eq!(suggested("soup from:\"Bob S"), ["from:\"Bob Smith\""]);
        assert_eq!(suggested("from:twi"), ["from:al", "from:bert"]);
        assert!(suggested("from:\"Bob Smith\"").is_empty());
    }

    fn msg(id: u64) -> ChatMessage {
        ChatMessage {
            id: Id(id << 22),
            channel_id: Id(1),
            author: User {
                id: Id(2),
                username: "a".into(),
                discriminator: None,
                display_name: None,
                avatar: None,
                status_text: None,
                banner: None,
                bot: None,
            },
            content: String::new(),
            reply_to: None,
            edited_at: None,
            deleted: false,
            pinned: false,
            kind: MessageKind::Default,
            attachments: vec![],
            reactions: vec![],
            mentions: Default::default(),
            poll: None,
            thread: None,
            webhook: false,
            nonce: None,
            e2ee: None,
            lock: Default::default(),
            message_key: None,
            controls: Vec::new(),
        }
    }

    #[test]
    fn results_merge_newest_first_without_duplicates() {
        let mut state = Items::default();
        state.add(false, vec![("a".into(), msg(1)), ("a".into(), msg(3))]);
        state.add(true, vec![("b".into(), msg(2)), ("a".into(), msg(3))]);
        let ids: Vec<u64> = state
            .items
            .ready()
            .unwrap()
            .iter()
            .map(|(_, m)| m.id.0 >> 22)
            .collect();
        assert_eq!(ids, [3, 2, 1]);
        state.total = Some(5);
        assert!(state.has_more());
        state.add(false, vec![]);
        assert_eq!(state.items, Remote::Ready(vec![]));
    }
}
