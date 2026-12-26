//! The voice panel over the user panel: where I am, my buttons, and the people in the room.

use super::*;
use crate::ui::Named as _;

/// Taller than the voice panel ever is: it opens towards this.
pub(super) const VOICE_PANEL_MAX: f32 = 200.;

/// How much wider Leave grows under the pointer, for its name.
pub(super) const LEAVE_LABEL: f32 = 48.;

impl Shell {
    /// The panel over the user panel while in voice: where, the connection, and the buttons.
    pub fn render_voice_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (inst, channel) = self.core.voice_channel()?;
        let place = {
            let store = self.core.store();
            let s = store.instance(&inst);
            match s.and_then(|s| Some((s, s.channel(channel)?))) {
                Some((s, c)) => match s.space_of(channel).and_then(|id| s.spaces.get(&id)) {
                    Some(space) => {
                        format!("{} · {}", c.name.as_deref().unwrap_or(""), space.space.name)
                    }
                    None => view::channel_title(s, c),
                },
                None => "Voice".to_owned(),
            }
        };
        let status = self.core.voice_status();
        let connected = matches!(status, VoiceStatus::Connected { .. });
        let quality = match &status {
            VoiceStatus::Connected { ping_ms, loss_pct } => {
                format!("{ping_ms} ms · {loss_pct:.1} % loss")
            }
            VoiceStatus::Connecting => "Connecting…".to_owned(),
            VoiceStatus::Reconnecting { attempt } => format!("Reconnecting (try {attempt})…"),
            VoiceStatus::Disconnected => "Disconnected".to_owned(),
        };
        let ptt = (self.core.audio_settings().mode == InputMode::PushToTalk
            || self.core.voice_requires_ptt())
        .then_some(self.ptt_down);
        let state_color = match status {
            VoiceStatus::Connected { .. } => theme::success(),
            VoiceStatus::Disconnected => theme::danger(),
            _ => theme::accent(),
        };
        let (room_inst, _) = (inst.clone(), ());
        let info = div()
            .id("voice-panel-info")
            .named(gpui_kit::Role::Button, "Go to the call")
            .map(|d| crate::ui::quiet_tab_stop(d, self, &"voice-panel-info".into(), cx))
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(4.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            // The place brightens under the pointer (the status line has its own colour).
            .text_color(theme::text_secondary())
            .on_hover(self.track_hover("voice-panel-info", cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select(room_inst.clone(), channel, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(if connected {
                        // Connected: the colour flows from the waiting accent to green.
                        icon(assets::WAVEFORM, 14., state_color)
                            .with_spring(
                                "voice-state-icon",
                                gpui_kit::SpringAnimation::new(crate::theme::paced(
                                    crate::hover::HOVER_SPRING,
                                ))
                                .to(true)
                                .from(false),
                                |d, phase| {
                                    d.text_color(theme::mix(
                                        theme::accent(),
                                        theme::success(),
                                        phase.0.clamp(0., 1.),
                                    ))
                                },
                            )
                            .into_any_element()
                    } else {
                        // Still on its way: the icon breathes.
                        icon(assets::WAVEFORM, 14., state_color)
                            .with_animation(
                                "voice-connecting",
                                gpui_kit::Animation::new(Duration::from_millis(1200))
                                    .repeat()
                                    .with_easing(gpui_kit::pulsating_between(0.35, 1.)),
                                move |d, t| d.text_color(theme::alpha(state_color, t)),
                            )
                            .into_any_element()
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .child(match status {
                                VoiceStatus::Connected { .. } => "Voice connected",
                                VoiceStatus::Connecting => "Voice connecting",
                                VoiceStatus::Reconnecting { .. } => "Voice reconnecting",
                                VoiceStatus::Disconnected => "Voice disconnected",
                            })
                            .with_spring(
                                "voice-state-text",
                                gpui_kit::SpringAnimation::new(crate::theme::paced(
                                    crate::hover::HOVER_SPRING,
                                ))
                                .to(connected),
                                move |d, phase| {
                                    let from = if connected {
                                        theme::accent()
                                    } else {
                                        state_color
                                    };
                                    d.text_color(theme::mix(
                                        from,
                                        state_color,
                                        phase.0.clamp(0., 1.),
                                    ))
                                },
                            ),
                    )
                    .children(ptt.map(|held| {
                        div()
                            .px(px(6.))
                            .rounded(theme::radius_small())
                            .border_1()
                            .border_color(theme::border())
                            .text_size(theme::caption_size())
                            .when(held, |d| {
                                d.bg(theme::speaking()).text_color(theme::on_accent())
                            })
                            .when(!held, |d| d.text_color(theme::text_tertiary()))
                            .child("PTT")
                    })),
            )
            .child(crate::ui::tint(
                div()
                    .truncate()
                    .text_size(theme::caption_size())
                    .child(place),
                "voice-panel-place",
                self.is_hovered("voice-panel-info"),
                theme::text_secondary(),
                theme::accent(),
            ));
        let encryption = self.render_voice_encryption();
        // The connection line opens the network graph.
        let network = div()
            .id("voice-panel-network")
            .named(gpui_kit::Role::Button, format!("Connection: {quality}"))
            .map(|d| crate::ui::quiet_tab_stop(d, self, &"voice-panel-network".into(), cx))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(4.))
            .py(px(2.))
            .rounded(theme::radius_small())
            .cursor_pointer()
            .text_size(theme::caption_size())
            .text_color(theme::text_tertiary())
            .on_hover(self.track_hover("voice-panel-network", cx))
            .child(crate::ui::tint(
                div().flex_1().min_w_0().truncate().child(quality),
                "voice-panel-network-text",
                self.is_hovered("voice-panel-network"),
                theme::text_tertiary(),
                theme::accent(),
            ))
            .child(self.render_spark())
            .child(self.popup_trigger())
            .on_click(cx.listener(|this, event: &gpui_kit::ClickEvent, _, cx| {
                if this.dismissed_by_this_press(&crate::modal::PopupKey::Network) {
                    // The press closed it: it stays closed.
                } else if this.network_open.is_some() && !crate::modal::closing("network-in") {
                    this.close_later("network-in", |s| s.network_open = None, cx);
                } else {
                    this.cancel_closing("network-in");
                    this.network_open = Some(this.popup_from(event.position()));
                }
                cx.notify();
            }));
        let share = self.share_voice_button("panel-share", cx);
        let camera = self.camera_voice_button("panel-camera", cx);
        // The panel is narrow: its Leave keeps its square.
        let leave = self.leave_voice_button("panel-leave", false, cx);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(4.))
                .p(px(6.))
                .bg(theme::footer())
                .border_t_1()
                .border_color(theme::border())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(div().flex_1().min_w_0().child(info))
                        // The share menu hugs both buttons, so it covers neither.
                        .child(
                            self.hug_target(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .children(camera)
                                    .child(share)
                                    .child(leave)
                                    .into_any_element(),
                            ),
                        ),
                )
                .child(encryption)
                .child(network)
                // Its height, for the empty panel that shrinks away after leaving.
                .child({
                    let seen = self.voice_panel_height.clone();
                    canvas(
                        move |bounds, _, _| seen.set(bounds.size.height.as_f32()),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                })
                .relative()
                .overflow_hidden()
                // Joining: the panel opens upwards out of the user panel as it fades in.
                .with_animation(
                    "voice-panel-in",
                    gpui_kit::Animation::new(theme::fade() * 2)
                        .with_easing(gpui_kit::ease_out_quint()),
                    |d, t| d.max_h(px(VOICE_PANEL_MAX * t)).opacity(t),
                )
                .into_any_element(),
        )
    }

    /// Whether what is said here is safe, and who cannot be part of it.
    pub(super) fn render_voice_encryption(&self) -> AnyElement {
        let state = self.core.voice_encryption();
        let names = |users: &[Id]| {
            let store = self.core.store();
            let inst = self
                .core
                .voice_channel()
                .map(|(i, _)| i)
                .unwrap_or_default();
            users
                .iter()
                .map(|u| {
                    store
                        .instance(&inst)
                        .map_or_else(|| u.to_string(), |s| s.display_name(None, *u))
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (color, text) = match &state {
            Some(e) if !e.no_keys.is_empty() => (
                theme::warning(),
                format!("Cannot hear you (old version): {}", names(&e.no_keys)),
            ),
            Some(e) if e.ready && e.waiting.is_empty() => {
                (theme::text_tertiary(), "End-to-end encrypted".to_owned())
            }
            _ => (theme::text_tertiary(), "Securing the call…".to_owned()),
        };
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(4.))
            .text_size(theme::caption_size())
            .text_color(color)
            .child(icon(assets::LOCK, 12., color))
            .child(div().flex_1().min_w_0().truncate().child(text))
            .into_any_element()
    }

    /// Mute and deafen, as the user panel and the call bar show them (`prefix` keeps their
    /// animations apart).
    pub(super) fn mute_deafen(
        &self,
        prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> [AnyElement; 2] {
        let muted = self.core.self_mute() || self.core.self_deaf();
        let deafened = self.core.self_deaf();
        let (mute_id, deafen_id) = match prefix {
            "bar" => ("bar-mute", "bar-deafen"),
            _ => ("me-mute", "me-deafen"),
        };
        [
            self.voice_button(
                self.device_button(
                    true,
                    VoiceButton {
                        id: mute_id,
                        glyphs: (assets::MIC, assets::MIC_OFF),
                        look: Look::plain(theme::danger()),
                        on: muted,
                        tips: ("Mute".into(), "Unmute".into()),
                        hover: OnHover::Deepen,
                        warning: None,
                    },
                ),
                cx.listener(|this, _, _, cx| {
                    this.toggle_mute(cx);
                    cx.notify();
                }),
                cx,
            ),
            self.voice_button(
                self.device_button(
                    false,
                    VoiceButton {
                        id: deafen_id,
                        glyphs: (assets::HEADPHONES, assets::HEADPHONES_OFF),
                        look: Look::plain(theme::danger()),
                        on: deafened,
                        tips: ("Deafen".into(), "Undeafen".into()),
                        hover: OnHover::Deepen,
                        warning: None,
                    },
                ),
                cx.listener(|this, _, _, cx| {
                    this.toggle_deafen(cx);
                    cx.notify();
                }),
                cx,
            ),
        ]
    }

    /// A mute or deafen button whose device (`input`: the microphone) cannot be opened: crossed
    /// out and grey, the reason as its tooltip, and a small warning mark until dismissed (#84).
    pub(super) fn device_button(&self, input: bool, button: VoiceButton) -> VoiceButton {
        let Some(issue) = self.core.device_issue(input) else {
            return button;
        };
        let reason = SharedString::from(issue.reason(input));
        let off = button.glyphs.1;
        VoiceButton {
            glyphs: (off, off),
            look: Look::unavailable(),
            on: false,
            tips: (reason.clone(), reason),
            hover: OnHover::Plain,
            warning: (!self.device_marks_hidden[usize::from(input)]).then_some(input),
            ..button
        }
    }

    /// The buttons next to my name: mute, deafen and settings.
    pub fn render_me_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut buttons: Vec<AnyElement> = self.mute_deafen("me", cx).into();
        buttons.push(self.voice_button(
            VoiceButton::new(
                "me-settings",
                assets::COG,
                Look::plain(theme::accent()),
                "Settings",
            ),
            cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
            cx,
        ));
        buttons
    }

    /// Share, which turns into a red stop button under the pointer while sharing.
    pub(super) fn share_voice_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.voice_button(
            VoiceButton {
                id,
                glyphs: (assets::MONITOR_SHARE, assets::MONITOR_SHARE),
                look: Look::plain(theme::accent()),
                on: self.core.sharing_screen(),
                tips: ("Share your screen".into(), "Stop sharing".into()),
                hover: OnHover::Stop(assets::MONITOR_STOP),
                warning: None,
            },
            cx.listener(move |this, _, _, cx| this.share_button(cx)),
            cx,
        )
    }

    /// My camera, where the server forwards cameras: a preview first, or off when it is on.
    pub(super) fn camera_voice_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.core.cameras_supported() {
            return None;
        }
        Some(self.voice_button(
            VoiceButton {
                id,
                glyphs: (assets::VIDEO, assets::VIDEO),
                look: Look::plain(theme::accent()),
                on: self.core.camera_on(),
                tips: ("Turn on your camera".into(), "Turn off your camera".into()),
                hover: OnHover::Stop(assets::VIDEO_OFF),
                warning: None,
            },
            cx.listener(|this, _, _, cx| this.camera_button(cx)),
            cx,
        ))
    }

    /// Leave, which fills red under the pointer; `grow`: it also grows into a pill with its name.
    pub(super) fn leave_voice_button(
        &self,
        id: &'static str,
        grow: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.voice_button(
            VoiceButton {
                hover: OnHover::Fill { grow },
                ..VoiceButton::new(id, assets::HANG_UP, Look::negative(), "Leave")
            },
            cx.listener(|this, _, _, cx| this.leave_voice(cx)),
            cx,
        )
    }

    /// Floating over the room I am in: share on the left, mute and deafen together, leave on the
    /// right.
    /// `leaving`: the call ended and the bar sinks away.
    pub(super) fn render_call_bar(&self, leaving: bool, cx: &mut Context<Self>) -> AnyElement {
        let [mute, deafen] = self.mute_deafen("bar", cx);
        div()
            .absolute()
            .bottom(px(20.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("call-bar")
                    .occlude()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(6.))
                    .rounded(theme::radius_large())
                    .bg(theme::raised())
                    .border_1()
                    .border_color(theme::border())
                    .shadow_lg()
                    .children(self.camera_voice_button("bar-camera", cx))
                    .child(self.hug_target(self.share_voice_button("bar-share", cx)))
                    .child(
                        div()
                            .flex()
                            .rounded(theme::row_radius())
                            .bg(theme::selected())
                            .child(mute)
                            .child(deafen),
                    )
                    .child(self.leave_voice_button("bar-leave", true, cx)),
            )
            // It floats up into place when the room opens, and sinks away when I leave.
            .map(|d| {
                crate::ui::in_out(d, "call-bar-in", leaving, theme::fade() * 2, |d, t| {
                    d.bottom(px(12. + 8. * t)).opacity(t)
                })
            })
            .into_any_element()
    }

    /// Someone in a voice room, under its channel in the sidebar. `in_block`: inside a highlighted
    /// channel's block, whose bar on the left the row's hover must leave alone.
    #[allow(clippy::too_many_arguments)]
    pub fn render_voice_user(
        &self,
        inst: InstanceId,
        channel: Id,
        user: Id,
        name: String,
        muted: bool,
        deafened: bool,
        speaking: bool,
        nested: bool,
        _dm: bool,
        block: Option<crate::sidebar::RowState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let in_block = block.is_some();
        let key = format!("voice-user-{channel}-{user}");
        let (avatar, space) = {
            let store = self.core.store();
            let s = store.instance(&inst);
            let found = s.and_then(|s| s.user(user));
            (
                self.avatar(&inst, found, 22.),
                s.and_then(|s| s.space_of(channel)),
            )
        };
        let target = Target::Member(inst.clone(), space, user);
        let profile = target.clone();
        let row_id = gpui_kit::ElementId::from(SharedString::from(format!("voice-user-{user}")));
        // The name brightens with the row's hover, both ways.
        let name_hot = if in_block {
            self.is_hovered(&key)
        } else {
            self.is_hovered(&crate::ui::fill_key(&row_id))
        };
        let rest_text = if speaking {
            theme::text()
        } else {
            theme::text_secondary()
        };
        let element = div()
            .id(row_id)
            .named(
                gpui_kit::Role::ListItem,
                match (deafened, muted) {
                    (true, _) => format!("{name}, deafened"),
                    (_, true) => format!("{name}, muted"),
                    _ => name.clone(),
                },
            )
            .flex()
            .flex_shrink_0()
            .items_center()
            .relative()
            .gap(px(8.))
            .h(px(30.))
            .pl(px(if nested { 46. } else { 36. }))
            .pr(px(8.))
            // The pill starts after the bar and the name stays where it was.
            .when(in_block, |d| {
                d.ml(theme::indicator_width() + px(2.))
                    .mr(px(2.))
                    .pl(px(if nested { 44. } else { 34. }) - theme::indicator_width())
                    .pr(px(6.))
            })
            .rounded(theme::row_radius())
            .cursor_pointer()
            .text_size(theme::secondary_size())
            .text_color(rest_text)
            // In a highlighted block: a pill of the block's hue, and the name brightens.
            .map(|d| match block {
                Some(block) => d
                    .on_hover(self.track_hover(key.clone(), cx))
                    .child(self.block_hover_pill(&key, block)),
                None => d.hover_fill(self, theme::hover(), cx),
            })
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_profile(&profile, event.position(), cx);
                }),
            )
            .child(
                // The ring around the picture, in its shape (22 px and a 2 px border).
                div()
                    .flex_shrink_0()
                    .rounded(px(theme::avatar_radius(26.)))
                    .border_2()
                    .child(avatar)
                    .with_spring(
                        SharedString::from(format!("voice-ring-{channel}-{user}")),
                        gpui_kit::SpringAnimation::new(ring_spring(speaking)).to(speaking),
                        |d, phase| {
                            d.border_color(theme::alpha(theme::speaking(), phase.0.clamp(0., 1.)))
                        },
                    ),
            )
            .child(crate::ui::tint(
                div().flex_1().min_w_0().truncate().child(name),
                format!("{key}-name"),
                name_hot,
                rest_text,
                if in_block {
                    theme::text()
                } else {
                    theme::accent()
                },
            ))
            .when(muted && !deafened, |d| {
                d.child(icon(assets::MIC_OFF, 14., theme::muted_voice()))
            })
            .when(deafened, |d| {
                d.child(icon(assets::HEADPHONES_OFF, 14., theme::muted_voice()))
            });
        self.with_menu(element, target, cx).into_any_element()
    }
}
