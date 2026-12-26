//! The server rail down the left edge: icons, their marks and the sliding pill.

use super::*;

/// A server icon's tooltip: its name, and how many are in voice there.
pub(super) fn rail_tooltip(name: &str, in_voice: usize) -> String {
    match in_voice {
        0 => name.to_owned(),
        n => format!("{name} - {n} in voice"),
    }
}

/// `name`, with what waits there, for a screen reader.
pub(super) fn with_badge(name: String, badge: Badge) -> String {
    match (badge.mentions, badge.unread) {
        (0, false) => name,
        (0, true) => format!("{name}, unread"),
        (1, _) => format!("{name}, 1 mention"),
        (n, _) => format!("{name}, {n} mentions"),
    }
}

/// The voice chip's size.
pub(super) const VOICE_CHIP: f32 = 20.;

/// It pops in with a little overshoot when someone joins an empty voice channel.
pub(super) const CHIP_SPRING: gpui_kit::SpringConfig = theme::SPRING_POP;

/// A round chip with a speaker in a rail icon's top-right corner while people are in voice there
/// (the tooltip says how many). Accent when I am one of them; on a selected icon, which is accent
/// itself, only the speaker is. A ring in the rail's colour sets it off from the picture. It sits
/// inside the icon, so the rail's edge never cuts it.
pub(super) fn voice_chip(
    id: SharedString,
    here: view::VoiceHere,
    selected: bool,
) -> impl IntoElement {
    use gpui_kit::{AnimationExt as _, SpringAnimation};
    let (bg, fg) = match (here.me, selected) {
        (true, false) => (theme::accent(), theme::on_accent()),
        (true, true) => (theme::raised(), theme::accent()),
        (false, _) => (theme::raised(), theme::text_secondary()),
    };
    // A fixed box, so the chip grows from its middle.
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(VOICE_CHIP))
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .border_2()
                .border_color(theme::sidebar())
                .bg(bg)
                .child(icon(assets::VOLUME, 11., fg))
                .with_spring(
                    id,
                    SpringAnimation::new(crate::theme::paced(CHIP_SPRING))
                        .to(true)
                        .from(false),
                    |d, phase| {
                        let size = VOICE_CHIP * (0.6 + 0.4 * phase.0.max(0.));
                        d.size(px(size))
                            .rounded(px(size / 2.))
                            .opacity(phase.0.clamp(0., 1.))
                    },
                ),
        )
}

/// An icon of the rail; [`rail_morph`] gives it its shape.
pub(super) fn rail_icon(id: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id.into())
        .role(gpui_kit::Role::Button)
        .relative()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(theme::RAIL_ICON))
        .cursor_pointer()
        .text_size(theme::body_size())
}

/// Morphs a rail icon from round to a rounded square as it gets selected or hovered, and back,
/// while its background fades to the accent as it gets selected, and a little way towards it
/// under the pointer (on the same spring, so shape and colour move together). A server's `picture` fills it,
/// in the same shape.
pub(super) fn rail_morph(
    id: &str,
    element: Stateful<Div>,
    selected: bool,
    hovered: bool,
    picture: Option<std::sync::Arc<gpui_kit::RenderImage>>,
) -> AnyElement {
    use gpui_kit::{AnimationExt as _, SpringAnimation, SpringConfig};
    let plain = picture.is_none();
    element
        .with_spring(
            SharedString::from(format!("{id}-shape")),
            SpringAnimation::new(crate::theme::paced(theme::SPRING_SOFT)).to(selected || hovered),
            move |d, phase| {
                let shape = phase.0.clamp(0., 1.2);
                let radius = px(theme::RAIL_ICON / 2. + (14. - theme::RAIL_ICON / 2.) * shape);
                d.rounded(radius).children(picture.map(|picture| {
                    let id =
                        SharedString::from(format!("pic-{:p}", std::sync::Arc::as_ptr(&picture)));
                    gpui_kit::img(picture)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded(radius)
                        .object_fit(gpui_kit::ObjectFit::Cover)
                        .id(id)
                }))
            },
        )
        // Under a picture the background would show at the rounded edge.
        .with_spring(
            SharedString::from(format!("{id}-fade")),
            SpringAnimation::new(crate::theme::paced(SpringConfig::new(380., 30., 1.))).to(
                if selected {
                    1.
                } else if hovered {
                    RAIL_HOVER_TINT
                } else {
                    0.
                },
            ),
            move |d, fade: f32| {
                let fade = fade.clamp(0., 1.);
                d.map_element(|e| {
                    e.when(plain, |e| {
                        e.bg(theme::mix(theme::selected(), theme::accent(), fade))
                    })
                })
            },
        )
        .into_any_element()
}

/// How far a plain rail icon's background goes towards the accent under the pointer.
pub(super) const RAIL_HOVER_TINT: f32 = 0.22;

/// How tall an icon's own pill at the rail's edge is: a dot while unread, longer under the
/// pointer, none while selected (the rail's one pill is there).
pub(super) fn rail_mark_height(selected: bool, hovered: bool, unread: bool) -> f32 {
    if selected {
        0.
    } else if hovered {
        20.
    } else if unread {
        8.
    } else {
        0.
    }
}

/// An icon's own pill at the rail's edge, springing between the heights above.
pub(super) fn rail_mark(id: &str, height: f32) -> impl IntoElement {
    use gpui_kit::{AnimationExt as _, SpringAnimation};
    div()
        .absolute()
        .left(px(-(theme::RAIL_WIDTH - theme::RAIL_ICON) / 2.))
        .w(px(4.))
        .rounded_r(px(2.))
        .bg(theme::text())
        .with_spring(
            SharedString::from(format!("{id}-mark")),
            SpringAnimation::new(crate::theme::paced(theme::SPRING_SOFT)).to(height),
            |d, h| {
                let h = h.max(0.);
                d.h(px(h))
                    .top(px((theme::RAIL_ICON - h) / 2.))
                    .opacity((h / 4.).min(1.))
            },
        )
}

/// The rail's top padding, and the gap between its icons.
pub(super) const RAIL_TOP: f32 = 12.;

pub(super) const RAIL_GAP: f32 = 8.;

/// The separator's height between the home icon and the servers.
pub(super) const RAIL_SEPARATOR: f32 = 2.;

/// The top of the icon in rail slot `slot` (0 is home, 1 the first server), from the rail's top.
/// `scroll` is how far the servers are scrolled. Between two slots it is in between them.
pub(super) fn rail_slot_top(slot: f32, scroll: f32) -> f32 {
    let servers = RAIL_TOP + theme::RAIL_ICON + RAIL_GAP + RAIL_SEPARATOR + RAIL_GAP;
    let top = |slot: f32| {
        if slot < 1. {
            RAIL_TOP
        } else {
            servers + (slot - 1.) * (theme::RAIL_ICON + RAIL_GAP) - scroll
        }
    };
    let below = slot.floor();
    top(below) + (top(below + 1.) - top(below)) * (slot - below)
}

/// The bar at the rail's edge beside the selected icon. One bar for the whole rail: it springs
/// from the icon selected before to the new one.
pub(super) fn rail_pill(slot: Option<f32>, last: f32, scroll: f32) -> AnyElement {
    use gpui_kit::{AnimationExt as _, SpringAnimation};
    let servers_top = RAIL_TOP + theme::RAIL_ICON + RAIL_GAP + RAIL_SEPARATOR;
    div()
        .absolute()
        .left_0()
        .w(px(4.))
        .h(px(theme::RAIL_ICON - 16.))
        .rounded_r(px(2.))
        .bg(theme::accent())
        .with_spring(
            "rail-pill",
            SpringAnimation::new(crate::theme::paced(theme::SPRING_SLIDE)).to(slot.unwrap_or(last)),
            move |d, at| {
                let top = rail_slot_top(at, scroll) + 8.;
                // Hidden while nothing is selected, or while its server is scrolled out of view.
                let hidden = slot.is_none() || (at >= 1. && top < servers_top);
                d.top(px(top)).when(hidden, |d| d.opacity(0.))
            },
        )
        .into_any_element()
}

/// The two letters on a space's rail icon.
pub(super) fn initials(name: &str) -> String {
    name.chars().take(2).collect()
}

/// A server on the rail. Several of my accounts in the same server share one icon (#100).
pub(super) struct RailSpace {
    /// The account it opens with: the one used there last.
    pub(super) inst: InstanceId,
    /// Every account of mine in it, in config order; the first names its place on the rail.
    pub(super) accounts: Vec<InstanceId>,
    pub(super) id: Id,
    pub(super) name: String,
    /// Unread over all of them.
    pub(super) badge: Badge,
}

impl RailSpace {
    /// Its key in `sidebar.server_order`.
    pub(super) fn key(&self) -> String {
        format!("{}/{}", self.accounts[0], self.id)
    }
}

impl Shell {
    /// Every server of every account, in the rail's order; one per server however many of my
    /// accounts are in it.
    pub(super) fn rail_spaces(&self) -> Vec<RailSpace> {
        let found: Vec<(InstanceId, Id, String, Badge)> = {
            let store = self.core.store();
            let mut found = Vec::new();
            for inst in self.core.instance_ids() {
                let Some(s) = store.instance(&inst) else {
                    continue;
                };
                for (id, state) in &s.spaces {
                    let (unread, mentions) = view::space_unread(s, *id);
                    let badge = Badge { unread, mentions };
                    found.push((inst.clone(), *id, state.space.name.clone(), badge));
                }
            }
            found
        };
        // One per server and id: ids are the server's own, so the same id there is the same
        // server whichever account sees it.
        let mut spaces: Vec<RailSpace> = Vec::new();
        let mut at: std::collections::HashMap<(String, Id), usize> =
            std::collections::HashMap::new();
        for (inst, id, name, badge) in found {
            let key = (self.core.server_address(&inst), id);
            match at.get(&key) {
                Some(&n) => {
                    spaces[n].accounts.push(inst);
                    spaces[n].badge.add(badge);
                }
                None => {
                    at.insert(key, spaces.len());
                    spaces.push(RailSpace {
                        inst: inst.clone(),
                        accounts: vec![inst],
                        id,
                        name,
                        badge,
                    });
                }
            }
        }
        for space in &mut spaces {
            if space.accounts.len() > 1 {
                space.inst = self.account_for_space(&space.accounts[0], space.id);
            }
        }
        // Those without a place of their own keep the server's order, after the others.
        let order: std::collections::HashMap<&str, usize> = self
            .config
            .sidebar
            .server_order
            .iter()
            .enumerate()
            .map(|(place, key)| (key.as_str(), place))
            .collect();
        spaces.sort_by_cached_key(|space| {
            space
                .accounts
                .iter()
                .filter_map(|inst| order.get(format!("{inst}/{}", space.id).as_str()).copied())
                .min()
                .unwrap_or(usize::MAX)
        });
        spaces
    }

    /// Moves a server one place up or down the rail. The order is this device's own.
    /// Whether a server is first and whether it is last on the rail (its menu's Move entries).
    pub(crate) fn rail_ends(&self, inst: &InstanceId, space: Id) -> Option<(bool, bool)> {
        let spaces = self.rail_spaces();
        spaces
            .iter()
            .position(|s| s.id == space && s.accounts.contains(inst))
            .map(|at| (at == 0, at + 1 == spaces.len()))
    }

    pub fn move_server(&mut self, inst: &InstanceId, space: Id, up: bool, cx: &mut Context<Self>) {
        let spaces = self.rail_spaces();
        let Some(moved) = spaces
            .iter()
            .find(|s| s.id == space && s.accounts.contains(inst))
            .map(RailSpace::key)
        else {
            return;
        };
        let mut keys: Vec<String> = spaces.iter().map(RailSpace::key).collect();
        let key = moved;
        let Some(at) = keys.iter().position(|k| *k == key) else {
            return;
        };
        let other = if up { at.checked_sub(1) } else { Some(at + 1) };
        if let Some(other) = other.filter(|o| *o < keys.len()) {
            keys.swap(at, other);
            self.set_config(|c| c.sidebar.server_order = keys, cx);
        }
    }

    /// Whether `space` is the selected server, with whichever of my accounts in it.
    pub(super) fn space_selected(&self, space: &RailSpace) -> bool {
        matches!(&self.selected, Selected::Space(inst, id) if *id == space.id && space.accounts.contains(inst))
    }

    /// What the Friends icon's badge shows: mentions in DMs, and a dot for anything else unread.
    pub(super) fn home_badge(&self) -> Badge {
        let store = self.core.store();
        let mut badge = Badge::default();
        for inst in self.core.instance_ids() {
            let Some(s) = store.instance(&inst) else {
                continue;
            };
            for dm in view::dm_list(s) {
                badge.add(Badge {
                    unread: dm.unread,
                    mentions: dm.mentions,
                });
            }
            badge.unread |= !view::dm_requests(s).is_empty();
            let incoming = s
                .relationships
                .values()
                .filter(|r| r.kind == hermes_client_core::proto::models::RelationshipKind::Incoming)
                .count();
            badge.mentions += incoming as u32;
        }
        badge
    }

    pub fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let on_right =
            self.config.sidebar.position == hermes_client_core::config::SidebarPosition::Right;
        let home_badge = self.home_badge();
        let home_selected = self.selected == Selected::Home;
        let home = rail_icon("home")
            .aria_label(with_badge(
                "Friends and direct messages".to_owned(),
                home_badge,
            ))
            .aria_selected(home_selected)
            .child(icon(
                assets::FEATHER,
                28.,
                if home_selected {
                    theme::on_accent()
                } else {
                    theme::accent()
                },
            ))
            .children(
                self.badge("home", home_badge)
                    .map(|badge| div().absolute().bottom_0().right_0().child(badge)),
            )
            .on_hover(self.track_hover("rail-home", cx))
            .on_click(cx.listener(|this, _, _, cx| {
                this.close_pages(cx);
                this.open_friends(cx);
            }));
        let home = crate::ui::quiet_tab_stop(home, self, &"rail-home".into(), cx);
        let home_hovered = self.is_hovered("rail-home");
        let home_unread = home_badge.unread || home_badge.mentions > 0;
        let home = div()
            .relative()
            .flex_shrink_0()
            .child(rail_mark(
                "rail-home",
                rail_mark_height(home_selected, home_hovered, home_unread),
            ))
            .child(rail_morph(
                "home-morph",
                home,
                home_selected,
                home_hovered,
                None,
            ));

        let rail_spaces = self.rail_spaces();
        let slot = if home_selected {
            Some(0.)
        } else {
            rail_spaces
                .iter()
                .position(|space| self.space_selected(space))
                .map(|n| (n + 1) as f32)
        };
        if let Some(slot) = slot {
            self.rail_pill_slot.set(slot);
        }
        let scroll = -self.rail_scroll.offset().y.as_f32() / theme::scale();
        let pill = rail_pill(slot, self.rail_pill_slot.get(), scroll);

        let spaces: Vec<AnyElement> = rail_spaces
            .into_iter()
            .map(|space| {
                let selected = self.space_selected(&space);
                let RailSpace {
                    inst,
                    accounts,
                    id,
                    name,
                    badge,
                } = space;
                // The account in use in the server I have open there, else the one used last.
                let inst = match &self.selected {
                    Selected::Space(current, sid) if *sid == id && accounts.contains(current) => {
                        current.clone()
                    }
                    _ => inst,
                };
                let target = Target::Space(inst.clone(), id);
                // Keyed by the first account, so switching accounts there replays nothing.
                let inst_key = accounts[0].clone();
                let (picture, marker) = self.space_picture(&inst, id);
                let voice = self
                    .core
                    .store()
                    .instance(&inst)
                    .map(|s| view::voice_in_space(s, id))
                    .unwrap_or_default();
                let previewed = self.previewing(&inst, id).is_some();
                let tip = match accounts.len() {
                    1 if self.several_accounts() => format!(
                        "{}\n{}",
                        rail_tooltip(&name, voice.count),
                        self.core.account_label(&inst)
                    ),
                    1 => rail_tooltip(&name, voice.count),
                    n => format!(
                        "{}\nAs {} ({n} of your accounts are here)",
                        rail_tooltip(&name, voice.count),
                        self.core.account_name(&inst)
                    ),
                };
                let element = rail_icon(format!("rail-space-{inst_key}-{id}"))
                    .relative()
                    .children(marker)
                    .text_color(if selected {
                        theme::on_accent()
                    } else {
                        theme::text()
                    })
                    .when(picture.is_none(), |d| d.child(initials(&name)))
                    .aria_label(with_badge(tip.clone(), badge))
                    .aria_selected(selected)
                    // Tooltips draw over everything: not while a menu is open over it.
                    .when(self.menu.is_none(), |d| d.tooltip(crate::ui::tip(tip)))
                    .on_hover(self.track_hover(format!("rail-{inst_key}-{id}"), cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_pages(cx);
                        this.select_space(inst.clone(), id, window, cx);
                    }));
                let element = self.with_menu(element, target, cx);
                let tab_key = SharedString::from(format!("rail-{inst_key}-{id}"));
                let element = crate::ui::quiet_tab_stop(element, self, &tab_key, cx);
                let hovered = self.is_hovered(&format!("rail-{inst_key}-{id}"));
                let unread = badge.unread || badge.mentions > 0;
                // The badge goes over the picture, so it comes after it.
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(rail_mark(
                        &format!("rail-{inst_key}-{id}"),
                        rail_mark_height(selected, hovered, unread),
                    ))
                    .child(rail_morph(
                        &format!("rail-morph-{inst_key}-{id}"),
                        element,
                        selected,
                        hovered,
                        picture,
                    ))
                    .children(
                        self.badge(&format!("rail-{inst_key}-{id}"), badge)
                            .map(|badge| div().absolute().bottom_0().right_0().child(badge)),
                    )
                    .when(voice.count > 0, |d| {
                        d.child(div().absolute().top_0().right(px(-4.)).child(voice_chip(
                            SharedString::from(format!("rail-voice-{inst_key}-{id}")),
                            voice,
                            selected,
                        )))
                    })
                    // Which account(s) it is for (#100).
                    .children(
                        self.account_dot(&accounts, 12., theme::sidebar())
                            .map(|dot| div().absolute().bottom_0().left(px(-2.)).child(dot)),
                    )
                    // Viewed as someone else (#96).
                    .when(previewed, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(-2.))
                                .size(px(VOICE_CHIP))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .border_2()
                                .border_color(theme::sidebar())
                                .bg(theme::raised())
                                .child(icon(assets::EYE, 11., theme::accent())),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let add = rail_icon("rail-add")
            .aria_label("Make or join a server")
            .on_hover(self.track_hover("rail-add", cx))
            .child(icon(assets::PLUS, 24., theme::accent()))
            .child(self.popup_trigger())
            .on_click(
                cx.listener(|this, event: &gpui_kit::ClickEvent, window, cx| {
                    this.open_menu_from_click(Target::Instances, event.position(), window, cx);
                }),
            );
        let add = crate::ui::quiet_tab_stop(add, self, &"rail-add".into(), cx);
        let add = rail_morph("rail-add", add, false, self.is_hovered("rail-add"), None);

        div()
            .relative()
            .overflow_hidden()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .items_center()
            .gap(px(RAIL_GAP))
            .w(px(theme::RAIL_WIDTH))
            .h_full()
            .pt(px(RAIL_TOP))
            .bg(theme::sidebar())
            .when(on_right, |d| d.border_l_1())
            .when(!on_right, |d| d.border_r_1())
            .border_color(theme::border())
            .child(home)
            .child(div().w(px(32.)).h(px(RAIL_SEPARATOR)).bg(theme::border()))
            .child(
                div()
                    .id("rail-spaces")
                    .named(gpui_kit::Role::Toolbar, "Servers")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .gap(px(RAIL_GAP))
                    .overflow_y_scroll()
                    .track_scroll(&self.rail_scroll)
                    .children(spaces)
                    .child(add)
                    .child(self.with_instances_menu(
                        div().id("rail-empty").flex_1().min_h(px(24.)).w_full(),
                        cx,
                    )),
            )
            .child(pill)
    }
}
