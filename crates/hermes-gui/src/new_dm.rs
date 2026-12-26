//! "New message": start a DM or group DM with people I know, and "Add people" to a group.

use crate::ui::Named as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, Subscription, Window, div};
use hermes_client_core::InstanceId;
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::RelationshipKind;
use hermes_client_core::store::InstanceStore;

use crate::modal::{dialog, error_line, heading, paragraph};
use crate::shell::Shell;
use crate::theme::{self, px};

/// How many people the list shows; typing finds the rest.
const SHOWN: usize = 7;

pub struct NewDm {
    pub inst: InstanceId,
    /// The group people are added to; `None` for a new message.
    group: Option<Id>,
    chosen: Vec<Id>,
    input: Entity<InputState>,
    pub error: Option<String>,
    pub busy: bool,
    _events: Subscription,
}

impl Shell {
    pub fn open_new_dm(&mut self, inst: InstanceId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_people(inst, None, window, cx);
    }

    pub fn open_add_people(
        &mut self,
        inst: InstanceId,
        group: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_people(inst, Some(group), window, cx);
    }

    fn open_people(
        &mut self,
        inst: InstanceId,
        group: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find someone"));
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                // Enter takes the first one found, and with nothing typed it is done.
                InputEvent::PressEnter { .. } => {
                    let query = input.read(cx).value().trim().to_owned();
                    if query.is_empty() {
                        return this.submit_new_dm(cx);
                    }
                    let first = this.people_found(&query).first().copied();
                    if let Some(user) = first {
                        this.choose_person(user, window, cx);
                    }
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        );
        input.update(cx, |input, cx| input.focus(window, cx));
        self.cancel_closing("new-dm");
        self.new_dm = Some(NewDm {
            inst,
            group,
            chosen: Vec::new(),
            input,
            error: None,
            busy: false,
            _events: events,
        });
        cx.notify();
    }

    fn people_found(&self, query: &str) -> Vec<Id> {
        let Some(state) = &self.new_dm else {
            return Vec::new();
        };
        let store = self.core.store();
        let Some(s) = store.instance(&state.inst) else {
            return Vec::new();
        };
        let mut without = state.chosen.clone();
        let mut bots = state.chosen.is_empty();
        if let Some(group) = state.group.and_then(|id| s.channel(id)) {
            without.extend(group.recipients.iter().map(|u| u.id));
            bots = false;
        }
        find(s, query, &without, bots)
    }

    fn choose_person(&mut self, user: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &mut self.new_dm else {
            return;
        };
        state.error = None;
        match state.chosen.iter().position(|id| *id == user) {
            Some(at) => {
                state.chosen.remove(at);
            }
            None => state.chosen.push(user),
        }
        state.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn submit_new_dm(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.new_dm else {
            return;
        };
        if dialog.busy {
            return;
        }
        if dialog.chosen.is_empty() {
            dialog.error = Some("Pick at least one person.".to_owned());
            cx.notify();
            return;
        }
        let (inst, group, ids) = (dialog.inst.clone(), dialog.group, dialog.chosen.clone());
        dialog.busy = true;
        dialog.error = None;
        let core = self.core.clone();
        let target = inst.clone();
        self.run(
            cx,
            async move {
                let rest = core.rest(&target)?;
                let Some(group) = group else {
                    let created = rest.create_dm(ids).await.map_err(|e| e.to_string())?;
                    return Ok(created.id);
                };
                for user in ids {
                    rest.add_recipient(group, user)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                Ok(group)
            },
            move |this, result, window, cx| match result {
                Ok(channel) => {
                    this.close_later("new-dm", |s| s.new_dm = None, cx);
                    this.select(inst, channel, window, cx);
                }
                Err(err) => {
                    if let Some(dialog) = &mut this.new_dm {
                        dialog.busy = false;
                        dialog.error = Some(err);
                    }
                }
            },
        );
        cx.notify();
    }

    pub fn render_new_dm(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.new_dm.as_ref()?;
        let query = state.input.read(cx).value().trim().to_owned();
        let found = self.people_found(&query);
        let more = found.len().saturating_sub(SHOWN);
        let adding = state.group.is_some();
        let list = found.into_iter().take(SHOWN).filter_map(|user| {
            let (avatar, name, handle) = {
                let store = self.core.store();
                let u = store.instance(&state.inst)?.user(user)?;
                let avatar = self.avatar(&state.inst, Some(u), theme::AVATAR_SMALL);
                (avatar, u.name().to_owned(), u.handle())
            };
            let row = crate::ui::list_row(self, format!("people-{user}"), false, 40., cx)
                .aria_label(format!("{name}, {handle}"))
                .child(avatar)
                .child(div().min_w_0().truncate().child(name))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(handle),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose_person(user, window, cx);
                }));
            Some(row.into_any_element())
        });
        let list: Vec<AnyElement> = list.collect();
        let nobody = list.is_empty().then(|| {
            paragraph(if query.is_empty() {
                "Nobody else here yet."
            } else {
                "Nobody found among your friends and the people you share a server with."
            })
        });
        let chosen: Vec<AnyElement> = (state.chosen.iter())
            .map(|user| {
                let user = *user;
                let name = (self.core.store().instance(&state.inst))
                    .map(|s| s.display_name(None, user))
                    .unwrap_or_default();
                crate::ui::chip(self, format!("chosen-{user}"), name, true, cx)
                    .tip("Take out")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_person(user, window, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let accounts = (!adding).then(|| {
            self.account_picker(
                "new-dm-account",
                &state.inst,
                |this, inst, _| {
                    if let Some(dialog) = &mut this.new_dm {
                        dialog.inst = inst;
                        dialog.chosen.clear();
                        dialog.error = None;
                    }
                },
                cx,
            )
        });
        let go = match (state.busy, adding, state.chosen.len()) {
            (true, ..) => "Please wait…",
            (_, true, _) => "Add",
            (_, _, 0 | 1) => "Open",
            _ => "Create a group",
        };
        Some(dialog(
            "new-dm",
            440.,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(heading(if adding { "Add people" } else { "New message" }))
                .children(accounts.flatten())
                .children(
                    adding.then(|| paragraph("They can't read what was written before they came.")),
                )
                .when(!chosen.is_empty(), |d| {
                    d.child(div().flex().flex_wrap().gap(px(6.)).children(chosen))
                })
                .child(
                    crate::ui::TextField::new(&state.input)
                        .large()
                        .render(self, cx),
                )
                .child(div().flex().flex_col().children(list).children(nobody))
                .children((more > 0).then(|| paragraph(format!("{more} more: type a name."))))
                .children((state.error.clone()).map(|e| error_line(self, "new-dm-error", e, cx)))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            crate::ui::Button::new("new-dm-cancel", "Cancel")
                                .on_click(|this, _, cx| {
                                    this.close_later("new-dm", |s| s.new_dm = None, cx);
                                    cx.notify();
                                })
                                .render(self, cx),
                        )
                        .child(
                            crate::ui::Button::new("new-dm-go", go)
                                .primary()
                                .disabled(state.busy || state.chosen.is_empty())
                                .on_click(|this, _, cx| this.submit_new_dm(cx))
                                .render(self, cx),
                        ),
                ),
        ))
    }
}

/// The people the store knows whose name or handle has `query` in it, without me and `without`:
/// friends first, then those whose name starts with it, then by name.
pub fn find(store: &InstanceStore, query: &str, without: &[Id], bots: bool) -> Vec<Id> {
    let me = store.me_id();
    let query = query.trim_start_matches('@').to_lowercase();
    let mut found: Vec<_> = (store.users.values())
        .filter(|u| Some(u.id) != me && !without.contains(&u.id) && (bots || u.bot.is_none()))
        .filter_map(|u| {
            let name = u.name().to_lowercase();
            let handle = u.handle().to_lowercase();
            if !name.contains(&query) && !handle.contains(&query) {
                return None;
            }
            let friend = (store.relationships.get(&u.id))
                .is_some_and(|r| r.kind == RelationshipKind::Friend);
            let starts = name.starts_with(&query) || handle.starts_with(&query);
            Some((!friend, !starts, name, u.id))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(.., id)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_client_core::testing::fixtures;

    #[test]
    fn people_are_found_by_name_and_handle() {
        let mut store = fixtures::store();
        store
            .users
            .insert(Id(5), fixtures::user(5, "asa", Some("Åsa")));
        assert_eq!(find(&store, "åsa", &[], true), [Id(5)], "Unicode case");
        assert_eq!(find(&store, "@ASA", &[], true), [Id(5)], "by username");
        assert!(find(&store, "asa", &[Id(5)], true).is_empty(), "chosen");
        let all = find(&store, "", &[], true);
        assert!(all.contains(&Id(4)) && !all.contains(&store.me_id().unwrap()));
        assert!(find(&store, "nobody at all", &[], true).is_empty());
    }

    #[test]
    fn those_whose_name_starts_with_it_come_first() {
        let mut store = fixtures::store();
        for (id, name) in [(20, "xx-kim"), (21, "kim")] {
            store.users.insert(Id(id), fixtures::user(id, name, None));
        }
        assert_eq!(find(&store, "kim", &[], true), [Id(21), Id(20)]);
    }
}
