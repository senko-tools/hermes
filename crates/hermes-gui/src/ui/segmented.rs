//! Segmented controls: one of a few, in a joined track with a sliding thumb.

use super::*;

/// An icon as a [`Segment`]'s picture.
pub fn icon_preview(glyph: &'static str) -> Preview {
    std::rc::Rc::new(move |color| icon(glyph, 14., color).into_any_element())
}

// ---------------------------------------------------------------------------------------------
// The control family (#62): switch, segmented choice, radio list, dropdown, chip and buttons.
// They share a height, corners, text size, the hover spring, a focus ring (keyboard only) and
// one disabled look, and each one's shape shows how it works.

/// One option of a [`segmented`] choice.
pub struct Segment {
    pub label: SharedString,
    pub preview: Option<Preview>,
    /// Off: shown at half strength and cannot be picked, while the others can.
    pub enabled: bool,
}

impl Segment {
    pub fn new(label: impl Into<SharedString>) -> Segment {
        Segment {
            label: label.into(),
            preview: None,
            enabled: true,
        }
    }

    /// With a small picture before the label (an icon, a shape, a layout).
    pub fn with(preview: Preview, label: impl Into<SharedString>) -> Segment {
        Segment {
            label: label.into(),
            preview: Some(preview),
            enabled: true,
        }
    }

    /// Whether this one can be picked.
    pub fn enabled(mut self, enabled: bool) -> Segment {
        self.enabled = enabled;
        self
    }
}

/// The thumb's left edge and width at `t`, the chosen index as it springs along: whole numbers
/// sit exactly on an option, anything between blends the two neighbours. Overshoot past either
/// end is held at that end.
pub fn thumb_span(spans: &[(f32, f32)], t: f32) -> Option<(f32, f32)> {
    let last = spans.len().checked_sub(1)?;
    let t = t.clamp(0., last as f32);
    let i = (t.floor() as usize).min(last);
    let j = (i + 1).min(last);
    let f = t - i as f32;
    let (a, b) = (spans[i], spans[j]);
    Some((a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f))
}

/// How much of `span` the thumb covers, 0 to 1: a label turns the on-accent colour as the thumb
/// passes over it.
pub fn coverage(span: (f32, f32), thumb: (f32, f32)) -> f32 {
    if span.1 <= 0. {
        return 0.;
    }
    let overlap = (span.0 + span.1).min(thumb.0 + thumb.1) - span.0.max(thumb.0);
    (overlap / span.1).clamp(0., 1.)
}

/// One of a few short options, in one joined track. The accent thumb slides from the old choice
/// to the new one on a spring, and each label turns to the on-accent colour as it passes. With
/// `chosen` `None` nothing is filled.
#[allow(clippy::too_many_arguments)]
pub fn segmented(
    shell: &Shell,
    id: impl Into<SharedString>,
    options: Vec<Segment>,
    chosen: Option<usize>,
    enabled: bool,
    on_pick: impl Fn(&mut Shell, usize, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    segmented_in(shell, id, options, chosen, enabled, false, on_pick, cx)
}

/// [`segmented`] across the whole width it is given, each option an equal share with its label
/// centered: for options with long labels, under the setting's name.
#[allow(clippy::too_many_arguments)]
pub fn segmented_wide(
    shell: &Shell,
    id: impl Into<SharedString>,
    options: Vec<Segment>,
    chosen: Option<usize>,
    enabled: bool,
    on_pick: impl Fn(&mut Shell, usize, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    segmented_in(shell, id, options, chosen, enabled, true, on_pick, cx)
}

#[allow(clippy::too_many_arguments)]
fn segmented_in(
    shell: &Shell,
    id: impl Into<SharedString>,
    options: Vec<Segment>,
    chosen: Option<usize>,
    enabled: bool,
    stretch: bool,
    on_pick: impl Fn(&mut Shell, usize, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    use std::rc::Rc;
    const PAD: f32 = 3.;
    let id: SharedString = id.into();
    let on_pick = Rc::new(on_pick);
    let spans = shell.segment_spans.borrow().get(&id).cloned();
    // Measured spans of another option count (the list changed) are stale.
    let spans = spans.filter(|s| s.len() == options.len());
    let measured = spans.is_some();
    let spans = spans.unwrap_or_default();
    let options: Vec<_> = options
        .into_iter()
        .enumerate()
        .map(|(n, option)| {
            let key = SharedString::from(format!("{id}-{n}"));
            let enabled = enabled && option.enabled;
            let hover = enabled && hovered(shell, &key);
            let action = enabled.then(|| {
                let on_pick = on_pick.clone();
                act(cx, move |this, window, cx| on_pick(this, n, window, cx))
            });
            let hover_listener: HoverListener =
                Rc::new(shell.track_hover(SharedString::from(format!("{key}-hover")), cx));
            let focus = enabled.then(|| shell.control_focus_handle(&key, cx));
            let ring = shell.focus_shown.as_ref() == Some(&key);
            (key, option, hover, action, hover_listener, (focus, ring))
        })
        .collect();
    let options = Rc::new(options);
    let record = shell.segment_spans.clone();
    let record_id = id.clone();
    let row = {
        let options = options.clone();
        let spans = spans.clone();
        div()
            .flex()
            .h_full()
            .when(stretch, |d| d.w_full())
            .with_spring(
                SharedString::from(format!("{id}-thumb")),
                spring(chosen.unwrap_or(0) as f32),
                move |d, t| {
                    let record = record.clone();
                    let record_id = record_id.clone();
                    let d = d.on_children_prepainted(move |bounds, _, _| {
                        let Some(first) = bounds.first() else { return };
                        let origin = f32::from(first.origin.x);
                        let now: Vec<(f32, f32)> = bounds
                            .iter()
                            .map(|b| (f32::from(b.origin.x) - origin, f32::from(b.size.width)))
                            .collect();
                        let mut all = record.borrow_mut();
                        if all.get(&record_id) != Some(&now) {
                            if all.len() > 256 {
                                all.clear();
                            }
                            all.insert(record_id.clone(), now);
                        }
                    });
                    // Before the options were measured the chosen one fills itself in.
                    let thumb = if measured {
                        chosen.and_then(|_| thumb_span(&spans, t))
                    } else {
                        None
                    };
                    d.children(options.iter().enumerate().map(
                        |(n, (key, option, hover, action, hover_listener, (focus, ring)))| {
                            let fill = match (thumb, spans.get(n)) {
                                (Some(thumb), Some(span)) => coverage(*span, thumb),
                                _ if !measured && chosen == Some(n) => 1.,
                                _ => 0.,
                            };
                            let label = option.label.clone();
                            let preview = option.preview.clone();
                            // A picture alone (no label) gets a narrower, centered face.
                            let icon_only = label.is_empty();
                            let face = div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(6.))
                                .h_full()
                                .px(px(if icon_only { 10. } else { 14. }))
                                .when(stretch, |d| d.justify_center())
                                .rounded(theme::radius_small())
                                .when(!measured && fill > 0., |d| d.bg(theme::accent()))
                                .whitespace_nowrap()
                                .with_spring(
                                    SharedString::from(format!("{key}-face")),
                                    spring(if *hover { 1. } else { 0. }),
                                    move |d, h| {
                                        let h = h.clamp(0., 1.);
                                        let text =
                                            theme::mix(theme::text_secondary(), theme::accent(), h);
                                        let text = theme::mix(text, theme::on_accent(), fill);
                                        d.text_color(text)
                                            .children(preview.as_ref().map(|p| p(text)))
                                            .when(!icon_only, |d| d.child(label.clone()))
                                    },
                                );
                            let el = div()
                                .id(key.clone())
                                .named(gpui_kit::Role::RadioButton, option.label.clone())
                                .aria_toggled((chosen == Some(n)).into())
                                .unavailable(action.is_none())
                                .h_full()
                                .when(stretch, |d| d.flex_1().min_w_0())
                                .rounded(theme::radius_small())
                                .border_1()
                                .border_color(gpui_kit::transparent_black())
                                .on_hover({
                                    let l = hover_listener.clone();
                                    move |h, w, cx| l(h, w, cx)
                                })
                                .child(face);
                            match (action, focus) {
                                (Some(action), Some(focus)) => {
                                    let click = action.clone();
                                    let key_act = action.clone();
                                    super::focus_ring(
                                        el.cursor_pointer().track_focus(focus),
                                        key,
                                        *ring,
                                        1.,
                                    )
                                    .on_click(move |_, window, cx| click(window, cx))
                                    .on_key_down(
                                        move |event: &gpui_kit::KeyDownEvent, window, cx| {
                                            if matches!(
                                                event.keystroke.key.as_str(),
                                                "space" | "enter"
                                            ) {
                                                cx.stop_propagation();
                                                key_act(window, cx);
                                            }
                                        },
                                    )
                                }
                                _ if !option.enabled => el.opacity(0.5).cursor_not_allowed(),
                                _ => el,
                            }
                        },
                    ))
                },
            )
    };
    // The thumb, under the labels: it springs on the same key as the row, so the two agree.
    let thumb = div()
        .absolute()
        .top(gpui_kit::px(PAD))
        .bottom(gpui_kit::px(PAD))
        .rounded(theme::radius_small())
        .with_spring(
            SharedString::from(format!("{id}-thumb-fill")),
            spring(chosen.unwrap_or(0) as f32),
            move |d, t| match (measured, chosen, thumb_span(&spans, t)) {
                (true, Some(_), Some((x, w))) => d
                    .left(gpui_kit::px(PAD + x))
                    .w(gpui_kit::px(w))
                    .bg(theme::accent()),
                _ => d,
            },
        );
    let el = div()
        .id(id)
        .relative()
        .flex_shrink_0()
        .when(stretch, |d| d.w_full())
        .max_w_full()
        .h(control_h())
        .p(gpui_kit::px(PAD))
        .rounded(theme::radius_small())
        .bg(theme::control_track())
        .text_size(theme::body_size())
        .child(thumb)
        .child(row);
    if enabled {
        el
    } else {
        el.opacity(0.5).cursor_not_allowed()
    }
}
