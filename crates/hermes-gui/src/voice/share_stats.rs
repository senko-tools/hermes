//! The numbers on a screen share tile (`voice.share_stats`): what a laggy share is short of
//! (the sharer's uplink, the encoder, the decoder, keyframes), so it can be told and fixed.

use super::*;
use crate::screen::WatchLive;
use crate::screen::capture::SendLive;
use hermes_client_core::voice::ShareSendStats;

/// A watched share, from the watcher's side.
pub(crate) fn watch_lines(live: &WatchLive) -> Vec<String> {
    let (w, h) = live.size;
    vec![
        format!(
            "{w}×{h} · {:.0} fps in · {:.0} shown",
            live.frames_per_sec, live.shown_per_sec
        ),
        format!(
            "{} · delay +{} ms (worst +{} ms)",
            kbit(live.kbit_per_sec),
            live.delay_ms.0,
            live.delay_ms.1
        ),
        format!("decode {:.1} ms · {}", live.decode_ms, live.decoder),
        format!(
            "{} not shown · {} errors · {} keyframes asked",
            live.unshown, live.errors, live.keyframe_asks
        ),
    ]
}

/// My own share: the encoder's side and the connection's.
pub(crate) fn send_lines(live: Option<&SendLive>, net: Option<&ShareSendStats>) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(live) = live {
        let (w, h) = live.size;
        lines.push(format!("{w}×{h} · target {} fps", live.target_fps));
        lines.push(format!(
            "captured {:.0} · sent {:.0} fps · encode {:.1} ms",
            live.captured_fps, live.sent_fps, live.encode_ms
        ));
        lines.push(live.what.clone());
        lines.push(format!(
            "{} keyframes · {} held (link behind) · {} dropped · {} refused",
            live.keyframes, live.held, live.dropped, live.refused
        ));
    }
    if let Some(net) = net {
        let sent = live.map_or(String::new(), |l| {
            format!("sent {} · ", kbit(l.kbit_per_sec))
        });
        lines.push(format!(
            "{sent}carried {}",
            kbit(net.acked_bits_per_sec as f64 / 1000.0)
        ));
        lines.push(format!(
            "in flight {} frames, oldest {} ms · acked after {} ms",
            net.in_flight_frames,
            net.oldest_in_flight.as_millis(),
            net.ack_delay.as_millis()
        ));
        let loss = if net.sent_packets == 0 {
            0.0
        } else {
            net.lost_packets as f64 * 100.0 / net.sent_packets as f64
        };
        lines.push(format!(
            "RTT {} ms (best {} ms) · {loss:.1} % resent since joining",
            net.rtt.as_millis(),
            net.min_rtt.as_millis()
        ));
    }
    if lines.is_empty() {
        lines.push("Waiting for numbers…".to_owned());
    }
    lines
}

fn kbit(kbit_per_sec: f64) -> String {
    if kbit_per_sec >= 1000.0 {
        format!("{:.1} Mbit/s", kbit_per_sec / 1000.0)
    } else {
        format!("{kbit_per_sec:.0} kbit/s")
    }
}

/// The lines in a small dark box, for the top left of a tile or a pop-out.
pub(crate) fn stats_box(lines: Vec<String>) -> AnyElement {
    div()
        .absolute()
        .top(px(8.))
        .left(px(8.))
        .px(px(8.))
        .py(px(6.))
        .rounded(theme::radius_small())
        .bg(theme::scrim())
        .text_size(theme::caption_size())
        .font_family(theme::mono_font())
        .text_color(theme::text_secondary())
        .flex()
        .flex_col()
        .children(lines.into_iter().map(|line| div().child(line)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_as_plain_lines() {
        let live = WatchLive {
            decoder: "hardware".into(),
            size: (1920, 1080),
            frames_per_sec: 59.6,
            shown_per_sec: 59.0,
            kbit_per_sec: 4820.0,
            delay_ms: (12, 40),
            decode_ms: 3.12,
            unshown: 1,
            errors: 0,
            keyframe_asks: 0,
        };
        let lines = watch_lines(&live);
        assert_eq!(lines[0], "1920×1080 · 60 fps in · 59 shown");
        assert_eq!(lines[1], "4.8 Mbit/s · delay +12 ms (worst +40 ms)");
        assert_eq!(lines[2], "decode 3.1 ms · hardware");

        let net = ShareSendStats {
            in_flight_frames: 2,
            oldest_in_flight: std::time::Duration::from_millis(18),
            ack_delay: std::time::Duration::from_millis(45),
            acked_bits_per_sec: 900_000,
            rtt: std::time::Duration::from_millis(32),
            min_rtt: std::time::Duration::from_millis(28),
            lost_packets: 1,
            sent_packets: 1000,
            ..ShareSendStats::default()
        };
        let lines = send_lines(None, Some(&net));
        assert_eq!(lines[0], "carried 900 kbit/s");
        assert_eq!(
            lines[1],
            "in flight 2 frames, oldest 18 ms · acked after 45 ms"
        );
        assert_eq!(
            lines[2],
            "RTT 32 ms (best 28 ms) · 0.1 % resent since joining"
        );
        assert_eq!(send_lines(None, None), ["Waiting for numbers…"]);
    }
}
