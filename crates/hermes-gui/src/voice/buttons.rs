//! The round voice buttons (mute, deafen, share, leave) and how they look.

use super::*;
use crate::ui::Named as _;

/// The colours of a voice button: its icon at rest and under the pointer, and while it is on.
#[derive(Clone, Copy)]
pub struct Look {
    pub(super) rest: gpui_kit::Rgba,
    pub(super) hover: gpui_kit::Rgba,
    pub(super) on: gpui_kit::Rgba,
    /// A soft background of `on` under the pointer too.
    pub(super) hover_bg: bool,
}

impl Look {
    /// Leaving a call: the red of a muted microphone, with a soft red behind it on hover.
    pub fn negative() -> Look {
        Look {
            rest: theme::danger(),
            hover: theme::danger(),
            on: theme::danger(),
            hover_bg: true,
        }
    }

    /// Grey, the accent on hover, `on` while it is on.
    pub fn plain(on: gpui_kit::Rgba) -> Look {
        Look {
            rest: theme::text_secondary(),
            hover: theme::accent(),
            on,
            hover_bg: false,
        }
    }

    /// A device that cannot be used: dimmer than the rest, and quiet under the pointer.
    pub fn unavailable() -> Look {
        Look {
            rest: theme::text_tertiary(),
            hover: theme::text_secondary(),
            on: theme::text_tertiary(),
            hover_bg: false,
        }
    }
}

/// A little bouncy: a toggle overshoots once and settles in about a quarter second.
pub(super) const TOGGLE_SPRING: gpui_kit::SpringConfig = theme::SPRING_TOGGLE;

/// A speaking ring lights up almost at once (about 85% in 50 ms) and fades a little slower
/// (about 120 ms). Both are critically damped (damping 2 * sqrt(stiffness)), so they never
/// overshoot, and not paced by the motion speed: the ring is live status, and a spring starting
/// from rest already eases in, which read as a delay. Speech detection holds 250 ms between
/// words, so it does not flicker.
pub(super) fn ring_spring(speaking: bool) -> gpui_kit::SpringConfig {
    if speaking {
        gpui_kit::SpringConfig::new(4900., 140., 1.)
    } else {
        gpui_kit::SpringConfig::new(1225., 70., 1.)
    }
}

/// What the pointer does to a voice button, on top of its `Look`'s hover colour.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OnHover {
    /// Only the hover colour.
    Plain,
    /// While on, it becomes what a click does: this glyph in red ("stop" while sharing).
    Stop(&'static str),
    /// While on, it keeps its on look and the pointer only deepens its background (mute and
    /// deafen stay red and crossed out; the tooltip says what a click does). Previewing the off
    /// look read as a change that had not happened.
    Deepen,
    /// It fills with its colour and the icon tips over (leave). `grow`: it also widens into a
    /// pill with its name (the call bar); without, it keeps its square and has a tooltip.
    Fill { grow: bool },
}

/// An icon button of the voice and user panels.
pub struct VoiceButton {
    pub id: &'static str,
    /// The glyph while off, and while on; they crossfade.
    pub glyphs: (&'static str, &'static str),
    pub look: Look,
    pub on: bool,
    /// The tooltip while off, and while on.
    pub tips: (SharedString, SharedString),
    pub hover: OnHover,
    /// A small warning mark in its corner, for the microphone (`Some(true)`) or the speakers;
    /// clicking the mark hides it.
    pub warning: Option<bool>,
}

impl VoiceButton {
    /// A button with one glyph and one tooltip.
    pub fn new(id: &'static str, glyph: &'static str, look: Look, tip: &'static str) -> Self {
        VoiceButton {
            id,
            glyphs: (glyph, glyph),
            look,
            on: false,
            tips: (tip.into(), tip.into()),
            hover: OnHover::Plain,
            warning: None,
        }
    }
}

/// A voice button at `t` of the way on and `h` of the way hovered.
pub(super) fn paint_voice_button(
    d: gpui_kit::Div,
    (off_glyph, on_glyph): (&'static str, &'static str),
    look: Look,
    hover: OnHover,
    t: f32,
    h: f32,
) -> gpui_kit::Div {
    use gpui_kit::{Transformation, radians};
    // Biggest halfway through the change, either way.
    let pop = 1. + 0.22 * (std::f32::consts::PI * t).sin();
    let base = theme::mix(look.rest, look.on, t);
    let hovered_color = theme::mix(look.hover, look.on, t);
    // How far each glyph shows, the colour, the background and the tilt.
    let mut layers: Vec<(&'static str, f32)> = vec![(off_glyph, 1. - t), (on_glyph, t)];
    let mut color = theme::mix(base, hovered_color, h);
    let soft = |c: gpui_kit::Rgba, k: f32| theme::alpha(c, 0.16 * k);
    let mut bg = soft(look.on, if look.hover_bg { t.max(h) } else { t });
    let mut tilt = 0.;
    match hover {
        OnHover::Plain => {}
        OnHover::Stop(stop) => {
            let s = h * t;
            for layer in &mut layers {
                layer.1 *= 1. - s;
            }
            layers.push((stop, s));
            color = theme::mix(color, theme::danger(), s);
            bg = theme::mix(bg, soft(theme::danger(), 1.), s);
        }
        OnHover::Deepen => {
            bg = theme::alpha(look.on, 0.16 * t + 0.12 * h * t);
        }
        OnHover::Fill { grow } => {
            color = theme::mix(color, theme::on_accent(), h);
            bg = theme::alpha(look.on, 0.16 * t + h * (1. - 0.16 * t));
            tilt = -0.4 * h;
            if !grow {
                // Drawn like the other buttons below, in its square.
                let d = d.relative().bg(bg);
                return d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(off_glyph, 18., color).with_transformation(
                            Transformation::scale(size(pop, pop)).with_rotation(radians(tilt)),
                        )),
                );
            }
            // The handset keeps its square; the name slides out of it to the right.
            let glyph = icon(off_glyph, 18., color).with_transformation(
                Transformation::scale(size(pop, pop)).with_rotation(radians(tilt)),
            );
            return d
                .relative()
                .overflow_hidden()
                .justify_start()
                .w(px(32. + LEAVE_LABEL * h))
                .bg(bg)
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .size(px(32.))
                        .child(glyph),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .pr(px(10.))
                        .text_size(theme::caption_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::alpha(theme::on_accent(), h))
                        .child("Leave"),
                );
        }
    }
    // One layer per glyph, so a glyph that stays does not dim while its weights trade.
    let mut merged: Vec<(&'static str, f32)> = Vec::new();
    for (glyph, weight) in layers {
        match merged.iter_mut().find(|(g, _)| *g == glyph) {
            Some(layer) => layer.1 += weight,
            None => merged.push((glyph, weight)),
        }
    }
    let glyphs = merged
        .into_iter()
        .filter(|(_, weight)| *weight > 0.01)
        .map(|(glyph, weight)| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    icon(glyph, 18., theme::alpha(color, weight.min(1.))).with_transformation(
                        Transformation::scale(size(pop, pop)).with_rotation(radians(tilt)),
                    ),
                )
        });
    d.relative().bg(bg).children(glyphs)
}

impl Shell {
    /// Draws a voice button. Turning on fades in a soft background of the `on` colour while the
    /// icon pops and its glyph crossfades; the pointer changes it on a spring of its own.
    pub fn voice_button(
        &self,
        button: VoiceButton,
        click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_kit::{AnimationExt as _, SpringAnimation};
        let VoiceButton {
            id,
            glyphs,
            look,
            on,
            tips,
            hover,
            warning,
        } = button;
        let hovered = self.is_hovered(id);
        let tip = if on { tips.1 } else { tips.0 };
        // Leave grows into a pill with its name, so its width follows the inside.
        let grows = hover == OnHover::Fill { grow: true };
        let mark = warning.map(|input| {
            div()
                .id(SharedString::from(format!("{id}-mark")))
                .named(gpui_kit::Role::Button, "Hide this warning")
                .absolute()
                .top(px(1.))
                .right(px(1.))
                .size(px(12.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::sidebar())
                .cursor_pointer()
                .occlude()
                .child(icon(assets::ALERT, 10., theme::warning()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.device_marks_hidden[usize::from(input)] = true;
                    cx.notify();
                }))
        });
        let button = div()
            .id(id)
            .named(gpui_kit::Role::Button, tip.clone())
            .flex_shrink_0()
            .h(px(32.))
            .when(!grows, |d| d.w(px(32.)))
            .cursor_pointer()
            .on_hover(self.track_hover(id, cx))
            .on_click(click)
            // Leave names itself as it grows; the others say what they do.
            .when(!grows, |d| d.tooltip(crate::ui::tip(tip)));
        let button = crate::ui::quiet_tab_stop(button, self, &id.into(), cx).with_spring(
            id,
            SpringAnimation::new(crate::theme::paced(TOGGLE_SPRING)).to(on),
            move |d, phase| {
                let t = phase.0.clamp(0., 1.);
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .h_full()
                        .when(!grows, |d| d.w_full())
                        .rounded(theme::row_radius())
                        .with_spring(
                            SharedString::from(format!("{id}-hover")),
                            SpringAnimation::new(crate::theme::paced(crate::hover::HOVER_SPRING))
                                .to(hovered),
                            move |d, phase| {
                                let h = phase.0.clamp(0., 1.);
                                paint_voice_button(d, glyphs, look, hover, t, h)
                            },
                        ),
                )
            },
        );
        match mark {
            // The mark sits over the button's corner, drawn after it so it stays on top.
            Some(mark) => div()
                .relative()
                .flex_shrink_0()
                .child(button)
                .child(mark)
                .into_any_element(),
            None => button.into_any_element(),
        }
    }
}
