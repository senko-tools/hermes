//! The on/off switch.

use super::*;

/// An on/off setting: a pill track whose round knob slides across and whose track fills with
/// the accent when on. The track lightens under the pointer. The caller names it for screen
/// readers (`.aria_label(..)`).
pub fn switch(
    shell: &Shell,
    id: impl Into<SharedString>,
    on: bool,
    enabled: bool,
    action: impl Fn(&mut Shell, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let id: SharedString = id.into();
    const W: f32 = 34.;
    const H: f32 = 20.;
    const KNOB: f32 = 14.;
    let hover = hovered(shell, &id) && enabled;
    let lift = div().absolute().inset_0().rounded_full().with_spring(
        SharedString::from(format!("{id}-lift")),
        spring(if hover { 1. } else { 0. }),
        |d, t| d.bg(theme::alpha(theme::hover(), 0.6 * t.clamp(0., 1.))),
    );
    let track = div()
        .relative()
        .w(px(W))
        .h(px(H))
        .rounded_full()
        .overflow_hidden()
        .with_spring(
            SharedString::from(format!("{id}-on")),
            spring(if on { 1. } else { 0. }),
            move |d, t| {
                let fill = t.clamp(0., 1.);
                d.bg(theme::mix(theme::control_track(), theme::accent(), fill))
                    .child(
                        div()
                            .absolute()
                            .top(px((H - KNOB) / 2.))
                            .left(px(3. + t * (W - KNOB - 6.)))
                            .size(px(KNOB))
                            .rounded_full()
                            .bg(theme::mix(theme::text(), theme::on_accent(), fill)),
                    )
            },
        );
    let track = track.child(lift);
    let el = div()
        .id(id.clone())
        .role(gpui_kit::Role::Switch)
        .aria_toggled(on.into())
        .unavailable(!enabled)
        .flex_shrink_0()
        .rounded_full()
        .child(track);
    pressable(el, shell, &id, enabled, Some(act(cx, action)), cx)
}
