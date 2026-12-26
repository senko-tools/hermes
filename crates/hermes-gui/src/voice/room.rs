//! A voice channel's page: the grid of people and shares.

use super::*;
use crate::ui::Named as _;

/// The shape (width / height) of tiles without a share in them, and of the grid's cells: that
/// of most screens.
pub(super) const ASPECT: f32 = 16.0 / 9.0;

pub(super) const AVATAR_MAX: f32 = 128.0;

/// The smallest a tile gets: past that the tiles scroll instead of shrinking (#12).
pub(super) const TILE_MIN: (f32, f32) = (176.0, 99.0);

pub(super) const TILE_GAP: f32 = 12.0;

/// [`layout`]'s answer, kept to at least [`TILE_MIN`]: as many columns of that size as fit
/// across `width`, and the rows scroll.
pub(super) fn min_layout(fit: (usize, (f32, f32)), width: f32, gap: f32) -> (usize, (f32, f32)) {
    let (cols, tile) = fit;
    if tile.0 >= TILE_MIN.0 {
        return (cols, tile);
    }
    let across = ((width + gap) / (TILE_MIN.0 + gap)).floor().max(1.) as usize;
    (across.min(cols.max(1)).max(1), TILE_MIN)
}

/// The column count and cell size that make `n` cells of `aspect` (width / height) largest in
/// `area` with `gap` between them; on a tie, more columns (side by side reads better than
/// stacked). Each tile then takes its own shape inside its cell ([`fit_aspect`]).
pub fn layout(n: usize, area: (f32, f32), gap: f32, aspect: f32) -> (usize, (f32, f32)) {
    let mut best = (1, (0.0, 0.0));
    for cols in 1..=n.max(1) {
        let rows = n.max(1).div_ceil(cols);
        let width = (area.0 - gap * (cols - 1) as f32) / cols as f32;
        let height = (area.1 - gap * (rows - 1) as f32) / rows as f32;
        let tile = fit_aspect((width, height), aspect);
        if tile.0 >= best.1.0 {
            best = (cols, tile);
        }
    }
    best
}

/// The largest size of `aspect` (width / height) inside `cell`: as wide as the cell or as tall,
/// whichever comes first.
pub fn fit_aspect(cell: (f32, f32), aspect: f32) -> (f32, f32) {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        ASPECT
    };
    let width = cell.0.min(cell.1 * aspect).max(0.0);
    (width, width / aspect)
}

/// A share's shape as it was sent (#94); 16:9 before its first picture.
pub(super) fn share_aspect(share: &crate::screen::Share) -> f32 {
    let size = share.image.size(0);
    if size.width.0 > 0 && size.height.0 > 0 {
        size.width.0 as f32 / size.height.0 as f32
    } else {
        ASPECT
    }
}

/// One participant card.
pub(super) struct Participant {
    pub(super) user: Id,
    pub(super) name: String,
    pub(super) speaking: bool,
    pub(super) muted: bool,
    pub(super) deafened: bool,
    /// Your volume for them (1.0 = 100 %), or `None` for yourself.
    pub(super) volume: Option<f32>,
    pub(super) locally_muted: bool,
}

impl Shell {
    pub(super) fn participants(&self, inst: &InstanceId, channel: Id) -> Vec<Participant> {
        let store = self.core.store();
        let Some(s) = store.instance(inst) else {
            return Vec::new();
        };
        let me = s.me_id();
        let space = s.space_of(channel);
        let mut states: Vec<_> = s
            .voice_states
            .values()
            .filter(|v| v.channel_id == channel)
            .copied()
            .collect();
        states.sort_by_key(|v| (v.joined_at, v.user_id));
        states
            .into_iter()
            .map(|v| {
                let own = Some(v.user_id) == me;
                Participant {
                    user: v.user_id,
                    name: s.display_name(space, v.user_id),
                    speaking: self.core.is_speaking(inst, v.user_id),
                    muted: v.self_mute || v.server_mute,
                    deafened: v.self_deaf || v.server_deaf,
                    volume: (!own).then(|| self.core.user_volume(inst, v.user_id)),
                    locally_muted: !own && self.core.user_muted(inst, v.user_id),
                }
            })
            .collect()
    }

    pub fn render_voice(
        &self,
        inst: InstanceId,
        channel: Id,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let people = self.participants(&inst, channel);
        let in_call = self.core.voice_channel() == Some((inst.clone(), channel));
        let sharers: HashSet<Id> = if in_call {
            self.core
                .screen_sharers()
                .into_iter()
                .filter(|(i, _)| *i == inst)
                .map(|(_, user)| user)
                .collect()
        } else {
            HashSet::new()
        };
        let summary = match people.len() {
            0 => String::new(),
            1 => "1 person".to_owned(),
            n => format!("{n} people"),
        };
        // An enlarged share is the only tile, as long as it has a picture.
        let enlarged = self
            .enlarged_share
            .as_ref()
            .filter(|key| {
                key.0 == inst && (self.screens.contains_key(key) || self.cameras.contains_key(key))
            })
            .map(|(_, user)| *user);
        let shown: Vec<&Participant> = people
            .iter()
            .filter(|p| enlarged.is_none_or(|user| user == p.user))
            .collect();
        let area = (
            self.room_area.width.as_f32(),
            self.room_area.height.as_f32(),
        );
        // A tile showing a share takes the share's shape, the others 16:9 (#94).
        let popped = self.popped_out.as_ref().map(|(key, _)| key);
        let aspect_of = |p: &Participant| {
            let key = (inst.clone(), p.user);
            match self.screens.get(&key) {
                Some(share) if popped != Some(&key) => share_aspect(share),
                Some(_) => ASPECT,
                None => {
                    (self.filling_camera(&key, p.volume.is_none())).map_or(ASPECT, share_aspect)
                }
            }
        };
        // One tile alone has the room to itself, in its own shape.
        let grid_aspect = match shown.as_slice() {
            [only] => aspect_of(only),
            _ => ASPECT,
        };
        let (cols, tile_size) = if enlarged.is_some() {
            (1, area)
        } else {
            min_layout(
                layout(shown.len(), area, TILE_GAP, grid_aspect),
                area.0,
                TILE_GAP,
            )
        };
        let overflows = enlarged.is_none()
            && shown.len().div_ceil(cols.max(1)) as f32 * (tile_size.1 + TILE_GAP) > area.1 + 1.;
        if let Some(latest) = &self.screen_latest {
            latest.set_camera_size(
                (tile_size.0 * self.scale) as u32,
                (tile_size.1 * self.scale) as u32,
            );
        }
        // A popped-out share's window says how large it shows instead.
        if let Some(latest) = self
            .screen_latest
            .as_ref()
            .filter(|_| self.popped_out.is_none())
        {
            // Enlarged, or the tile of a share: the decoder needs no more pixels than this.
            latest.set_shown_size(
                (tile_size.0 * self.scale) as u32,
                (tile_size.1 * self.scale) as u32,
            );
        }
        let lines: Vec<AnyElement> = shown
            .chunks(cols.max(1))
            .map(|chunk| {
                div()
                    .flex()
                    .justify_center()
                    .items_center()
                    .h(px(tile_size.1))
                    .gap(px(TILE_GAP))
                    .children(chunk.iter().map(|p| {
                        let share = sharers.contains(&p.user)
                            || (p.volume.is_none() && in_call && self.core.sharing_screen());
                        let tile = fit_aspect(tile_size, aspect_of(p));
                        self.render_tile(&inst, p, tile, share, enlarged.is_some(), cx)
                    }))
                    .into_any_element()
            })
            .collect();
        let shell = cx.entity().downgrade();
        let measure = canvas(
            move |bounds, window, cx| {
                let shell = shell.clone();
                window.defer(cx, move |_, cx| {
                    let _ = shell.update(cx, |this, cx| {
                        if this.room_area != bounds.size {
                            this.room_area = bounds.size;
                            cx.notify();
                        }
                    });
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .gap(px(12.))
            .p(px(16.))
            .when(in_call, |d| d.pb(px(84.)))
            // An empty room says so in the middle, like other empty pages; the count is for
            // rooms with someone in them.
            .when(!people.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(summary),
                )
            })
            .child(
                div()
                    .id("voice-tiles")
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    // Too many to fit at the smallest size: they scroll from the top.
                    .map(|d| {
                        if overflows {
                            d.justify_start()
                        } else {
                            d.justify_center()
                        }
                    })
                    .overflow_y_scroll()
                    .gap(px(TILE_GAP))
                    .child(measure)
                    .when(people.is_empty(), |d| {
                        d.child(theme::empty_state(
                            format!("voice-empty-{channel}"),
                            assets::VOLUME,
                            "Nobody is here yet",
                            "Join voice to start talking.",
                        ))
                    })
                    .children(lines),
            )
            .when_some(
                self.outgoing(&format!("call-bar-{channel}"), in_call.then_some(())),
                |d, ((), leaving)| d.child(self.render_call_bar(leaving, cx)),
            )
    }

    /// The camera that fills this person's tile: not beside a screen share I see, nor on my own tile
    /// while I share (it says who watches); there it takes the avatar's place, or is a small inset.
    fn filling_camera(&self, key: &ChannelKey, own: bool) -> Option<&crate::screen::Share> {
        let beside = self.screens.contains_key(key) || (own && self.core.sharing_screen());
        self.camera_of(key, own).filter(|_| !beside)
    }

    /// Somebody's camera as the room sees it: mine only once it is on for the others.
    fn camera_of(&self, key: &ChannelKey, own: bool) -> Option<&crate::screen::Share> {
        (self.cameras.get(key)).filter(|_| !own || self.core.camera_on())
    }

    /// Shows or hides the numbers on screen share tiles (all of them, and the pop-out's).
    fn share_stats_button(&self, user: Id, cx: &mut Context<Self>) -> impl IntoElement {
        let on = !self.config.voice.share_stats;
        let tip = if on { "Show stats" } else { "Hide stats" };
        crate::ui::tip_button(
            self,
            SharedString::from(format!("share-stats-{user}")),
            assets::INFO,
            tip,
            cx,
        )
        .bg(theme::scrim())
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.set_config(|c| c.voice.share_stats = on, cx);
        }))
    }

    pub(super) fn render_tile(
        &self,
        inst: &InstanceId,
        p: &Participant,
        tile: (f32, f32),
        sharing: bool,
        enlarged: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let share_key = (inst.clone(), p.user);
        let radius = theme::radius_large();
        let watched = self.watching_shares.contains(&share_key);
        let picture = self.screens.get(&share_key);
        let state_icon = if p.deafened {
            Some(assets::HEADPHONES_OFF)
        } else if p.muted || p.locally_muted {
            Some(assets::MIC_OFF)
        } else {
            None
        };
        let name_row = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(p.name.clone())
            .children(state_icon.map(|g| icon(g, 14., theme::muted_voice())))
            .when(sharing, |d| {
                d.child(icon(assets::MONITOR_SHARE, 14., theme::accent()))
            });
        let own = p.volume.is_none();
        // In its own window: drawn there only (one window at a time draws a share); the button
        // that popped it out brings it back.
        let popped_out = self
            .popped_out
            .as_ref()
            .is_some_and(|(key, _)| *key == share_key);
        let camera = self.camera_of(&share_key, own);
        let filling = self.filling_camera(&share_key, own);
        let content: AnyElement = match picture {
            None if filling.is_some() => div()
                .relative()
                .size_full()
                .children(filling.map(|camera| {
                    img(camera.image.clone())
                        .size_full()
                        .rounded(radius)
                        .object_fit(gpui_kit::ObjectFit::Contain)
                }))
                .child(
                    div()
                        .absolute()
                        .bottom(px(8.))
                        .left(px(8.))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(theme::radius_small())
                        .bg(theme::scrim())
                        .child(name_row),
                )
                .when(sharing, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(8.))
                            .left(px(8.))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(theme::radius_small())
                            .bg(theme::scrim())
                            .text_size(theme::caption_size())
                            .child(match watched {
                                true => "Loading their screen…",
                                false => "Sharing their screen · click to watch",
                            }),
                    )
                })
                .into_any_element(),
            // Their screen fills the tile; the name stays readable on a dark badge.
            Some(frame) => {
                let stop = share_key.clone();
                let tile_hovered = self.is_hovered(&format!("tile-{}", p.user));
                // gpui clips to rectangles only: the backgrounds round their own corners.
                let screen: AnyElement = if popped_out {
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .rounded(radius)
                        .bg(theme::mix(theme::sidebar(), theme::background(), 0.5))
                        .text_color(theme::text_secondary())
                        .child(icon(
                            assets::media_icons::FULLSCREEN,
                            20.,
                            theme::text_tertiary(),
                        ))
                        .child("Watching in its own window")
                        .into_any_element()
                } else {
                    // The first picture fades in over the black.
                    div()
                        .size_full()
                        .rounded(radius)
                        .bg(gpui_kit::rgb(0))
                        .child(
                            div()
                                .size_full()
                                .child(
                                    img(frame.image.clone())
                                        .size_full()
                                        .rounded(radius)
                                        .object_fit(gpui_kit::ObjectFit::Contain),
                                )
                                .with_animation(
                                    SharedString::from(format!("share-in-{}", p.user)),
                                    gpui_kit::Animation::new(theme::fade() * 2)
                                        .with_easing(gpui_kit::ease_out_quint()),
                                    |d, t| d.opacity(t),
                                ),
                        )
                        .into_any_element()
                };
                let stats = (self.config.voice.share_stats && !popped_out)
                    .then(|| crate::screen::watch_live(&share_key))
                    .flatten()
                    .map(|live| share_stats::stats_box(share_stats::watch_lines(&live)));
                div()
                    .relative()
                    .size_full()
                    .child(screen)
                    .children(stats)
                    .child(
                        div()
                            .absolute()
                            .bottom(px(8.))
                            .left(px(8.))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(theme::radius_small())
                            .bg(theme::scrim())
                            .child(name_row)
                            // Like the stop button, only while the pointer is over the share.
                            .with_spring(
                                SharedString::from(format!("share-name-show-{}", p.user)),
                                gpui_kit::SpringAnimation::new(crate::theme::paced(
                                    crate::hover::HOVER_SPRING,
                                ))
                                .to(tile_hovered),
                                |d, phase| d.opacity(phase.0.clamp(0., 1.)),
                            ),
                    )
                    // Stop watching shows while the pointer is over the share, so the screen
                    // stays clean.
                    .child(
                        div()
                            .absolute()
                            .top(px(8.))
                            .right(px(8.))
                            .flex()
                            .gap(px(4.))
                            .child(self.share_stats_button(p.user, cx))
                            .child({
                                let key = share_key.clone();
                                let title = format!("{}'s screen", p.name);
                                let (glyph, tip) = if popped_out {
                                    (
                                        assets::media_icons::FULLSCREEN_EXIT,
                                        "Bring back to this window",
                                    )
                                } else {
                                    (assets::media_icons::FULLSCREEN, "Open in its own window")
                                };
                                crate::ui::tip_button(
                                    self,
                                    SharedString::from(format!("pop-out-{}", p.user)),
                                    glyph,
                                    tip,
                                    cx,
                                )
                                .bg(theme::scrim())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if popped_out {
                                            this.pop_in_share(cx);
                                        } else {
                                            this.pop_out_share(key.clone(), title.clone(), cx);
                                        }
                                    },
                                ))
                            })
                            .child(
                                crate::ui::tip_button(
                                    self,
                                    SharedString::from(format!("stop-watching-{}", p.user)),
                                    assets::CLOSE,
                                    "Stop watching",
                                    cx,
                                )
                                .bg(theme::scrim())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.watch_share(stop.clone(), false);
                                        cx.notify();
                                    },
                                )),
                            )
                            .with_spring(
                                SharedString::from(format!("stop-watching-show-{}", p.user)),
                                gpui_kit::SpringAnimation::new(crate::theme::paced(
                                    crate::hover::HOVER_SPRING,
                                ))
                                .to(tile_hovered),
                                |d, phase| d.opacity(phase.0.clamp(0., 1.)),
                            ),
                    )
                    .into_any_element()
            }
            None => {
                // Half the tile's height, never too small to see (#12).
                let side = (tile.1 * 0.5).clamp(40., AVATAR_MAX);
                let short = tile.1 < 130.;
                let avatar = if let Some(camera) = camera {
                    img(camera.image.clone())
                        .h(px(side))
                        .w(px(side * share_aspect(camera)))
                        .rounded(theme::radius_small())
                        .into_any_element()
                } else {
                    let store = self.core.store();
                    let user = store.instance(inst).and_then(|s| s.user(p.user));
                    self.avatar(inst, user, side)
                };
                let note = if sharing && own {
                    Some(match self.core.share_watchers() {
                        Some(0) => "You are sharing your screen · nobody is watching".to_owned(),
                        Some(1) => "You are sharing your screen · 1 person is watching".to_owned(),
                        Some(n) => format!("You are sharing your screen · {n} people are watching"),
                        None => "You are sharing your screen".to_owned(),
                    })
                } else if sharing && watched {
                    Some("Loading their screen…".to_owned())
                } else if sharing {
                    Some("Sharing their screen · click to watch".to_owned())
                } else {
                    p.volume
                        .filter(|v| (*v - 1.0).abs() > 0.001)
                        .map(|v| format!("volume {}", hermes_client_core::audio::volume_label(v)))
                };
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(avatar)
                    .child(name_row)
                    .children(note.filter(|_| !short).map(|note| {
                        let note = div()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(note);
                        // Waiting for their first picture: the line breathes.
                        if sharing && watched && !own {
                            note.with_animation(
                                SharedString::from(format!("share-loading-{}", p.user)),
                                gpui_kit::Animation::new(Duration::from_millis(1400))
                                    .repeat()
                                    .with_easing(gpui_kit::pulsating_between(0.45, 1.)),
                                |d, t| d.opacity(t),
                            )
                            .into_any_element()
                        } else {
                            note.into_any_element()
                        }
                    }))
                    .children((sharing && own).then(|| self.render_preference_picker(cx)))
                    .when(sharing && own, |d| {
                        d.relative()
                            .when(self.config.voice.share_stats, |d| {
                                d.child(share_stats::stats_box(share_stats::send_lines(
                                    crate::screen::capture::send_live().as_ref(),
                                    self.core.share_send_stats().as_ref(),
                                )))
                            })
                            .child(
                                div()
                                    .absolute()
                                    .top(px(8.))
                                    .right(px(8.))
                                    .child(self.share_stats_button(p.user, cx)),
                            )
                    })
                    .into_any_element()
            }
        };
        let space = self.core.store().instance(inst).and_then(|s| {
            let channel = s.voice_states.get(&p.user)?.channel_id;
            s.space_of(channel)
        });
        let target = Target::Member(inst.clone(), space, p.user);
        let click_key = share_key.clone();
        let has_picture = picture.is_some() || filling.is_some();
        // Beside a share: small, in the corner nothing else uses.
        let inset = camera.filter(|_| picture.is_some()).map(|camera| {
            let width = (tile.0 * 0.26).clamp(72., 320.);
            div()
                .absolute()
                .bottom(px(8.))
                .right(px(8.))
                .w(px(width))
                .h(px(width / share_aspect(camera)))
                .child(
                    img(camera.image.clone())
                        .size_full()
                        .rounded(theme::radius_small())
                        .object_fit(gpui_kit::ObjectFit::Contain),
                )
        });
        let user = p.user;
        // The ring thickens and turns green on a spring while they speak, over the content, so
        // nothing inside moves.
        let ring = div().absolute().inset_0().rounded(radius).with_spring(
            SharedString::from(format!("tile-ring-{user}")),
            gpui_kit::SpringAnimation::new(ring_spring(p.speaking)).to(p.speaking),
            |d, phase| {
                let t = phase.0.clamp(0., 1.);
                theme::border_width(d, px(1. + t)).border_color(theme::mix(
                    theme::border(),
                    theme::speaking(),
                    t,
                ))
            },
        );
        let says = [
            (p.speaking, "speaking"),
            (p.deafened, "deafened"),
            (p.muted && !p.deafened, "muted"),
            (sharing, "sharing the screen"),
            (camera.is_some(), "camera on"),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .fold(p.name.to_string(), |all, (_, what)| {
            format!("{all}, {what}")
        });
        let (w, h) = tile;
        let tile = div()
            .id(SharedString::from(format!("tile-{user}")))
            .named(gpui_kit::Role::Button, says)
            .map(|d| {
                crate::ui::quiet_tab_stop(d, self, &SharedString::from(format!("tile-{user}")), cx)
            })
            .relative()
            .size_full()
            .rounded(radius)
            .overflow_hidden()
            .bg(theme::sidebar())
            .when((sharing && !own && !watched) || has_picture, |d| {
                d.cursor_pointer()
            })
            .on_hover(self.track_hover(format!("tile-{user}"), cx))
            // Someone who joins (or a share that is enlarged or put back) fades in.
            .child(div().size_full().child(content).with_animation(
                SharedString::from(format!("tile-in-{user}-{enlarged}")),
                gpui_kit::Animation::new(theme::fade() * 2).with_easing(gpui_kit::ease_out_quint()),
                |d, t| d.opacity(t),
            ))
            .children(inset)
            .child(ring)
            // A click on a share I do not watch starts watching it; on a share enlarges it, and
            // on the enlarged one goes back to everyone.
            .on_click(cx.listener(move |this, _, _, cx| {
                if sharing && !own && !watched {
                    this.watch_share(click_key.clone(), true);
                } else if has_picture {
                    this.enlarged_share = (!enlarged).then(|| click_key.clone());
                }
                cx.notify();
            }));
        // The tile's place stays put while the tile grows into it from a little smaller.
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .w(px(w))
            .h(px(h))
            .child(
                div()
                    .relative()
                    .child(self.with_menu(tile, target, cx))
                    .with_animation(
                        SharedString::from(format!("tile-grow-{user}-{enlarged}")),
                        gpui_kit::Animation::new(theme::fade() * 2)
                            .with_easing(gpui_kit::ease_out_quint()),
                        move |d, t| {
                            let scale = 0.96 + 0.04 * t;
                            d.w(px(w * scale)).h(px(h * scale))
                        },
                    ),
            )
            .into_any_element()
    }

    /// The header's voice button of the open room.
    pub fn voice_header_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (inst, channel) = match &self.page {
            Page::Voice(inst, channel) => (inst.clone(), *channel),
            Page::Chat(inst, channel) => {
                // A DM's call button.
                let kind = self
                    .core
                    .store()
                    .instance(inst)
                    .and_then(|s| s.channel(*channel))
                    .map(|c| c.kind);
                if !matches!(kind, Some(ChannelKind::Dm | ChannelKind::GroupDm)) {
                    return None;
                }
                (inst.clone(), *channel)
            }
            _ => return None,
        };
        // In the call: the voice panel's own button leaves it.
        if self.core.voice_channel() == Some((inst.clone(), channel)) {
            return None;
        }
        let joining = self.joining.is_some();
        let label = if joining {
            "Joining…"
        } else if matches!(self.page, Page::Chat(..)) {
            "Call"
        } else {
            "Join voice"
        };
        Some(
            crate::ui::Button::new("header-voice", label)
                .primary()
                .disabled(joining)
                .on_click(move |this, _, cx| {
                    this.join_voice(inst.clone(), channel, cx);
                })
                .render(self, cx)
                .into_any_element(),
        )
    }
}
