//! The menu with a person's volume, opened from their row or tile.

use super::*;

/// The open per-user volume menu.
pub struct VolumeMenu {
    pub inst: InstanceId,
    pub user: Id,
    pub name: String,
    pub at: crate::modal::PopupFrom,
    pub volume: f32,
    pub muted: bool,
    /// The volume of their screen share's sound, while I watch it.
    pub share_volume: Option<f32>,
    pub(super) volume_slider: Entity<SliderState>,
    pub(super) share_slider: Option<Entity<SliderState>>,
    pub(super) _sliders: Vec<Subscription>,
}

impl Shell {
    pub fn open_volume_menu(
        &mut self,
        inst: InstanceId,
        user: Id,
        at: crate::modal::PopupFrom,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = {
            let store = self.core.store();
            store.instance(&inst).map_or_else(String::new, |s| {
                let space = s
                    .voice_states
                    .get(&user)
                    .and_then(|v| s.space_of(v.channel_id));
                s.display_name(space, user)
            })
        };
        let volume = self.core.user_volume(&inst, user);
        let share_volume = self
            .watching_shares
            .contains(&(inst.clone(), user))
            .then(|| self.core.share_volume(&inst, user));
        let slider = |value: f32, cx: &mut Context<Self>| {
            cx.new(|_| {
                SliderState::new()
                    .min(0.)
                    .max(hermes_client_core::audio::MAX_VOLUME)
                    .step(0.05)
                    .default_value(value)
            })
        };
        let volume_slider = slider(volume, cx);
        let mut subscriptions = vec![cx.subscribe_in(
            &volume_slider,
            window,
            |this, _, event: &SliderEvent, _, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                if let Some(menu) = &mut this.volume_menu {
                    menu.volume = value.end();
                    if let Err(err) = this
                        .core
                        .set_user_volume(&menu.inst, menu.user, value.end())
                    {
                        tracing::warn!("volume not saved: {err}");
                    }
                }
                cx.notify();
            },
        )];
        let share_slider = share_volume.map(|value| {
            let state = slider(value, cx);
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                |this, _, event: &SliderEvent, _, cx| {
                    let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                    if let Some(menu) = &mut this.volume_menu {
                        menu.share_volume = Some(value.end());
                        if let Err(err) =
                            this.core
                                .set_share_volume(&menu.inst, menu.user, value.end())
                        {
                            tracing::warn!("stream volume not saved: {err}");
                        }
                    }
                    cx.notify();
                },
            ));
            state
        });
        self.cancel_closing("volume-menu-in");
        self.volume_menu = Some(VolumeMenu {
            muted: self.core.user_muted(&inst, user),
            inst,
            user,
            name,
            at,
            volume,
            share_volume,
            volume_slider,
            share_slider,
            _sliders: subscriptions,
        });
        cx.notify();
    }

    pub fn render_volume_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.volume_menu.as_ref()?;
        let level = |name: &'static str, value: f32| {
            div()
                .flex()
                .text_size(theme::caption_size())
                .child(div().flex_1().child(name))
                .child(
                    div()
                        .text_color(theme::text_secondary())
                        .child(hermes_client_core::audio::volume_label(value)),
                )
        };
        Some(crate::modal::popup(
            "volume-menu-in",
            menu.at,
            240.,
            self.viewport,
            crate::modal::popup_card("volume-menu", 240.)
                .aria_label(format!("Volume of {}", menu.name))
                .gap(px(8.))
                .p(px(10.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.close_later("volume-menu-in", |s| s.volume_menu = None, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(menu.name.clone()),
                )
                .child(level("Volume", menu.volume))
                .child(
                    Slider::new(&menu.volume_slider)
                        .cursor_pointer()
                        .accessibility_label("Volume"),
                )
                .children(menu.share_volume.map(|v| level("Stream volume", v)))
                .children(menu.share_slider.as_ref().map(|s| {
                    Slider::new(s)
                        .cursor_pointer()
                        .accessibility_label("Stream volume")
                }))
                .child(
                    Checkbox::new("volume-mute")
                        .cursor_pointer()
                        .label("Mute for me")
                        .checked(menu.muted)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            if let Some(menu) = &mut this.volume_menu {
                                menu.muted = *checked;
                                this.core.set_user_muted(&menu.inst, menu.user, *checked);
                            }
                            cx.notify();
                        })),
                ),
        ))
    }
}
