//! A server's channel list: categories, channels and who is in voice.

use super::*;

impl Shell {
    pub(super) fn open_page_channel(&self) -> Option<(InstanceId, Id)> {
        match &self.page {
            Page::Chat(inst, channel) | Page::Voice(inst, channel) => {
                Some((inst.clone(), *channel))
            }
            Page::Friends | Page::Results(_) => None,
        }
    }

    /// For moderators, while someone waits for them: how many reports are open.
    fn reports_row(
        &self,
        inst: &InstanceId,
        space: Id,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = (self.core.store().instance(inst))
            .and_then(|s| Some(s.spaces.get(&space)?.open_reports))
            .filter(|open| *open > 0)?;
        let text = if open == 1 {
            "1 open report".to_owned()
        } else {
            format!("{open} open reports")
        };
        let inst = inst.clone();
        let id = format!("reports-{space}");
        let row = crate::ui::list_row(self, id, false, theme::ROW_HEIGHT, cx)
            .aria_label(text.clone())
            .text_size(theme::secondary_size())
            .text_color(theme::warning())
            .child(icon(assets::BELL, 16., theme::warning()))
            .child(div().flex_1().min_w_0().truncate().child(text))
            .on_click(cx.listener(move |this, _, window, cx| {
                let tab = crate::space_settings::Tab::Reports;
                this.open_space_settings(inst.clone(), space, tab, window, cx);
            }));
        Some(row.into_any_element())
    }

    pub(super) fn space_rows(
        &self,
        inst: InstanceId,
        space: Id,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let selected = self
            .open_page_channel()
            .filter(|(i, _)| *i == inst)
            .map(|(_, c)| c);
        let tree_rows: Vec<Row> = {
            let store = self.core.store();
            let core = &self.core;
            let mut out = Vec::new();
            if let Some(s) = store.instance(&inst) {
                tree::space_rows(
                    s,
                    &inst,
                    space,
                    &self.collapsed,
                    selected,
                    &|i, u| core.is_speaking(i, u),
                    &mut out,
                );
            }
            out
        };
        let mut rows = self.instance_notices(cx);
        rows.extend(self.reports_row(&inst, space, cx));
        let show_people = self.config.sidebar.show_voice_users;
        let mut tree_rows = tree_rows
            .into_iter()
            .filter(|row| show_people || !matches!(row, Row::VoiceUser { .. }))
            .peekable();
        // The category last opened by a click, and how many of its rows came so far: they fade
        // in one after another.
        let mut opening: Option<(Id, u32)> = None;
        // What each row is, for where a drop near it lands: a category is open when its
        // channels show under it.
        if tree_rows.peek().is_some() && !self.first_server.replace(true) {
            tracing::info!(
                elapsed_ms = self.launched.elapsed().as_millis(),
                "first server drawn"
            );
        }
        {
            let mut shapes = self.sidebar_order.borrow_mut();
            shapes.clear();
            let mut category = None;
            for row in tree_rows.clone() {
                match row {
                    Row::Category { id, .. } => {
                        shapes.insert(id, (Shape::Category { open: false }, false));
                        category = Some(id);
                    }
                    Row::Channel { id, nested, .. } => {
                        shapes.insert(id, (Shape::Channel, nested));
                        if let Some(c) = category.take().filter(|_| nested) {
                            shapes.insert(c, (Shape::Category { open: true }, false));
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut index = 0;
        while let Some(tree_row) = tree_rows.next() {
            // The space itself is the header above the list.
            if matches!(tree_row, Row::Space { .. }) {
                continue;
            }
            match &tree_row {
                Row::Category { id, .. } => {
                    opening = self
                        .category_opened
                        .get(&(inst.clone(), *id))
                        .map(|generation| (*id, *generation));
                    index = 0;
                }
                Row::Channel { nested: false, .. } => opening = None,
                _ => {}
            }
            let stagger = opening.map(|(category, generation)| {
                index += 1;
                (format!("open-{category}-{generation}"), index)
            });
            let stagger = move |element: AnyElement| match &stagger {
                Some((key, n)) => stagger_in(element, key, *n),
                None => element,
            };
            let block = match &tree_row {
                Row::Channel {
                    kind: ChannelKind::Voice,
                    selected,
                    connected,
                    badge,
                    nested,
                    id,
                    ..
                } => RowState::of(*selected, *connected, *badge).map(|s| (s, *nested, *id)),
                _ => None,
            };
            let Some((state, nested, id)) = block else {
                rows.push(stagger(self.render_tree_row(tree_row, false, cx)));
                continue;
            };
            // Highlighted: the channel's highlight goes around the people in it too.
            let block_key = format!("voice-block-{id}");
            let from = self.tint_from(&block_key, Some(state)).unwrap_or(state);
            let reach = self.row_reach();
            let head = self.render_channel_row(tree_row, Some(state), cx);
            let mut people = Vec::new();
            while let Some(Row::VoiceUser {
                inst,
                channel,
                user,
                name,
                muted,
                deafened,
                speaking,
                nested,
                dm,
                ..
            }) = tree_rows.next_if(|r| matches!(r, Row::VoiceUser { .. }))
            {
                people.push(self.render_voice_user(
                    inst,
                    channel,
                    user,
                    name,
                    muted,
                    deafened,
                    speaking,
                    nested,
                    dm,
                    Some(state),
                    cx,
                ));
            }
            rows.push(stagger(
                div()
                    .id(SharedString::from(format!("voice-block-{id}")))
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .pb(px(if people.is_empty() { 0. } else { 4. }))
                    .rounded(theme::row_radius())
                    .map(|d| reach_left(d, reach, if nested { 10. } else { 0. }, 0.))
                    .overflow_hidden()
                    .child(state_fill(&block_key, state, from, false))
                    // The block itself stays still: its rows light up one at a time, clear of
                    // the bar on the left.
                    .child(state_bar(&block_key, state, from))
                    .child(head)
                    .children(people)
                    .into_any_element(),
            ));
        }
        rows
    }

    pub(super) fn render_tree_row(
        &self,
        tree_row: Row,
        many: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match tree_row {
            // Never reaches here: the header stands for it.
            Row::Space { .. } => div().into_any_element(),
            Row::Category {
                inst,
                id,
                name,
                collapsed,
                badge,
                drag,
            } => {
                let node = Node::Category(inst.clone(), id);
                let target = Target::Channel(inst.clone(), id);
                let open_inst = inst.clone();
                let add = drag.is_some().then(|| {
                    let inst = inst.clone();
                    div()
                        .id(SharedString::from(format!("category-add-{id}")))
                        .named(
                            gpui_kit::Role::Button,
                            format!("Create a channel in {name}"),
                        )
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(theme::radius_small())
                        .cursor_pointer()
                        .hover_fill(self, theme::hover(), cx)
                        .child(crate::ui::tint(
                            icon(assets::PLUS, 16., theme::category_text()),
                            format!("category-add-{id}-icon"),
                            self.is_hovered(&crate::ui::fill_key(
                                &SharedString::from(format!("category-add-{id}")).into(),
                            )),
                            theme::category_text(),
                            theme::accent(),
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.run_action(
                                Target::Channel(inst.clone(), id),
                                crate::menu_entries::Action::CreateChannel,
                                window,
                                cx,
                            );
                        }))
                });
                let row_key = SharedString::from(format!("category-{id}"));
                let row_hot = self.is_hovered(&row_key);
                let element = div()
                    .id(row_key.clone())
                    .named(
                        gpui_kit::Role::Button,
                        rail::with_badge(name.clone(), badge),
                    )
                    .aria_expanded(!collapsed)
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.))
                    .h(px(28.))
                    .mt(px(10.))
                    .pl(px(8.))
                    .cursor_pointer()
                    .text_size(theme::secondary_size())
                    .text_color(theme::category_text())
                    .on_hover(self.track_hover(row_key.clone(), cx))
                    .child(crate::ui::tint(
                        div().min_w_0().truncate().child(name.clone()),
                        format!("{row_key}-text"),
                        row_hot,
                        theme::category_text(),
                        theme::accent(),
                    ))
                    // The chevron turns to point right as the category folds, and back.
                    .child(crate::ui::chevron_tinted(
                        |c| icon(assets::CHEVRON_DOWN, 14., c),
                        format!("category-chevron-{id}"),
                        !collapsed,
                        row_hot,
                        theme::category_text(),
                        theme::accent(),
                    ))
                    .child(div().flex_1())
                    .children(self.badge(&format!("category-{id}"), badge))
                    .children(add)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Err(err) = this.collapsed.toggle(&node) {
                            this.error(format!("could not save the sidebar state: {err}"), cx);
                        }
                        // Opening it: its rows fade in, one after another.
                        if collapsed {
                            *this
                                .category_opened
                                .entry((open_inst.clone(), id))
                                .or_default() += 1;
                        }
                        cx.notify();
                    }));
                let element = self.with_drag(element, drag, name, cx);
                let element = crate::ui::quiet_tab_stop(element, self, &row_key, cx);
                self.with_menu(element, target, cx).into_any_element()
            }
            channel @ Row::Channel { .. } => self.render_channel_row(channel, None, cx),
            Row::VoiceUser {
                inst,
                channel,
                user,
                name,
                muted,
                deafened,
                speaking,
                nested,
                dm,
                ..
            } => self.render_voice_user(
                inst, channel, user, name, muted, deafened, speaking, nested, dm, None, cx,
            ),
            Row::NewDm { inst } => {
                crate::ui::list_row(self, format!("new-dm-{inst}"), false, theme::ROW_HEIGHT, cx)
                    .aria_label(format!("New message as {}", self.core.account_label(&inst)))
                    .text_size(theme::body_size())
                    .child(icon(assets::PLUS, 18., theme::text_tertiary()))
                    .child(if many {
                        format!("New message as {}", self.core.account_label(&inst))
                    } else {
                        "New message".to_owned()
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_new_dm(inst.clone(), window, cx);
                    }))
                    .into_any_element()
            }
            Row::Requests { count, .. } => section_heading_owned(format!("REQUESTS ({count})")),
            Row::Request {
                inst,
                id,
                name,
                peer,
                selected,
                ..
            } => {
                let target = Target::Channel(inst.clone(), id);
                let avatar = self.dm_avatar(&inst, peer);
                let (open_inst, accept_inst) = (inst.clone(), inst);
                let element = crate::ui::list_row(self, format!("request-{id}"), selected, 44., cx)
                    .aria_label(format!("Message request from {name}"))
                    .children(self.account_bar(&open_inst))
                    .child(avatar)
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .children(self.account_hover_mark(
                        &open_inst,
                        self.is_hovered(&format!("request-{id}-hover")),
                        format!("request-account-{open_inst}-{id}"),
                    ))
                    .child(
                        crate::ui::tip_button(
                            self,
                            SharedString::from(format!("request-accept-{id}")),
                            assets::CHECK,
                            "Accept",
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.run_action(
                                    Target::Channel(accept_inst.clone(), id),
                                    crate::menu_entries::Action::AcceptRequest,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(open_inst.clone(), id, window, cx);
                    }));
                self.with_menu(element, target, cx).into_any_element()
            }
            Row::Dm {
                inst,
                id,
                name,
                peer,
                badge,
                selected,
                connected,
                ..
            } => {
                let target = Target::Channel(inst.clone(), id);
                let avatar = self.dm_avatar(&inst, peer);
                let typing =
                    self.config.buffer.show_typing
                        && self.core.store().instance(&inst).is_some_and(|s| {
                            !s.typing(id, hermes_client_core::now_ms()).is_empty()
                        });
                // A 1:1 conversation with someone offline is dimmed, like the member list (#15).
                let offline = peer.is_some_and(|peer| {
                    self.core.store().instance(&inst).is_some_and(|s| {
                        s.status(peer) == hermes_client_core::proto::models::Status::Offline
                    })
                }) && !selected
                    && !(badge.unread || badge.mentions > 0);
                let element =
                    crate::ui::list_row(self, format!("dm-{inst}-{id}"), selected, 44., cx)
                        .aria_label(rail::with_badge(name.clone(), badge))
                        .children(self.account_bar(&inst))
                        .when(badge.unread || badge.mentions > 0, |d| {
                            d.text_color(theme::text())
                        })
                        .when(offline, |d| d.text_color(theme::text_tertiary()))
                        .child(div().when(offline, |d| d.opacity(0.45)).child(avatar))
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        // They are writing something: dots beside their name.
                        .when(typing, |d| {
                            d.child(crate::channel::typing_dots(
                                SharedString::from(format!("dm-typing-{id}")),
                                theme::text_secondary(),
                            ))
                        })
                        .when(connected, |d| {
                            d.child(icon(assets::PHONE, 16., theme::speaking()))
                        })
                        .children(self.account_hover_mark(
                            &inst,
                            self.is_hovered(&format!("dm-{inst}-{id}-hover")),
                            format!("dm-account-{inst}-{id}"),
                        ))
                        .children(self.badge(&format!("dm-{id}"), badge));
                let element = self.with_window_click(element, (inst.clone(), id), cx);
                let element = element.on_click(cx.listener(move |this, _, window, cx| {
                    this.select(inst.clone(), id, window, cx);
                }));
                self.with_menu(element, target, cx).into_any_element()
            }
        }
    }

    /// A channel's row. `block`: the state of the highlighted block around it, which draws it.
    pub(super) fn render_channel_row(
        &self,
        tree_row: Row,
        block: Option<RowState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let in_block = block.is_some();
        let Row::Channel {
            inst,
            id,
            kind,
            name,
            nested,
            badge,
            selected,
            drag,
            muted,
            connected,
        } = tree_row
        else {
            return div().into_any_element();
        };
        let glyph = match kind {
            ChannelKind::Voice => assets::VOLUME,
            ChannelKind::Feed => assets::FEED,
            _ => assets::POUND,
        };
        let target = Target::Channel(inst.clone(), id);
        let window_inst = inst.clone();
        let strong = selected || connected || badge.unread || badge.mentions > 0;
        // Rows that keep their text and icon under the pointer.
        let lit_still = selected || connected || in_block;
        let state = RowState::of(selected, connected, badge).filter(|_| !in_block);
        let row_key = format!("channel-{id}");
        let from = self.tint_from(&row_key, state);
        let reach = self.row_reach();
        let timer = connected.then(|| self.time_in_voice(&inst)).flatten();
        let indent = if nested && !in_block { 10. } else { 0. };
        let rest_text = if muted {
            theme::text_tertiary()
        } else if strong {
            theme::text()
        } else {
            theme::channel_text()
        };
        let rest_icon = if connected {
            theme::success()
        } else {
            theme::icon_color()
        };
        let hover_to = if !lit_still && self.is_hovered(&row_key) {
            1.
        } else {
            0.
        };
        let says = match kind {
            ChannelKind::Voice => format!("{name}, voice channel"),
            _ => name.clone(),
        };
        let element = bare_row(row_key.clone(), selected, theme::ROW_HEIGHT)
            .named(
                gpui_kit::Role::ListItem,
                rail::with_badge(says, if muted { Badge::default() } else { badge }),
            )
            .aria_selected(selected)
            .relative()
            .overflow_hidden()
            .text_color(theme::channel_text())
            .map(|d| match state {
                // Lit: it reaches the rail's border line.
                Some(_) => reach_left(d, reach, indent, 8.),
                None => d.when(indent > 0., |d| d.ml(px(indent))),
            })
            .group(CHANNEL_ROW)
            .when_some(state.zip(from), |d, (state, from)| {
                d.child(state_fill(&row_key, state, from, true))
                    .child(state_bar(&row_key, state, from))
            })
            .when(muted, |d| d.text_color(theme::text_tertiary()))
            .when(strong && !muted, |d| {
                d.text_color(theme::text()).font_weight(FontWeight::MEDIUM)
            })
            // Plain, unread and mention rows turn their text and icon accent under the pointer,
            // on the hover spring both ways; the open one and the voice channel I am in stay as
            // they are (their tint may deepen). Inside a block the pill notes the hover.
            .when(block.is_none(), |d| {
                d.on_hover(self.track_hover(row_key.clone(), cx))
            })
            // Inside a highlighted block: a pill of the block's own hue beside the bar, the text
            // where it was.
            .when_some(block, |d, block| {
                d.ml(theme::indicator_width() + px(2.))
                    .mr(px(2.))
                    .pl(px(6.) - theme::indicator_width())
                    .on_hover(self.track_hover(row_key.clone(), cx))
                    .child(self.block_hover_pill(&row_key, block))
            })
            .child(icon(glyph, theme::ROW_ICON, rest_icon).with_spring(
                SharedString::from(format!("{row_key}-icon")),
                crate::ui::spring(hover_to),
                move |i, t| {
                    let t = t.clamp(0., 1.);
                    i.when(t > 0.001, |i| {
                        i.text_color(theme::mix(rest_icon, theme::accent(), t))
                    })
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(name.clone())
                    .with_spring(
                        SharedString::from(format!("{row_key}-text")),
                        crate::ui::spring(hover_to),
                        move |d, t| {
                            let t = t.clamp(0., 1.);
                            d.when(t > 0.001, |d| {
                                d.text_color(theme::mix(rest_text, theme::accent(), t))
                            })
                        },
                    ),
            )
            .children(timer.map(|text| {
                div()
                    .flex_shrink_0()
                    .text_size(theme::caption_size())
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme::success())
                    .child(text)
            }))
            .children(self.badge(&format!("channel-{id}"), badge))
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    this.select(inst.clone(), id, window, cx);
                    let joins = this.config.voice.join_on
                        == hermes_client_core::config::JoinOn::SingleClick
                        || event.click_count() >= 2;
                    if kind == ChannelKind::Voice && joins {
                        this.join_voice(inst.clone(), id, cx);
                    }
                }),
            );
        let element = if kind.has_messages() {
            self.with_window_click(element, (window_inst, id), cx)
        } else {
            element
        };
        let element = self.with_drag(element, drag, name, cx);
        let element = crate::ui::quiet_tab_stop(element, self, &row_key.into(), cx);
        self.with_menu(element, target, cx).into_any_element()
    }
}
