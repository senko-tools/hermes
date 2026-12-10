//! How things move: named springs, fades, the motion speed setting, and pages coming in.

use super::*;

/// Named springs, so the same kind of motion feels the same everywhere.
/// Soft: chevrons turning, panels opening, counts settling, shapes changing.
pub const SPRING_SOFT: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(420., 32., 1.);

/// Pop: something small appearing with a little bounce (a new reaction, a badge).
pub const SPRING_POP: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(520., 22., 1.);

/// Toggle: a button that swells a little as it turns on (mute, speaking).
pub const SPRING_TOGGLE: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(420., 24., 1.);

/// Slide: something travelling a long way without a bounce (the rail's pill, progress bars).
pub const SPRING_SLIDE: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(300., 32., 1.);

/// How long a page, tab or list takes to fade in, or out under the next one, at the snappy
/// speed. Use [`fade`], which follows the motion speed setting.
pub const FADE: std::time::Duration = std::time::Duration::from_millis(120);

/// The motion speed setting as a time scale (the bits of an `f32`).
pub(super) static MOTION: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0x3FB3_3333);

/// The motion speed settings, their names and how much longer than snappy each one takes.
pub const MOTION_SPEEDS: [(MotionSpeed, &str, f32); 3] = [
    (MotionSpeed::Snappy, "Snappy", 1.0),
    (MotionSpeed::Normal, "Normal", 1.4),
    (MotionSpeed::Calm, "Calm", 2.0),
];

/// Follows `general.motion_speed`.
pub fn set_motion_speed(speed: MotionSpeed) {
    let scale = MOTION_SPEEDS
        .iter()
        .find(|(s, ..)| *s == speed)
        .map_or(1.4, |(.., scale)| *scale);
    MOTION.store(scale.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// How much longer than snappy things take now.
pub fn motion() -> f32 {
    f32::from_bits(MOTION.load(std::sync::atomic::Ordering::Relaxed))
}

/// [`FADE`] at the current motion speed.
pub fn fade() -> std::time::Duration {
    FADE.mul_f32(motion())
}

/// `spring` at the current motion speed: as bouncy, but slower or faster.
pub fn paced(spring: gpui_kit::SpringConfig) -> gpui_kit::SpringConfig {
    let m = motion();
    gpui_kit::SpringConfig::new(spring.stiffness / (m * m), spring.damping / m, spring.mass)
}

/// Fades `element` in where it is, once each time `id` first shows: a page or tab that just
/// opened. Nothing moves, so the eye stays on the content. It fills its parent.
/// How long a page takes to go when another one opens: the first part of the dip.
pub fn page_out() -> std::time::Duration {
    fade().mul_f32(0.5)
}

/// How long the new page then takes to come in.
pub fn page_in() -> std::time::Duration {
    fade().mul_f32(0.9)
}

/// A page coming in after the one before has gone ([`page_out`]): nothing shows of it until
/// then, then it fades in where it is (#4: the two pages never show at once, nothing moves).
pub fn enter_after_dip(
    id: impl Into<gpui_kit::ElementId>,
    element: impl gpui_kit::IntoElement,
) -> gpui_kit::AnyElement {
    use gpui_kit::prelude::*;
    use gpui_kit::{Animation, AnimationExt as _};
    let (out, into) = (page_out(), page_in());
    let total = out + into;
    let wait = out.as_secs_f32() / total.as_secs_f32().max(f32::EPSILON);
    gpui_kit::div()
        .relative()
        .size_full()
        .child(element)
        .with_animation(id, Animation::new(total), move |d, t| {
            let t = ((t - wait) / (1. - wait)).clamp(0., 1.);
            // Ease out: most of the way in quickly, the last bit gently.
            d.opacity(1. - (1. - t).powi(3))
        })
        .into_any_element()
}

pub fn enter(
    id: impl Into<gpui_kit::ElementId>,
    element: impl gpui_kit::IntoElement,
) -> gpui_kit::AnyElement {
    use gpui_kit::prelude::*;
    use gpui_kit::{Animation, AnimationExt as _, ease_out_quint};
    gpui_kit::div()
        .relative()
        .size_full()
        .child(element)
        .with_animation(
            id,
            Animation::new(fade()).with_easing(ease_out_quint()),
            |d, t| d.opacity(t),
        )
        .into_any_element()
}
