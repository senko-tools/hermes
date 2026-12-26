//! Drawing a list: its title, search aids, scopes and rows.

use super::*;
use crate::ui::Named as _;

pub(super) struct ResultLine {
    pub(super) inst: InstanceId,
    pub(super) channel: Id,
    pub(super) message: Id,
    pub(super) author: String,
    pub(super) when: String,
    pub(super) place: String,
    pub(super) text: String,
    /// It opens the thread of `message`, not its channel.
    pub(super) thread: bool,
    /// Where the searched words are in `text`.
    pub(super) marks: Vec<std::ops::Range<usize>>,
}

pub(super) fn result_row(
    shell: &Shell,
    n: usize,
    line: ResultLine,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let ResultLine {
        inst,
        channel,
        message,
        author,
        when,
        place,
        text,
        thread,
        marks,
    } = line;
    let marked = gpui_kit::HighlightStyle {
        background_color: Some(theme::alpha(theme::accent(), 0.25).into()),
        font_weight: Some(FontWeight::BOLD),
        ..gpui_kit::HighlightStyle::default()
    };
    let says = format!("{author}, {when}, {place}: {text}");
    let text = gpui_kit::StyledText::new(text)
        .with_highlights(marks.into_iter().map(move |range| (range, marked)));
    let row = div()
        .id(("result", n))
        .named(gpui_kit::Role::ListItem, says)
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(2.))
        .px(px(8.))
        .py(px(6.))
        .rounded(theme::radius_small())
        .cursor_pointer()
        .hover_fill(shell, theme::hover(), cx)
        .on_click(cx.listener(move |this, _, window, cx| {
            if thread {
                this.show_thread(inst.clone(), message, window, cx);
            } else {
                this.jump_to(inst.clone(), channel, message, window, cx);
            }
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::secondary_size())
                        .font_weight(FontWeight::BOLD)
                        .child(SharedString::from(author)),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(when),
                )
                .child(
                    div()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_secondary())
                        .max_w(px(220.))
                        .truncate()
                        .child(place),
                ),
        )
        .child(div().text_size(theme::secondary_size()).child(text));
    let key = SharedString::from(format!("result-{n}"));
    crate::ui::quiet_tab_stop(row, shell, &key, cx).into_any_element()
}

impl Shell {
    pub fn render_results(&self, key: Key, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (title, scope) = self.results_title(&key);
        let Some(page) = self.results.get(&key) else {
            return div().into_any_element();
        };
        let state = &page.list;
        let refresh_key = key.clone();
        let header = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(8.))
            .px(px(16.))
            .py(px(10.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(theme::body_size())
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(scope),
                    )
                    .child(
                        crate::ui::Button::new("results-refresh", "Refresh")
                            .on_click(move |this, _, cx| {
                                this.load_results(refresh_key.clone(), false, cx);
                            })
                            .render(self, cx),
                    )
                    .child(
                        crate::ui::Button::new("results-close", "Close")
                            .on_click(|this, window, cx| this.close_results(window, cx))
                            .render(self, cx),
                    ),
            )
            .children(
                page.input
                    .as_ref()
                    .map(|input| crate::ui::TextField::new(input).large().render(self, cx)),
            )
            .children(self.search_aids(&key, page, cx));

        let mut list: Vec<AnyElement> = Vec::new();
        let muted = |text: String| {
            div()
                .text_size(theme::secondary_size())
                .text_color(theme::text_tertiary())
                .child(text)
                .into_any_element()
        };
        if key == Key::Saved {
            list.extend(self.saved_rows(cx));
        } else {
            match &state.items {
            Remote::Idle => list.push(muted(if key.is_search() {
                "Type to search: every word must appear somewhere in the message. Narrow it with \
                 from:, in:, has:, before:, after: or during:."
                    .to_owned()
            } else {
                "Loading…".to_owned()
            })),
            Remote::Loading => list.push(theme::skeleton("results", 5)),
            Remote::Failed(err) => list.push(
                div()
                    .text_size(theme::secondary_size())
                    .text_color(theme::danger())
                    .child(format!("Could not load: {err}"))
                    .into_any_element(),
            ),
            Remote::Ready(items) if items.is_empty() => list.push(match &key {
                Key::Search(..) | Key::SearchAll => theme::empty_state(
                    "search",
                    crate::assets::SEARCH,
                    "Nothing found",
                    format!("Nothing found for “{}”.", state.searched),
                ),
                Key::Mentions => theme::empty_state(
                    "mentions",
                    crate::assets::AT,
                    "No mentions",
                    "Nobody mentioned you yet.",
                ),
                Key::Pins(..) => theme::empty_state(
                    "pins",
                    crate::assets::PIN,
                    "Nothing pinned",
                    "Right-click a message and choose Pin.",
                ),
                Key::Threads(..) => theme::empty_state(
                    "threads",
                    crate::assets::CHAT,
                    "No threads",
                    "Right-click a message and choose Reply in thread.",
                ),
                Key::Saved => div().into_any_element(),
            }),
            Remote::Ready(items) => {
                if let (true, Some(total)) = (key.is_search(), state.total) {
                    list.push(muted(format!(
                        "{total} result{}",
                        if total == 1 { "" } else { "s" }
                    )));
                }
                let words = search_words(&state.searched);
                let lines = self.result_lines(&key, items, &words);
                for (n, line) in lines.into_iter().enumerate() {
                    list.push(self.result_row(n, line, cx));
                }
                if state.has_more() {
                    let more_key = key.clone();
                    list.push(
                        crate::ui::Button::new(
                            "results-more",
                            if state.loading_more {
                                "Loading…"
                            } else {
                                "Load more"
                            },
                        )
                        .disabled(state.loading_more)
                        .on_click(move |this, _, cx| {
                            this.load_results(more_key.clone(), true, cx);
                        })
                        .render(self, cx)
                        .into_any_element(),
                    );
                }
            }
        }
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .child(
                div()
                    .id("results-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(px(6.))
                    .p(px(12.))
                    .overflow_y_scroll()
                    .children(list),
            )
            .into_any_element()
    }

    /// My saved messages on every instance, the latest saved first; each opens where it was
    /// said and can be let go.
    pub(super) fn saved_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let store = self.core.store();
        let mut saved: Vec<(InstanceId, hermes_client_core::channel_keys::SavedMessage)> = self
            .core
            .instance_ids()
            .into_iter()
            .flat_map(|inst| {
                self.core
                    .saved_messages(&inst)
                    .into_iter()
                    .map(move |s| (inst.clone(), s))
            })
            .collect();
        saved.sort_by_key(|(_, s)| std::cmp::Reverse(s.saved_at));
        if saved.is_empty() {
            return vec![theme::empty_state(
                "saved",
                crate::assets::BOOKMARK,
                "Nothing saved",
                "Right-click a message and choose Save message.",
            )];
        }
        saved
            .into_iter()
            .enumerate()
            .map(|(n, (inst, item))| {
                let place = store
                    .instance(&inst)
                    .and_then(|s| Some(view::channel_title(s, s.channel(item.channel)?)))
                    .unwrap_or_else(|| "a channel".into());
                let when = time::format(
                    item.message.timestamp_ms() as i64,
                    "%Y-%m-%d %H:%M",
                    self.utc_offset,
                );
                let (remove_inst, message) = (inst.clone(), item.message);
                let line = ResultLine {
                    inst,
                    channel: item.channel,
                    message: item.message,
                    author: item.author,
                    when,
                    place,
                    text: item.text,
                    thread: false,
                    marks: Vec::new(),
                };
                div()
                    .flex()
                    .items_start()
                    .gap(px(4.))
                    .child(div().flex_1().min_w_0().child(self.result_row(n, line, cx)))
                    .child(
                        crate::ui::tip_button(
                            self,
                            ("saved-remove", n),
                            crate::assets::CLOSE,
                            "Remove from saved",
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.core.set_saved(&remove_inst, message, None);
                            cx.notify();
                        })),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// The heading and scope of a results page.
    pub(super) fn results_title(&self, key: &Key) -> (String, String) {
        let store = self.core.store();
        match key {
            Key::Search(inst, space) => {
                let scope = space
                    .and_then(|sp| store.instance(inst)?.spaces.get(&sp))
                    .map_or_else(
                        || {
                            if self.several_accounts() {
                                format!("everywhere as {}", self.core.account_label(inst))
                            } else {
                                format!("everywhere on {inst}")
                            }
                        },
                        |sp| sp.space.name.clone(),
                    );
                ("Search".into(), scope)
            }
            Key::SearchAll => ("Search".into(), "all your accounts".into()),
            Key::Mentions => ("Mentions".into(), "Recent messages that mention you".into()),
            Key::Saved => (
                "Saved messages".into(),
                "Kept on this device, sealed like your drafts".into(),
            ),
            Key::Pins(inst, channel) | Key::Threads(inst, channel) => {
                let name = store
                    .instance(inst)
                    .and_then(|s| Some(view::channel_title(s, s.channel(*channel)?)))
                    .unwrap_or_default();
                let title = if matches!(key, Key::Pins(..)) {
                    "Pinned messages"
                } else {
                    "Threads"
                };
                (title.into(), name)
            }
        }
    }

    /// Under the search field: the order, the filters understood, what matched nobody, and
    /// filters to finish the one being typed.
    pub(super) fn search_aids(
        &self,
        key: &Key,
        page: &ResultsPage,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Searching every account: one of them suggests names; what one does not know,
        // another may, so nothing is said to match nobody.
        let all = *key == Key::SearchAll;
        let (inst, space) = match key {
            Key::Search(inst, space) => (inst.clone(), *space),
            Key::SearchAll => (page.origin.0.clone()?, None),
            _ => return None,
        };
        let space = &space;
        let input = page.input.as_ref()?;
        let typed = input.read(cx).value().to_string();
        let store = self.core.store();
        let s = store.instance(&inst)?;
        let ranks = !all && s.has_feature(hermes_client_core::proto::compat::features::SEARCH_RANK);
        let mut f = filters(s, &typed, *space, self.utc_offset);
        if all {
            f.unresolved.clear();
        }
        let suggestions = filter_suggestions(s, *space, &typed);
        drop(store);

        let mut row: Vec<AnyElement> = self.search_scopes(key, page, cx);
        if !row.is_empty() && ranks {
            row.push(
                div()
                    .w(px(1.))
                    .h(px(16.))
                    .bg(theme::border())
                    .into_any_element(),
            );
        }
        if ranks {
            for (n, (sort, name)) in [
                (SearchSort::Newest, "Newest"),
                (SearchSort::Relevance, "Best match"),
            ]
            .into_iter()
            .enumerate()
            {
                let sort_key = key.clone();
                row.push(
                    crate::ui::chip(self, ("search-sort", n), name, page.sort == sort, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_search_sort(sort_key.clone(), sort, cx);
                        }))
                        .into_any_element(),
                );
            }
        }
        // The filters understood, as they were typed.
        let kept = split_words(&f.words);
        let understood: Vec<String> = split_words(&typed)
            .into_iter()
            .filter(|w| is_filter_word(w) && !kept.contains(w))
            .map(str::to_owned)
            .collect();
        if !understood.is_empty() && !row.is_empty() {
            row.push(
                div()
                    .w(px(1.))
                    .h(px(16.))
                    .bg(theme::border())
                    .into_any_element(),
            );
        }
        for (n, word) in understood.into_iter().enumerate() {
            row.push(
                div()
                    .id(("search-filter", n))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme::radius_small())
                    .bg(theme::accent_soft())
                    .text_size(theme::caption_size())
                    .text_color(theme::accent())
                    .child(word)
                    .into_any_element(),
            );
        }
        for (n, suggestion) in suggestions.into_iter().enumerate() {
            let complete_key = key.clone();
            let label = suggestion.clone();
            row.push(
                div()
                    .id(("search-suggest", n))
                    .named(gpui_kit::Role::Button, label.clone())
                    .map(|d| {
                        crate::ui::quiet_tab_stop(
                            d,
                            self,
                            &SharedString::from(format!("search-suggest-{n}")),
                            cx,
                        )
                    })
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme::radius_small())
                    .border_1()
                    .border_color(theme::border())
                    .cursor_pointer()
                    .hover_fill(self, theme::hover(), cx)
                    .text_size(theme::caption_size())
                    .text_color(theme::text_secondary())
                    .child(crate::ui::tint(
                        div().child(label),
                        format!("search-suggest-{n}-text"),
                        self.is_hovered(&crate::ui::fill_key(&("search-suggest", n).into())),
                        theme::text_secondary(),
                        theme::accent(),
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.complete_filter(&complete_key, suggestion.clone(), window, cx);
                    }))
                    .into_any_element(),
            );
        }
        let warnings = f.unresolved.into_iter().map(|text| {
            div()
                .text_size(theme::caption_size())
                .text_color(theme::warning())
                .child(text)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .children(row),
                )
                .children(warnings)
                .into_any_element(),
        )
    }

    pub(super) fn result_lines(
        &self,
        key: &Key,
        items: &[(InstanceId, ChatMessage)],
        words: &[String],
    ) -> Vec<ResultLine> {
        let store = self.core.store();
        items
            .iter()
            .filter_map(|(inst, m)| {
                let s = store.instance(inst)?;
                let space = s.space_of(m.channel_id);
                let place = s
                    .channel(m.channel_id)
                    .map(|c| view::channel_title(s, c))
                    .unwrap_or_else(|| "a channel".into());
                let place = match (key, space.and_then(|sp| s.spaces.get(&sp))) {
                    (Key::Mentions, Some(sp)) => format!("{place} · {}", sp.space.name),
                    (Key::Mentions, None) if !self.several_accounts() => {
                        format!("{place} · {inst}")
                    }
                    (Key::Threads(..), _) => {
                        let count = s.threads.get(&m.id).map_or(0, |t| t.messages);
                        let new = if s.unread(m.id) { " · new" } else { "" };
                        format!("{}{new}", crate::channel::thread::replies(count))
                    }
                    _ => place,
                };
                let text = view::plain_text(s, space, &m.content, 4000);
                let (text, marks) = if text.is_empty() && !m.attachments.is_empty() {
                    (
                        hermes_client_core::files::summary(&m.attachments),
                        Vec::new(),
                    )
                } else {
                    snippet(&text, words)
                };
                Some(ResultLine {
                    inst: inst.clone(),
                    channel: m.channel_id,
                    message: m.id,
                    author: s.author_name(space, m),
                    when: time::format(m.created_at() as i64, "%Y-%m-%d %H:%M", self.utc_offset),
                    place,
                    text,
                    thread: matches!(key, Key::Threads(..)),
                    marks,
                })
            })
            .collect()
    }

    /// One result: who and when, where, and the text with the searched words marked. With
    /// several accounts, the account's bar and, on hover, its mark (#100).
    pub(super) fn result_row(
        &self,
        n: usize,
        line: ResultLine,
        cx: &mut Context<Shell>,
    ) -> AnyElement {
        let bar = self.account_bar(&line.inst);
        let mark = self.account_hover_mark(
            &line.inst,
            self.is_hovered(&format!("result-{n}-wrap")),
            SharedString::from(format!("result-mark-{n}")),
        );
        let row = result_row(self, n, line, cx);
        if bar.is_none() && mark.is_none() {
            return row;
        }
        div()
            .id(("result-wrap", n))
            .on_hover(self.track_hover(format!("result-{n}-wrap"), cx))
            .relative()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(div().flex_1().min_w_0().child(row))
            .children(mark)
            .children(bar)
            .into_any_element()
    }

    /// The chips that change what a search covers (#100), with several accounts: the server
    /// it started in, that account, or all of them. The query goes along.
    pub(super) fn search_scopes(
        &self,
        key: &Key,
        page: &ResultsPage,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !self.several_accounts() {
            return Vec::new();
        }
        let (Some(inst), space) = page.origin.clone() else {
            return Vec::new();
        };
        let mut scopes: Vec<(Key, &str)> = Vec::new();
        if let Some(space) = space {
            scopes.push((Key::Search(inst.clone(), Some(space)), "This server"));
        }
        scopes.push((Key::Search(inst, None), "This account"));
        scopes.push((Key::SearchAll, "All accounts"));
        scopes
            .into_iter()
            .enumerate()
            .map(|(n, (scope, label))| {
                let from = key.clone();
                let chosen = scope == *key;
                crate::ui::chip(self, ("search-scope", n), label, chosen, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.switch_search_scope(&from, scope.clone(), window, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// Moves a search to another scope, with what was typed and where it started.
    pub(super) fn switch_search_scope(
        &mut self,
        from: &Key,
        to: Key,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *from == to {
            return;
        }
        let Some(old) = self.results.get(from) else {
            return;
        };
        let origin = old.origin.clone();
        let query = old
            .input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        // Closing goes back to where the search was opened from, not to the other scope.
        let back = self.previous_page.clone();
        self.open_results(to.clone(), window, cx);
        self.previous_page = back;
        let Some(page) = self.results.get_mut(&to) else {
            return;
        };
        page.origin = origin;
        if let Some(input) = page.input.clone() {
            input.update(cx, |input, cx| input.set_value(query, window, cx));
        }
        self.load_results(to, false, cx);
    }
}
