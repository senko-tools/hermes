//! Joining and leaving voice, muting, and calls that ring.

use super::*;
use crate::ui::Named as _;

/// An incoming call rings for at most this long.
pub(super) const RING_FOR: Duration = Duration::from_secs(30);

/// One ring sound is about 1.6 s; it is repeated at this interval.
pub(super) const RING_EVERY: Duration = Duration::from_millis(2000);

impl Shell {
    /// Join (or switch to) the voice room of a voice channel or DM. In a DM nobody is in, this
    /// starts a call. While a join runs, further requests do nothing; while leaving runs, the
    /// join waits for it (it used to be dropped: "joining back did nothing").
    pub fn join_voice(&mut self, inst: InstanceId, channel: Id, cx: &mut Context<Self>) {
        if self.refused_in_channel(&inst, channel, cx) {
            return;
        }
        let key = (inst.clone(), channel);
        if self.leaving_voice {
            self.join_after_leave = Some(key);
            return;
        }
        if self.core.voice_channel().as_ref() == Some(&key) || self.joining.is_some() {
            return;
        }
        self.joining = Some(key.clone());
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.join_or_call(&inst, channel)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |this, result, _, cx| {
                this.joining = None;
                match result {
                    Ok(()) => {
                        this.last_spoke = std::time::Instant::now();
                        if this
                            .call
                            .as_ref()
                            .is_some_and(|c| c.inst == key.0 && c.channel == key.1)
                        {
                            this.stop_ringing();
                        }
                        this.net.clear();
                        if !this.config.voice.noise_suppression
                            && !this.config.voice.echo_cancellation
                            && !this.headphones_hint_shown
                        {
                            this.headphones_hint_shown = true;
                            this.info(
                                "Noise suppression and echo cancellation are off: headphones are \
                                 recommended.",
                                cx,
                            );
                        }
                    }
                    Err(err) => this.error(format!("Could not join voice: {err}"), cx),
                }
            },
        );
        cx.notify();
    }

    pub fn leave_voice(&mut self, cx: &mut Context<Self>) {
        // The panel closes down: an empty one of its height shrinks away.
        self.close_later("voice-panel", |_| {}, cx);
        self.leaving_voice = true;
        let core = self.core.clone();
        self.run(
            cx,
            async move { core.leave_voice().await },
            |this, (), _, cx| {
                this.leaving_voice = false;
                this.net.clear();
                this.close_later("network-in", |s| s.network_open = None, cx);
                if let Some((inst, channel)) = this.join_after_leave.take() {
                    this.join_voice(inst, channel, cx);
                }
            },
        );
    }

    pub fn toggle_mute(&mut self, _cx: &mut Context<Self>) {
        // Unmuting while deafened undeafens too (deafened implies muted).
        if self.core.self_deaf() {
            self.core.set_self_deaf(false);
            self.core.set_self_mute(false);
        } else {
            self.core.set_self_mute(!self.core.self_mute());
        }
        self.update_tray_voice();
    }

    /// Mutes or unmutes, whatever it was before (the keys for one of the two).
    pub fn set_muted(&mut self, muted: bool) {
        if !muted && self.core.self_deaf() {
            self.core.set_self_deaf(false);
        }
        self.core.set_self_mute(muted);
        self.update_tray_voice();
    }

    pub fn toggle_deafen(&mut self, _cx: &mut Context<Self>) {
        self.core.set_self_deaf(!self.core.self_deaf());
        self.update_tray_voice();
    }

    /// An incoming call: show the banner and ring (unless I am in that room already).
    pub fn incoming_call(
        &mut self,
        inst: InstanceId,
        channel: Id,
        caller: Id,
        cx: &mut Context<Self>,
    ) {
        if self.core.voice_channel() == Some((inst.clone(), channel)) {
            return;
        }
        // Do not disturb means no ringing (the account's own status counts, #100); the call
        // still shows in the channel.
        // A muted account does not ring either.
        if self.core.account_presence(&inst)
            == hermes_client_core::proto::models::PresenceStatus::Dnd
            || self.core.is_account_muted(&inst)
        {
            return;
        }
        if !self.config.notifications.quiet_let_calls
            && self.core.quiet_hours(hermes_client_core::now_ms())
        {
            return;
        }
        self.call = Some(Call {
            inst,
            channel,
            caller,
            since: Instant::now(),
        });
        self.core.play_sound(Sound::Ring);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(RING_EVERY).await;
                let again = this.update(cx, |this, cx| {
                    let Some(call) = &this.call else {
                        return false;
                    };
                    if call.since.elapsed() >= RING_FOR {
                        this.stop_ringing();
                        cx.notify();
                        return false;
                    }
                    this.core.play_sound(Sound::Ring);
                    true
                });
                if !matches!(again, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// The caller left or someone answered: stop the banner if it is for `channel`.
    pub fn call_ring_stopped(&mut self, inst: &str, channel: Id) {
        if self
            .call
            .as_ref()
            .is_some_and(|c| c.inst == inst && c.channel == channel)
        {
            self.stop_ringing();
        }
    }

    pub(super) fn stop_ringing(&mut self) {
        if self.call.take().is_some() {
            self.core.stop_sounds();
        }
    }

    /// Does not take the call. With `silently` nobody is told: for the caller it goes on ringing
    /// until it ends, as if I were not there.
    pub(super) fn decline_call(&mut self, silently: bool, cx: &mut Context<Self>) {
        let Some(call) = self.call.take() else {
            return;
        };
        self.core.stop_sounds();
        cx.notify();
        let known = (self.core.store().instance(&call.inst)).is_some_and(|s| {
            s.has_feature(hermes_client_core::proto::compat::features::CALL_DECLINE)
        });
        if !known {
            // An older server: it stops here only, and the caller is not told either way.
            return;
        }
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.rest(&call.inst)?
                    .decline_call(call.channel, silently)
                    .await
                    .map_err(|e| e.to_string())
            },
            |this, result, _, cx| {
                if let Err(err) = result {
                    this.error(format!("Could not decline the call: {err}"), cx);
                }
            },
        );
    }

    /// Someone I called said no.
    pub fn call_declined(&mut self, inst: &str, user: Id, cx: &mut Context<Self>) {
        let name = (self.core.store().instance(inst)).map(|s| s.display_name(None, user));
        self.info(
            format!("{} declined your call", name.as_deref().unwrap_or("They")),
            cx,
        );
    }

    pub(super) fn answer_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(call) = self.call.take() {
            self.core.stop_sounds();
            self.select(call.inst.clone(), call.channel, window, cx);
            self.join_voice(call.inst, call.channel, cx);
        }
    }

    /// Someone is calling: a notice until it is answered, dismissed or stops ringing.
    pub fn call_notice(&self, cx: &mut Context<Self>) -> Option<crate::notice::Notice> {
        let call = self.call.as_ref()?;
        let (caller, place) = {
            let store = self.core.store();
            let s = store.instance(&call.inst);
            let caller = s.map_or_else(
                || "Someone".to_owned(),
                |s| s.display_name(None, call.caller),
            );
            let place = s
                .and_then(|s| {
                    let c = s.channel(call.channel)?;
                    (c.kind == ChannelKind::GroupDm).then(|| view::channel_title(s, c))
                })
                .map(|title| format!(" in {title}"))
                .unwrap_or_default();
            (caller, place)
        };
        Some(
            crate::notice::Notice::new(
                format!("call-{}-{}", call.inst, call.channel.0),
                crate::notice::Severity::Success,
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("{caller} is calling{place}")),
            )
            .words(format!("{caller} is calling{place}"))
            // The phone rings: a little shake, then a rest, over and over.
            .icon(icon(assets::PHONE, 18., theme::success()).with_animation(
                "call-ring",
                gpui_kit::Animation::new(Duration::from_millis(1600)).repeat(),
                |d, t| {
                    let shake = if t < 0.4 {
                        (t / 0.4 * std::f32::consts::TAU * 3.).sin() * (1. - t / 0.4)
                    } else {
                        0.
                    };
                    d.with_transformation(gpui_kit::Transformation::rotate(gpui_kit::radians(
                        0.35 * shake,
                    )))
                },
            ))
            .button(
                crate::ui::Button::new("call-join", "Join")
                    .primary()
                    .on_click(|this, window, cx| this.answer_call(window, cx))
                    .render(self, cx)
                    .occlude(),
            )
            .button(
                crate::ui::Button::new("call-decline", "Decline")
                    .on_click(|this, _, cx| this.decline_call(false, cx))
                    .render(self, cx)
                    .occlude(),
            )
            .button(
                crate::ui::Button::new("call-silence", "Silence")
                    .on_click(|this, _, cx| this.decline_call(true, cx))
                    .render(self, cx)
                    .tip("Stops the ringing. The caller doesn't notice.")
                    .occlude(),
            ),
        )
    }
}
