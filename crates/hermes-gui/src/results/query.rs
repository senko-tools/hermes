//! What a search asks for: its words, its filters (from:, in:, has:...) and the snippet that
//! shows them.

use super::*;

/// How long typing pauses before the search runs by itself.
pub(super) const TYPING_PAUSE: std::time::Duration = std::time::Duration::from_millis(350);

/// How much text is shown around the first match.
pub(super) const SNIPPET_CHARS: usize = 220;

/// What a search's words ask for besides words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Filters {
    pub(super) words: String,
    pub(super) author: Option<Id>,
    pub(super) channel: Option<Id>,
    /// Only messages older than this.
    pub(super) before: Option<Id>,
    /// Only messages newer than this.
    pub(super) after: Option<Id>,
    pub(super) has: Option<SearchHas>,
    /// `from:` and `in:` that match nobody here: searched as words, and said so.
    pub(super) unresolved: Vec<String>,
}

impl Filters {
    pub(super) fn any(&self) -> bool {
        self.author.is_some()
            || self.channel.is_some()
            || self.before.is_some()
            || self.after.is_some()
            || self.has.is_some()
    }
}

/// Whether an opened message passes the filters the server may not know (an older one ignores
/// `after` and `has`, and encrypted messages are only known once opened).
pub(super) fn passes(m: &ChatMessage, f: &Filters) -> bool {
    let has = match f.has {
        None => true,
        Some(SearchHas::File) => !m.attachments.is_empty(),
        Some(SearchHas::Image) => m
            .attachments
            .iter()
            .any(|a| a.content_type.starts_with("image/")),
        Some(SearchHas::Link) => m.content.contains("http://") || m.content.contains("https://"),
    };
    has && f.after.is_none_or(|after| m.id > after) && f.before.is_none_or(|before| m.id < before)
}

/// Takes `from:name`, `in:channel`, `has:file|image|link` and `before:`, `after:` or
/// `during:YYYY-MM-DD` out of a search. What matches nothing stays in the words.
pub(super) fn filters(
    s: &hermes_client_core::store::InstanceStore,
    query: &str,
    space: Option<Id>,
    utc_offset: i64,
) -> Filters {
    let mut f = Filters::default();
    let (mut author, mut channel) = (None, None);
    let mut rest = Vec::new();
    let id_at = |ms: i64| Id::min_at_unix_ms(u64::try_from(ms).unwrap_or(0));
    for word in query.split_whitespace() {
        if let Some(kind) = word.strip_prefix("has:")
            && let Some(has) = SearchHas::from_name(kind)
        {
            f.has = Some(has);
            continue;
        }
        if let Some((name, date)) = word.split_once(':')
            && let Some((start, end)) = time::parse_day(date, utc_offset)
        {
            match name {
                "before" => {
                    f.before = Some(id_at(start));
                    continue;
                }
                "after" => {
                    f.after = Some(Id(id_at(end).0.saturating_sub(1)));
                    continue;
                }
                "during" | "on" => {
                    f.after = Some(Id(id_at(start).0.saturating_sub(1)));
                    f.before = Some(id_at(end));
                    continue;
                }
                _ => {}
            }
        }
        if let Some(name) = word.strip_prefix("from:") {
            let name = name.trim_start_matches('@').to_lowercase();
            let found = s
                .users
                .values()
                .find(|u| u.username.to_lowercase() == name || u.handle().to_lowercase() == name);
            if let Some(user) = found {
                author = Some(user.id);
                continue;
            }
            f.unresolved.push(format!(
                "Nobody called \u{201c}{name}\u{201d} is known here."
            ));
        } else if let Some(name) = word.strip_prefix("in:") {
            let name = name.trim_start_matches('#').to_lowercase();
            let found = space.and_then(|id| s.spaces.get(&id)).and_then(|state| {
                state
                    .channels
                    .values()
                    .find(|c| c.name.as_deref().is_some_and(|n| n.to_lowercase() == name))
            });
            if let Some(found) = found {
                channel = Some(found.id);
                continue;
            }
            f.unresolved.push(if space.is_none() {
                "in: works when searching one server.".to_owned()
            } else {
                format!("No channel called \u{201c}{name}\u{201d} here.")
            });
        }
        rest.push(word);
    }
    f.words = rest.join(" ");
    f.author = author;
    f.channel = channel;
    f
}

/// Whether `word` is one of the search filters (`from:`, `in:`, `has:`, the dates).
pub(super) fn is_filter_word(word: &str) -> bool {
    [
        "from:", "in:", "has:", "before:", "after:", "during:", "on:",
    ]
    .iter()
    .any(|p| word.len() > p.len() && word.to_lowercase().starts_with(p))
}

/// The words a search looks for (filters left out), lower case and without punctuation.
pub(super) fn search_words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|w| !is_filter_word(w))
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Filters finishing the last word typed: names after `from:`, channels after `in:`, kinds after
/// `has:`; the filters themselves while nothing is typed.
pub(super) fn filter_suggestions(
    s: &hermes_client_core::store::InstanceStore,
    space: Option<Id>,
    typed: &str,
) -> Vec<String> {
    const MAX: usize = 6;
    if typed.trim().is_empty() {
        let mut all = vec!["from:", "has:", "before:", "during:"];
        if space.is_some() {
            all.insert(1, "in:");
        }
        return all.into_iter().map(str::to_owned).collect();
    }
    if typed.ends_with(char::is_whitespace) {
        return Vec::new();
    }
    let last = typed.split_whitespace().last().unwrap_or_default();
    let lower = last.to_lowercase();
    if let Some(start) = lower.strip_prefix("from:") {
        let start = start.trim_start_matches('@');
        let mut names: Vec<String> = s
            .users
            .values()
            .map(|u| u.username.clone())
            .filter(|n| n.to_lowercase().starts_with(start) && n.to_lowercase() != start)
            .collect();
        names.sort();
        names.truncate(MAX);
        return names.into_iter().map(|n| format!("from:{n}")).collect();
    }
    if let Some(start) = lower.strip_prefix("in:") {
        let start = start.trim_start_matches('#');
        let Some(state) = space.and_then(|id| s.spaces.get(&id)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = state
            .channels
            .values()
            .filter_map(|c| c.name.clone())
            .filter(|n| n.to_lowercase().starts_with(start) && n.to_lowercase() != start)
            .collect();
        names.sort();
        names.truncate(MAX);
        return names.into_iter().map(|n| format!("in:{n}")).collect();
    }
    if let Some(start) = lower.strip_prefix("has:") {
        return SearchHas::ALL
            .into_iter()
            .map(SearchHas::as_str)
            .filter(|h| h.starts_with(start) && *h != start)
            .map(|h| format!("has:{h}"))
            .collect();
    }
    Vec::new()
}

/// The part of `text` around the first searched word (at most [`SNIPPET_CHARS`]), and where each
/// searched word is in it.
pub(super) fn snippet(text: &str, words: &[String]) -> (String, Vec<std::ops::Range<usize>>) {
    const BEFORE: usize = 60;
    let lower = text.to_lowercase();
    // Lower case of some letters is longer: then no marks, from the start.
    let same = lower.len() == text.len();
    let first = if same {
        words.iter().filter_map(|w| lower.find(w.as_str())).min()
    } else {
        None
    };
    let mut start = match first {
        Some(at) if at > BEFORE => text.floor_char_boundary(at - BEFORE),
        _ => 0,
    };
    // Start at a word.
    if start > 0
        && let Some(space) = text[start..].find(char::is_whitespace)
        && start + space < first.unwrap_or(0)
    {
        start += space + 1;
    }
    let end = text.floor_char_boundary((start + SNIPPET_CHARS).min(text.len()));
    let prefix = if start > 0 { "\u{2026}" } else { "" };
    let mut out = format!("{prefix}{}", &text[start..end]);
    if end < text.len() {
        out.push('\u{2026}');
    }
    if !same {
        return (out, Vec::new());
    }
    let body = &lower[start..end];
    let mut marks: Vec<std::ops::Range<usize>> = Vec::new();
    for word in words {
        let mut from = 0;
        while let Some(at) = body[from..].find(word.as_str()) {
            let begin = prefix.len() + from + at;
            marks.push(begin..begin + word.len());
            from += at + word.len().max(1);
        }
    }
    marks.sort_by_key(|r| r.start);
    // Overlapping marks become one.
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for mark in marks {
        match merged.last_mut() {
            Some(last) if mark.start <= last.end => last.end = last.end.max(mark.end),
            _ => merged.push(mark),
        }
    }
    (out, merged)
}

impl Shell {
    /// Searches once typing stops for a moment.
    pub(super) fn search_after_pause(&mut self, key: Key, cx: &mut Context<Self>) {
        let Some(page) = self.results.get_mut(&key) else {
            return;
        };
        page.typed += 1;
        let typed = page.typed;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let _ = this.update(cx, |this, cx| {
                if this.results.get(&key).is_some_and(|p| p.typed == typed) {
                    this.load_results(key, false, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn set_search_sort(&mut self, key: Key, sort: SearchSort, cx: &mut Context<Self>) {
        let Some(page) = self.results.get_mut(&key) else {
            return;
        };
        if page.sort == sort {
            return;
        }
        page.sort = sort;
        self.load_results(key, false, cx);
    }

    /// Puts a suggested filter in place of the one being typed.
    pub(super) fn complete_filter(
        &mut self,
        key: &Key,
        filter: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.results.get(key).and_then(|p| p.input.clone()) else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let kept = text
            .rsplit_once(char::is_whitespace)
            .map_or("", |(before, _)| before);
        let value = if kept.trim().is_empty() {
            format!("{filter} ")
        } else {
            format!("{} {filter} ", kept.trim_end())
        };
        input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        self.search_after_pause(key.clone(), cx);
    }
}
