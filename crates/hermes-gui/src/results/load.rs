//! Opening a list, and loading its pages from the servers.

use super::*;

/// How many mentions are loaded per instance.
pub(super) const MENTIONS: u32 = 50;

/// Loaded results and, for a search, the total number of matches.
pub(super) type ResultPage = (Vec<(InstanceId, ChatMessage)>, Option<u64>);

impl Shell {
    /// Shows a results page, loading it unless it is a search or loaded already.
    pub fn open_results(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        if !self.results.contains_key(&key) {
            let (input, events) = if key.is_search() {
                let input = cx
                    .new(|cx| InputState::new(window, cx).placeholder("Search messages… (Enter)"));
                let event_key = key.clone();
                let events =
                    cx.subscribe_in(&input, window, move |this, _, event, _, cx| match event {
                        InputEvent::PressEnter { .. } => {
                            this.load_results(event_key.clone(), false, cx);
                        }
                        InputEvent::Change => this.search_after_pause(event_key.clone(), cx),
                        _ => {}
                    });
                (Some(input), Some(events))
            } else {
                (None, None)
            };
            self.results.insert(
                key.clone(),
                ResultsPage {
                    list: Items::default(),
                    input,
                    _input_events: events,
                    sort: SearchSort::Newest,
                    typed: 0,
                    origin: match &key {
                        Key::Search(inst, space) => (Some(inst.clone()), *space),
                        _ => (self.default_account(), None),
                    },
                },
            );
        }
        self.previous_page = Some(self.page.clone());
        self.page = Page::Results(key.clone());
        self.update_visible_channels();
        if let Some(input) = self.results.get(&key).and_then(|r| r.input.clone()) {
            input.update(cx, |input, cx| input.focus(window, cx));
        } else if !matches!(
            self.results.get(&key).map(|r| &r.list.items),
            Some(Remote::Ready(_) | Remote::Loading)
        ) {
            self.load_results(key, false, cx);
        }
        cx.notify();
    }

    /// Search in the channel's space, or the whole instance for a DM.
    pub fn search_from(
        &mut self,
        inst: InstanceId,
        channel: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let space = self
            .core
            .store()
            .instance(&inst)
            .and_then(|s| s.space_of(channel));
        self.open_results(Key::Search(inst, space), window, cx);
    }

    pub(super) fn load_results(&mut self, key: Key, append: bool, cx: &mut Context<Self>) {
        let query = self
            .results
            .get(&key)
            .and_then(|r| r.input.as_ref())
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let Some(page) = self.results.get_mut(&key) else {
            return;
        };
        let sort = page.sort;
        let state = &mut page.list;
        if append {
            state.loading_more = true;
        } else {
            state.items = Remote::Loading;
            state.total = None;
        }
        match key.clone() {
            Key::Search(inst, space) => {
                if query.is_empty() {
                    state.items = Remote::Idle;
                    cx.notify();
                    return;
                }
                state.searched = query.clone();
                let ranked = sort == SearchSort::Relevance;
                let offset = if append { state.next_offset } else { 0 };
                if !append {
                    state.ranked = ranked;
                    state.next_offset = 0;
                }
                let before = if append && !ranked {
                    state
                        .items
                        .ready()
                        .and_then(|l| l.last())
                        .map(|(_, m)| m.id)
                } else {
                    None
                };
                let f = self.core.store().instance(&inst).map_or_else(
                    || Filters {
                        words: query.clone(),
                        ..Filters::default()
                    },
                    |s| filters(s, &query, space, self.utc_offset),
                );
                if f.words.is_empty() && !f.any() {
                    state.items = Remote::Idle;
                    cx.notify();
                    return;
                }
                // A later page goes on from the last one shown, never past the date asked for.
                let before = match (before, f.before) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                let request = SearchQuery {
                    q: f.words.clone(),
                    space_id: space,
                    channel_id: f.channel,
                    author_id: f.author,
                    before,
                    after: f.after,
                    has: f.has,
                    limit: Some(PAGE),
                    sort: ranked.then_some(SearchSort::Relevance),
                    offset: (ranked && offset > 0).then_some(offset),
                };
                let core = self.core.clone();
                let done = key.clone();
                self.run(
                    cx,
                    async move {
                        let rest = core.rest(&inst)?;
                        let mut res = core.search_with(&rest, &inst, &request).await?;
                        core.open_messages(&inst, &mut res.messages).await;
                        res.messages.retain(|m| passes(m, &f));
                        Ok::<ResultPage, String>((
                            res.messages
                                .into_iter()
                                .map(|m| (inst.clone(), m))
                                .collect(),
                            (!append).then_some(res.total),
                        ))
                    },
                    move |this, result, _, cx| this.results_loaded(&done, append, result, cx),
                );
            }
            Key::SearchAll => {
                if query.is_empty() {
                    state.items = Remote::Idle;
                    cx.notify();
                    return;
                }
                state.searched = query.clone();
                // Servers rank on their own, so across them it is newest first.
                state.ranked = false;
                let before = if append {
                    state
                        .items
                        .ready()
                        .and_then(|l| l.last())
                        .map(|(_, m)| m.id)
                } else {
                    None
                };
                let accounts: Vec<(InstanceId, Filters)> = {
                    let store = self.core.store();
                    self.core
                        .instance_ids()
                        .into_iter()
                        .filter(|i| self.core.status(i) == ConnStatus::Connected)
                        .filter_map(|i| {
                            let f = filters(store.instance(&i)?, &query, None, self.utc_offset);
                            (!f.words.is_empty() || f.any()).then_some((i, f))
                        })
                        .collect()
                };
                if accounts.is_empty() {
                    state.items = Remote::Idle;
                    cx.notify();
                    return;
                }
                // Every account appends to the same list; the totals add up.
                for (inst, f) in accounts {
                    let before = match (before, f.before) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                    let request = SearchQuery {
                        q: f.words.clone(),
                        space_id: None,
                        channel_id: None,
                        author_id: f.author,
                        before,
                        after: f.after,
                        has: f.has,
                        limit: Some(PAGE),
                        sort: None,
                        offset: None,
                    };
                    let core = self.core.clone();
                    let done = key.clone();
                    self.run(
                        cx,
                        async move {
                            let rest = core.rest(&inst)?;
                            let mut res = core.search_with(&rest, &inst, &request).await?;
                            core.open_messages(&inst, &mut res.messages).await;
                            res.messages.retain(|m| passes(m, &f));
                            Ok::<ResultPage, String>((
                                res.messages
                                    .into_iter()
                                    .map(|m| (inst.clone(), m))
                                    .collect(),
                                (!append).then_some(res.total),
                            ))
                        },
                        move |this, result, _, cx| this.results_loaded(&done, true, result, cx),
                    );
                }
            }
            Key::Pins(inst, channel) => {
                let core = self.core.clone();
                let done = key.clone();
                self.run(
                    cx,
                    async move {
                        let rest = core.rest(&inst)?;
                        let mut list = rest.pins(channel).await?;
                        core.open_messages(&inst, &mut list).await;
                        Ok::<ResultPage, String>((
                            list.into_iter().map(|m| (inst.clone(), m)).collect(),
                            None,
                        ))
                    },
                    move |this, result, _, cx| this.results_loaded(&done, append, result, cx),
                );
            }
            Key::Threads(inst, channel) => {
                // In the server's order: those written in last first.
                state.ranked = true;
                let core = self.core.clone();
                let done = key.clone();
                self.run(
                    cx,
                    async move {
                        let list = core.threads(&inst, channel).await?;
                        Ok::<ResultPage, String>((
                            list.into_iter().map(|l| (inst.clone(), l.root)).collect(),
                            None,
                        ))
                    },
                    move |this, result, _, cx| this.results_loaded(&done, append, result, cx),
                );
            }
            // Read from this device when drawn.
            Key::Saved => {
                state.items = Remote::Ready(Vec::new());
            }
            Key::Mentions => {
                let instances = self.core.instance_ids();
                if instances.is_empty() {
                    state.items = Remote::Ready(Vec::new());
                    return;
                }
                // Every instance appends to the same list.
                for inst in instances {
                    let core = self.core.clone();
                    let done = key.clone();
                    self.run(
                        cx,
                        async move {
                            let rest = core.rest(&inst)?;
                            let mut list = rest.mentions(None, MENTIONS).await?;
                            core.open_messages(&inst, &mut list).await;
                            Ok::<ResultPage, String>((
                                list.into_iter().map(|m| (inst.clone(), m)).collect(),
                                None,
                            ))
                        },
                        move |this, result, _, cx| this.results_loaded(&done, true, result, cx),
                    );
                }
            }
        }
        cx.notify();
    }

    pub(super) fn results_loaded(
        &mut self,
        key: &Key,
        append: bool,
        result: Result<ResultPage, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.results.get_mut(key).map(|r| &mut r.list) else {
            return;
        };
        state.loading_more = false;
        match result {
            Ok((items, total)) => {
                if state.ranked {
                    state.next_offset += PAGE;
                }
                // Mentions and searching every account: the first answer replaces "Loading…".
                let append = append && matches!(state.items, Remote::Ready(_));
                state.add(append, items);
                match total {
                    // Each account's matches add up.
                    Some(total) if *key == Key::SearchAll && append => {
                        state.total = Some(state.total.unwrap_or(0) + total);
                    }
                    Some(total) => state.total = Some(total),
                    None => {}
                }
            }
            Err(err) if append && matches!(state.items, Remote::Ready(_)) => {
                self.error(format!("could not load more: {err}"), cx);
            }
            Err(err) => state.items = Remote::Failed(err),
        }
    }

    pub fn close_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.previous_page.take() {
            Some(Page::Chat(inst, channel)) => self.open_chat(inst, channel, window, cx),
            Some(page) if !matches!(page, Page::Results(_)) => {
                self.page = page;
                self.update_visible_channels();
            }
            _ => self.open_friends(cx),
        }
        cx.notify();
    }

    /// The menu actions that open a list of results: search, pins, mentions. `false` for any
    /// other.
    pub fn run_results_action(
        &mut self,
        target: &crate::menu_entries::Target,
        action: crate::menu_entries::Action,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> bool {
        use crate::menu_entries::{Action, Target};
        let key = match (target.clone(), action) {
            (Target::Space(inst, space), Action::SearchSpace) => Key::Search(inst, Some(space)),
            (Target::Channel(inst, channel), Action::ShowPins) => Key::Pins(inst, channel),
            (Target::Me(_), Action::ShowMentions) => Key::Mentions,
            _ => return false,
        };
        self.open_results(key, window, cx);
        true
    }
}
