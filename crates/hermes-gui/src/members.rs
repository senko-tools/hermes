//! The member list on the right of a space's chat (PLAN.md section 16.1): online members under
//! their highest hoisted role, then other online members, then everyone offline. The channel's
//! topic sits at its top, as the header has no room for text.

use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::{
    AnimationExt as _, AnyElement, Context, ListAlignment, ListState, SharedString, div,
};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::Status;
use hermes_client_core::{InstanceId, view};

use crate::menu_entries::Target;
use crate::shell::{ChannelKey, Shell};
use crate::theme::{self, px};

impl Shell {
    /// The member list's edge: dragging starts on press, a double-click goes back to the default.
    fn render_member_edge(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("members-edge")
            // Over the member rows: a press here resizes, it does not also click the row under it.
            .occlude()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(6.))
            .cursor_col_resize()
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, cx| {
                    if event.click_count >= 2 {
                        this.set_config(|c| c.sidebar.member_list_width = 232, cx);
                        return;
                    }
                    let width = f32::from(this.config.sidebar.member_list_width);
                    this.resizing = Some((event.position.x.as_f32(), width));
                    this.resizing_members = true;
                    cx.notify();
                }),
            )
    }

    pub fn render_members(
        &self,
        inst: &InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.show_members {
            return None;
        }
        self.sync_members(inst, channel)?;
        let row_inst = inst.clone();
        let rows = gpui_kit::list(
            self.member_list.borrow().list.clone(),
            cx.processor(move |this: &mut Shell, ix: usize, _, cx| {
                let entry = this.member_list.borrow().rows.get(ix).cloned();
                let row = entry.and_then(|entry| this.member_entry(&row_inst, entry, cx));
                // The space around the rows is theirs: the list itself has none.
                div()
                    .px(px(8.))
                    .pb(px(2.))
                    .when(ix == 0, |d| d.pt(px(8.)))
                    .children(row)
                    .into_any_element()
            }),
        )
        .size_full();
        // It widens out of nothing when shown and narrows away when hidden, on a spring.
        let width = f32::from(self.config.sidebar.member_list_width);
        let open = !crate::modal::closing("members-panel");
        Some(
            div()
                .relative()
                .flex_shrink_0()
                .h_full()
                .overflow_hidden()
                .with_spring(
                    "members-width",
                    gpui_kit::SpringAnimation::new(theme::paced(theme::SPRING_SOFT))
                        .to(if open { 1. } else { 0. })
                        .from(0.),
                    move |d, t: f32| d.w(px(width * t.clamp(0., 1.2))),
                )
                .child(
                    div()
                        .id("members")
                        .flex_shrink_0()
                        .h_full()
                        .w(px(width))
                        .bg(theme::sidebar())
                        .border_l_1()
                        .border_color(theme::border())
                        .child(rows),
                )
                .child(self.render_member_edge(cx))
                .into_any_element(),
        )
    }

    /// Brings the list's rows up to date; only what differs is measured again, so it keeps its
    /// place. `None` when the server is not known.
    fn sync_members(&self, inst: &InstanceId, channel: Id) -> Option<()> {
        let store = self.core.store();
        let s = store.instance(inst)?;
        let key = (inst.clone(), channel);
        let topic = s
            .channel(channel)
            .and_then(|c| c.topic.clone())
            .filter(|t| !t.is_empty());
        let rows = match s.space_of(channel) {
            Some(space) => self
                .member_groups_cache
                .borrow_mut()
                .entry(key.clone())
                .or_insert_with(|| {
                    let groups = view::member_groups(s, space, Some(channel));
                    Rc::new(member_entries(topic, space, groups))
                })
                .clone(),
            None => {
                let recipients = s.channel(channel).into_iter().flat_map(|c| &c.recipients);
                Rc::new(
                    (topic.map(MemberEntry::Topic).into_iter())
                        .chain([MemberEntry::Heading("IN THIS CONVERSATION".to_owned())])
                        .chain(recipients.map(|user| MemberEntry::Member {
                            space: None,
                            row: view::MemberRow {
                                user_id: user.id,
                                name: user.name().to_owned(),
                                status: s.status(user.id),
                                color: None,
                            },
                        }))
                        .collect(),
                )
            }
        };
        let mut shown = self.member_list.borrow_mut();
        if shown.key.as_ref() != Some(&key) {
            shown.key = Some(key);
            shown.list.reset(rows.len());
        } else if !Rc::ptr_eq(&shown.rows, &rows) {
            // Who is on a row does not matter to the list, only how high it is: people coming and
            // going far away do not move what is looked at.
            let heights = |rows: &[MemberEntry]| rows.iter().map(Height::of).collect::<Vec<_>>();
            let (old, new) = (heights(&shown.rows), heights(&rows));
            let (front, back) = crate::channel::common_ends(&old, &new);
            if front < old.len() || old.len() != new.len() {
                let at = shown.list.logical_scroll_top();
                let changed = front..old.len() - back;
                let inside = changed.contains(&at.item_ix);
                shown.list.splice(changed, new.len() - front - back);
                if inside {
                    shown.list.scroll_to(gpui_kit::ListOffset {
                        item_ix: at.item_ix.min(new.len().saturating_sub(1)),
                        ..at
                    });
                }
            }
        }
        shown.rows = rows;
        Some(())
    }

    fn member_entry(
        &self,
        inst: &InstanceId,
        entry: MemberEntry,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (space, member) = match entry {
            MemberEntry::Topic(topic) => {
                return Some(
                    div()
                        .pb(px(8.))
                        .mb(px(4.))
                        .border_b_1()
                        .border_color(theme::border())
                        .text_size(theme::secondary_size())
                        .text_color(theme::text_secondary())
                        .child(topic)
                        .into_any_element(),
                );
            }
            MemberEntry::Heading(text) => return Some(heading(text)),
            MemberEntry::Member { space, row } => (space, row),
        };
        let store = self.core.store();
        let user = store.instance(inst)?.user(member.user_id);
        let line = MemberLine {
            space,
            user: member.user_id,
            name: member.name,
            color: member.color.map_or(theme::text_secondary(), theme::rgb_u32),
            avatar: self.avatar_with_status(inst, user, theme::AVATAR_SMALL, member.status),
            offline: member.status == Status::Offline,
            bot: user.is_some_and(|u| u.bot.is_some()),
        };
        Some(self.member_row(inst, line, cx))
    }

    /// A person in the member list. Someone offline is dimmed (#15); the pointer brings them
    /// most of the way back, and a change of presence fades, on the hover spring.
    fn member_row(
        &self,
        inst: &InstanceId,
        line: MemberLine,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let MemberLine {
            space,
            user,
            name,
            color,
            avatar,
            offline,
            bot,
        } = line;
        let target = Target::Member(inst.clone(), space, user);
        let open = target.clone();
        let id = format!("member-{user}");
        let hovered = self.is_hovered(&format!("{id}-hover"));
        let dim = match (offline, hovered) {
            (false, _) => 1.,
            (true, false) => 0.45,
            (true, true) => 0.8,
        };
        let says = match (bot, offline) {
            (true, _) => format!("{name}, bot"),
            (_, true) => format!("{name}, offline"),
            _ => name.clone(),
        };
        let content = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(8.))
            .child(avatar)
            .child(div().min_w_0().truncate().child(name))
            .when(bot, |d| d.child(crate::ui::tag("BOT")))
            .with_spring(
                SharedString::from(format!("{id}-dim")),
                gpui_kit::SpringAnimation::new(theme::paced(crate::hover::HOVER_SPRING)).to(dim),
                |d, t: f32| d.opacity(t.clamp(0., 1.)),
            );
        let element = crate::ui::list_row(self, id, false, 44., cx)
            .aria_label(says)
            .text_color(if offline {
                theme::text_tertiary()
            } else {
                color
            })
            .child(content)
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, _, cx| {
                    this.open_profile(&open, event.position(), cx);
                }),
            );
        self.with_menu(element, target, cx).into_any_element()
    }
}

/// The member list as it is on screen: only the rows in view are drawn, however many there are.
pub struct MemberList {
    key: Option<ChannelKey>,
    rows: Rc<Vec<MemberEntry>>,
    list: ListState,
}

impl Default for MemberList {
    fn default() -> Self {
        MemberList {
            key: None,
            rows: Rc::default(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
        }
    }
}

/// A row of the member list.
#[derive(Clone, Debug, PartialEq)]
pub enum MemberEntry {
    Topic(String),
    Heading(String),
    Member {
        /// `None` in a DM.
        space: Option<Id>,
        row: view::MemberRow,
    },
}

/// What a row's height comes from.
#[derive(PartialEq)]
enum Height {
    Topic(String),
    Heading,
    Member,
}

impl Height {
    fn of(entry: &MemberEntry) -> Self {
        match entry {
            MemberEntry::Topic(text) => Height::Topic(text.clone()),
            MemberEntry::Heading(_) => Height::Heading,
            MemberEntry::Member { .. } => Height::Member,
        }
    }
}

fn member_entries(
    topic: Option<String>,
    space: Id,
    groups: Vec<view::MemberGroup>,
) -> Vec<MemberEntry> {
    let mut rows: Vec<_> = topic.map(MemberEntry::Topic).into_iter().collect();
    for group in groups {
        rows.push(MemberEntry::Heading(format!(
            "{} — {}",
            group.title.to_uppercase(),
            group.members.len()
        )));
        rows.extend(group.members.into_iter().map(|row| MemberEntry::Member {
            space: Some(space),
            row,
        }));
    }
    rows
}

fn heading(text: String) -> AnyElement {
    div()
        .flex_shrink_0()
        .pt(px(12.))
        .pb(px(4.))
        .px(px(8.))
        .text_size(theme::caption_size())
        .text_color(theme::text_tertiary())
        .child(text.clone())
        .map(|d| crate::ui::headline(d, 2, text))
        .into_any_element()
}

/// What a member list row shows.
struct MemberLine {
    /// `None` in a DM.
    space: Option<Id>,
    user: Id,
    name: String,
    color: gpui_kit::Rgba,
    avatar: AnyElement,
    offline: bool,
    bot: bool,
}
