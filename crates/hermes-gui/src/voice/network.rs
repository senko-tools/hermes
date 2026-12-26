//! How the connection is doing: samples, the spark line and the network popup's graphs.

use super::*;
use crate::ui::Named as _;

/// How many seconds of the connection are kept for the network graphs.
pub(super) const HISTORY: usize = 900;

/// The time ranges the network graphs offer, in seconds.
pub const NET_RANGES: [usize; 3] = [60, 300, 900];

/// One second of the voice connection.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NetSample {
    pub ping_ms: u32,
    /// Lost among the packets sent during this second.
    pub loss_pct: f32,
    pub down_kbit: f32,
    pub up_kbit: f32,
    /// When it was taken, Unix milliseconds.
    pub at_ms: i64,
}

/// The last two minutes of the voice connection, for the graph.
#[derive(Debug, Default)]
pub struct NetHistory {
    pub samples: VecDeque<NetSample>,
    pub link: Option<VoiceLink>,
}

impl NetHistory {
    /// Adds a second, from the connection's running totals.
    pub fn push(&mut self, ping_ms: u32, link: Option<VoiceLink>) {
        let sample = match (self.link, link) {
            (Some(old), Some(new)) => {
                let sent = new.sent_packets.saturating_sub(old.sent_packets);
                let lost = new.lost_packets.saturating_sub(old.lost_packets);
                NetSample {
                    ping_ms,
                    loss_pct: if sent == 0 {
                        0.0
                    } else {
                        lost as f32 * 100.0 / sent as f32
                    },
                    down_kbit: new.received_bytes.saturating_sub(old.received_bytes) as f32 * 8.0
                        / 1000.0,
                    up_kbit: new.sent_bytes.saturating_sub(old.sent_bytes) as f32 * 8.0 / 1000.0,
                    at_ms: 0,
                }
            }
            _ => NetSample {
                ping_ms,
                ..NetSample::default()
            },
        };
        self.link = link;
        self.samples.push_back(NetSample {
            at_ms: hermes_client_core::now_ms(),
            ..sample
        });
        while self.samples.len() > HISTORY {
            self.samples.pop_front();
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.link = None;
    }
}

/// One of the network graphs: what it shows and how.
pub(super) struct Graph {
    pub(super) name: &'static str,
    pub(super) unit: fn(f32) -> String,
    /// The value scale reaches at least this, so a quiet connection does not look busy.
    pub(super) floor: f32,
    pub(super) color: gpui_kit::Rgba,
    pub(super) value: fn(&NetSample) -> f32,
}

/// The measures of the connection popup, in the order of its tiles.
pub(super) fn net_graphs() -> Vec<Graph> {
    vec![
        Graph {
            name: "Latency",
            unit: |v| format!("{v:.0} ms"),
            floor: 40.,
            color: theme::speaking(),
            value: |s| s.ping_ms as f32,
        },
        Graph {
            // The connection's packets that had to be sent again (video, voice and control
            // together); the voice panel shows the voice actually lost.
            name: "Resent",
            unit: |v| format!("{v:.1} %"),
            floor: 2.,
            color: theme::danger(),
            value: |s| s.loss_pct,
        },
        Graph {
            name: "Download",
            unit: bitrate,
            floor: 100.,
            color: theme::link(),
            value: |s| s.down_kbit,
        },
        Graph {
            name: "Upload",
            unit: bitrate,
            floor: 100.,
            color: theme::accent(),
            value: |s| s.up_kbit,
        },
    ]
}

/// A sparkline bar's colour by its round trip: green while it is quick, amber when slow, red
/// when it would be heard.
pub(super) fn spark_color(ping_ms: u32) -> gpui_kit::Rgba {
    match ping_ms {
        0..=119 => theme::speaking(),
        120..=249 => theme::warning(),
        _ => theme::danger(),
    }
}

pub(super) fn bitrate(kbit: f32) -> String {
    if kbit >= 1000. {
        format!("{:.1} Mbit/s", kbit / 1000.)
    } else {
        format!("{kbit:.0} kbit/s")
    }
}

/// Minimum, average and maximum, with their unit once if they share it.
pub(super) fn stats_line(low: String, average: String, high: String) -> String {
    let number = |text: &str| {
        text.rsplit_once(' ')
            .map(|(n, u)| (n.to_owned(), u.to_owned()))
    };
    match (number(&low), number(&average), number(&high)) {
        (Some((l, a_unit)), Some((a, b_unit)), Some((_, c_unit)))
            if a_unit == b_unit && b_unit == c_unit =>
        {
            format!("min {l} · avg {a} · max {high}")
        }
        _ => format!("min {low} · avg {average} · max {high}"),
    }
}

/// `seconds` as a time before now: `-1 min`, `-2 min 30 s`, `-30 s`.
pub(super) fn time_ago(seconds: usize) -> String {
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("-{s} s"),
        (m, 0) => format!("-{m} min"),
        (m, s) => format!("-{m} min {s} s"),
    }
}

/// The value scale's top: the next of 1, 2 or 5 times a power of ten at or above `value`.
pub(super) fn nice_top(value: f32) -> f32 {
    let value = value.max(f32::MIN_POSITIVE);
    let power = 10_f32.powf(value.log10().floor());
    [1., 2., 5., 10.]
        .into_iter()
        .map(|step| step * power)
        .find(|top| *top >= value * 0.999)
        .unwrap_or(value)
}

/// At most `points` points of a graph, as `(sample index, value)`. A long range has more samples than
/// pixels, so each point takes the highest value it covers: a spike must not disappear.
pub(super) fn thin(values: &[f32], points: usize) -> Vec<(f32, f32)> {
    if values.is_empty() {
        return Vec::new();
    }
    let points = points.clamp(1, values.len());
    (0..points)
        .map(|n| {
            let from = n * values.len() / points;
            let to = ((n + 1) * values.len() / points).max(from + 1);
            let top = values[from..to].iter().copied().fold(f32::MIN, f32::max);
            ((from + to - 1) as f32 / 2., top)
        })
        .collect()
}

/// Draws a graph's grid, its filled line, and the line under the pointer.
pub(super) fn draw_graph(
    area: gpui_kit::Bounds<Pixels>,
    values: &[f32],
    top: f32,
    range: usize,
    color: gpui_kit::Rgba,
    hover: Option<f32>,
    window: &mut Window,
) {
    let grid = theme::alpha(theme::text_tertiary(), 0.25);
    let bottom = area.bottom();
    let middle = area.top() + area.size.height / 2.;
    for y in [area.top(), middle] {
        window.paint_quad(gpui_kit::fill(
            gpui_kit::Bounds::new(
                gpui_kit::point(area.left(), y),
                gpui_kit::size(area.size.width, gpui_kit::px(1.)),
            ),
            grid,
        ));
    }
    // The newest sample sits on the right edge, one second per step, so a graph that has only just
    // started fills up from the right.
    let step = area.size.width / (range.max(2) - 1) as f32;
    let newest = values.len().saturating_sub(1) as f32;
    let at = |index: f32, value: f32| {
        gpui_kit::point(
            area.right() - step * (newest - index),
            bottom - area.size.height * (value / top).clamp(0., 1.),
        )
    };
    // No more points than two per pixel of width at this scale.
    let points = thin(values, (f32::from(area.size.width) / 2.) as usize);
    if let (Some(first), Some(last)) = (points.first(), points.last()) {
        let mut stroke = gpui_kit::PathBuilder::stroke(gpui_kit::px(1.5));
        let mut area_fill = gpui_kit::PathBuilder::fill();
        area_fill.move_to(gpui_kit::point(at(first.0, first.1).x, bottom));
        stroke.move_to(at(first.0, first.1));
        for (index, value) in &points {
            let point = at(*index, *value);
            stroke.line_to(point);
            area_fill.line_to(point);
        }
        area_fill.line_to(gpui_kit::point(at(last.0, last.1).x, bottom));
        area_fill.close();
        if points.len() > 1 {
            if let Ok(path) = area_fill.build() {
                window.paint_path(path, theme::alpha(color, 0.2));
            }
            if let Ok(path) = stroke.build() {
                window.paint_path(path, color);
            }
        }
    }
    if let Some(along) = hover {
        window.paint_quad(gpui_kit::fill(
            gpui_kit::Bounds::new(
                gpui_kit::point(area.left() + area.size.width * along, area.top()),
                gpui_kit::size(gpui_kit::px(1.), area.size.height),
            ),
            theme::text_secondary(),
        ));
    }
}

/// The size of nothing, before the room was first measured.
pub fn no_area() -> Size<Pixels> {
    size(px(0.), px(0.))
}

impl Shell {
    /// Takes a sample of the connection once a second while in voice.
    pub fn start_net_sampler(&self, cx: &mut Context<Self>) {
        self.every(
            Duration::from_secs(1),
            |this, cx| {
                if let VoiceStatus::Connected { ping_ms, .. } = this.core.voice_status() {
                    let link = this.core.voice_link();
                    this.net.push(ping_ms, link);
                    if this.network_open.is_some() {
                        cx.notify();
                    }
                }
            },
            cx,
        );
    }

    /// The last half minute of ping, small, on the connection line.
    pub(super) fn render_spark(&self) -> AnyElement {
        let samples: Vec<u32> = self
            .net
            .samples
            .iter()
            .rev()
            .take(24)
            .rev()
            .map(|s| s.ping_ms)
            .collect();
        let top = samples.iter().copied().max().unwrap_or(1).max(40) as f32;
        let count = samples.len();
        // The newest bar grows in each second, so the line reads as live.
        let newest = self.net.samples.back().map_or(0, |s| s.at_ms);
        div()
            .flex()
            .flex_shrink_0()
            .items_end()
            .gap(px(1.))
            .h(px(12.))
            .children(samples.into_iter().enumerate().map(move |(n, ping)| {
                let height = (ping as f32 / top * 12.).clamp(1., 12.);
                let bar = div().w(px(2.)).h(px(height)).bg(spark_color(ping));
                if n + 1 == count {
                    bar.with_animation(
                        SharedString::from(format!("spark-{newest}")),
                        gpui_kit::Animation::new(Duration::from_millis(300))
                            .with_easing(gpui_kit::ease_out_quint()),
                        move |d, t| d.h(px((height * t).max(1.))),
                    )
                    .into_any_element()
                } else {
                    bar.into_any_element()
                }
            }))
            .into_any_element()
    }

    /// The network details over the sidebar: a tile per measure with its value now, the chosen
    /// one's graph, and the raw numbers in one quiet line.
    pub fn render_network(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let at = self.network_open?;
        let link = self.net.link;
        let details = link.map_or_else(
            || "Waiting for the first numbers…".to_owned(),
            |l| {
                let lost = l.lost_packets as f32 * 100.0 / l.sent_packets.max(1) as f32;
                format!(
                    "{} · round trip {} ms · {} packets, {lost:.1} % lost",
                    l.server, l.rtt_ms, l.sent_packets
                )
            },
        );
        let range = self.net_range;
        let shown: Vec<NetSample> = {
            let skip = self.net.samples.len().saturating_sub(range);
            self.net.samples.iter().skip(skip).copied().collect()
        };
        let hovered = self.net_hover.and_then(|at| {
            let ago = ((1.0 - at) * (range - 1) as f32).round() as usize;
            shown.len().checked_sub(ago + 1).map(|i| (i, ago))
        });
        let graphs = net_graphs();
        let chosen = self.net_graph.min(graphs.len() - 1);
        let tiles = graphs
            .iter()
            .enumerate()
            .map(|(n, graph)| {
                let now = shown
                    .last()
                    .map_or_else(|| "—".to_owned(), |s| (graph.unit)((graph.value)(s)));
                let selected = n == chosen;
                div()
                    .id(("net-tile", n))
                    .named(gpui_kit::Role::Button, graph.name)
                    .map(|d| {
                        crate::ui::quiet_tab_stop(
                            d,
                            self,
                            &SharedString::from(format!("net-tile-{n}")),
                            cx,
                        )
                    })
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(theme::row_radius())
                    .cursor_pointer()
                    .border_1()
                    .on_hover(self.track_hover(format!("net-tile-{n}"), cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .child(div().size(px(6.)).rounded(px(3.)).bg(graph.color))
                            .child(graph.name),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child(now),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.net_graph = n;
                        cx.notify();
                    }))
                    // Choosing a measure: its colour flows into the tile, out of the last one.
                    .with_spring(
                        ("net-tile-chosen", n),
                        crate::ui::spring(crate::ui::state(
                            self.is_hovered(&format!("net-tile-{n}")),
                            selected,
                        )),
                        {
                            let color = graph.color;
                            move |d, t| {
                                // 0 rest, 1 under the pointer, 2 chosen.
                                let (hover, t) = (t.clamp(0., 1.), (t - 1.).clamp(0., 1.));
                                d.bg(theme::mix(theme::raised(), theme::alpha(color, 0.12), t))
                                    .border_color(theme::mix(
                                        theme::alpha(theme::border(), hover),
                                        theme::alpha(color, 0.6),
                                        t,
                                    ))
                            }
                        },
                    )
            })
            .collect::<Vec<_>>();
        let graph = self.render_graph(&graphs[chosen], &shown, hovered, range, cx);
        let ranges = NET_RANGES.into_iter().map(|seconds| {
            crate::ui::chip(
                self,
                ("net-range", seconds),
                format!("{} min", seconds / 60),
                self.net_range == seconds,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.net_range = seconds;
                cx.notify();
            }))
        });
        let code = self.core.voice_encryption().map(|e| {
            format!(
                "Encryption code {} (the same for everyone in the call)",
                e.code
            )
        });
        Some(crate::modal::popup(
            "network-in",
            at,
            420.,
            self.viewport,
            crate::modal::popup_card("network", 420.)
                .aria_label("Connection")
                .gap(px(12.))
                .max_h(self.viewport.height - px(16.))
                .overflow_y_scroll()
                .p(px(14.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if this.network_open.is_some() && !crate::modal::closing("network-in") {
                        this.note_dismissed(crate::modal::PopupKey::Network);
                    }
                    this.close_later("network-in", |s| s.network_open = None, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(icon(assets::WAVEFORM, 16., theme::success()))
                        .child(
                            div()
                                .flex_1()
                                .ml(px(4.))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Connection"),
                        )
                        .children(ranges)
                        .child(
                            crate::ui::tip_button(
                                self,
                                "network-close",
                                assets::CLOSE,
                                "Close",
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_later("network-in", |s| s.network_open = None, cx);
                                cx.notify();
                            })),
                        ),
                )
                .child(div().flex().gap(px(6.)).children(tiles))
                .child(graph)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(theme::border())
                        .text_size(theme::caption_size())
                        .text_color(theme::text_tertiary())
                        .child(details)
                        .children(code),
                ),
        ))
    }

    /// A graph of the shown samples, the newest on the right: name, minimum, average and maximum, the
    /// latest value or the hovered one with its time, a value scale, and a time axis.
    pub(super) fn render_graph(
        &self,
        graph: &Graph,
        samples: &[NetSample],
        hovered: Option<(usize, usize)>,
        range: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const HEIGHT: f32 = 80.;
        let values: Vec<f32> = samples.iter().map(graph.value).collect();
        let empty = values.is_empty();
        let unit = graph.unit;
        let top = nice_top(values.iter().copied().fold(graph.floor, f32::max));
        let stats = if values.is_empty() {
            "no data yet".to_owned()
        } else {
            let low = values.iter().copied().fold(f32::MAX, f32::min);
            let high = values.iter().copied().fold(f32::MIN, f32::max);
            let average = values.iter().sum::<f32>() / values.len() as f32;
            stats_line(unit(low), unit(average), unit(high))
        };
        let readout = match hovered {
            Some((index, ago)) => format!(
                "{} ({}) · {}",
                hermes_client_core::time::format(samples[index].at_ms, "%H:%M:%S", self.utc_offset),
                if ago == 0 {
                    "now".to_owned()
                } else {
                    time_ago(ago)
                },
                unit(values[index]),
            ),
            None => values.last().map_or_else(|| "—".to_owned(), |v| unit(*v)),
        };
        let bounds = std::rc::Rc::new(std::cell::Cell::new(gpui_kit::Bounds::default()));
        let seen = bounds.clone();
        let color = graph.color;
        let hover = self.net_hover;
        let chart = canvas(
            move |area, _, _| seen.set(area),
            move |area, (), window, _| {
                draw_graph(area, &values, top, range, color, hover, window);
            },
        )
        .absolute()
        .size_full();
        let scale = |text: String| {
            div()
                .absolute()
                .left(px(4.))
                .text_size(theme::caption_size())
                .text_color(theme::text_tertiary())
                .child(text)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .child(div().font_weight(FontWeight::MEDIUM).child(graph.name))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::caption_size())
                            .text_color(theme::text_tertiary())
                            .when(hovered.is_none(), |d| d.child(stats)),
                    )
                    .child(div().flex_shrink_0().child(readout)),
            )
            .child(
                div()
                    .id(graph.name)
                    .relative()
                    .h(px(HEIGHT))
                    .overflow_hidden()
                    .rounded(theme::radius_small())
                    .bg(theme::code_background())
                    .child(chart)
                    .child(scale(unit(top)).top(px(1.)))
                    .child(scale(unit(top / 2.)).top(px(HEIGHT / 2. + 1.)))
                    // Nothing measured yet: say so where the line will be.
                    .when(empty, |d| {
                        d.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(theme::caption_size())
                                .text_color(theme::text_tertiary())
                                .child("Measuring… the first numbers come in a second")
                                .with_animation(
                                    "graph-waiting",
                                    gpui_kit::Animation::new(Duration::from_millis(1400))
                                        .repeat()
                                        .with_easing(gpui_kit::pulsating_between(0.45, 1.)),
                                    |d, t| d.opacity(t),
                                ),
                        )
                    })
                    .on_mouse_move(cx.listener(
                        move |this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                            let area: gpui_kit::Bounds<Pixels> = bounds.get();
                            if area.size.width > Pixels::ZERO {
                                let along = (event.position.x - area.left()) / area.size.width;
                                this.net_hover = Some(along.clamp(0., 1.));
                                cx.notify();
                            }
                        },
                    ))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered {
                            this.net_hover = None;
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(theme::caption_size())
                    .text_color(theme::text_tertiary())
                    .child(time_ago(range))
                    .child(time_ago(range / 2))
                    .child("now"),
            )
            .into_any_element()
    }
}
