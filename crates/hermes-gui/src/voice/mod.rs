//! Voice (PLAN.md sections 12.6, 15.1 and 15.4): joining and leaving, mute and deafen, the panel
//! over the user panel with its network graph, the room page, the per-user volume menu, and the
//! incoming-call banner with its ring. One file per part: `call`, `panel`, `buttons`, `room`,
//! `network`, `volume_menu`, `share`.

use crate::ui::HoverFill as _;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnimationExt as _, AnyElement, Context, Entity, FontWeight, Pixels, SharedString, Size,
    Subscription, Window, canvas, div, img, size,
};
use hermes_client_core::audio::{InputMode, Sound};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::ChannelKind;
use hermes_client_core::voice::VoiceLink;
use hermes_client_core::{InstanceId, VoiceStatus, view};

use crate::assets::{self, icon};
use crate::menu_entries::Target;
use crate::shell::{ChannelKey, Page, Shell};
use crate::theme::{self, px};

mod buttons;
mod call;
mod call_window;
mod network;
mod overlay;
pub use overlay::{OverlayPlace, overlay_screens};
mod panel;
mod room;
mod share;
pub(crate) mod share_stats;
mod volume_menu;
pub use buttons::*;
pub use network::*;
use panel::*;
#[cfg(test)]
use room::*;
pub use volume_menu::*;

/// A ringing incoming call.
pub struct Call {
    pub inst: InstanceId,
    pub channel: Id,
    pub caller: Id,
    pub since: Instant,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_scales_are_round_numbers() {
        assert_eq!(nice_top(40.), 50.);
        assert_eq!(nice_top(50.), 50.);
        assert_eq!(nice_top(61.), 100.);
        assert_eq!(nice_top(2.), 2.);
        assert_eq!(nice_top(1300.), 2000.);
        assert!(nice_top(0.).is_finite());
    }

    #[test]
    fn thinning_keeps_spikes() {
        let mut values = vec![1.0; 900];
        values[451] = 80.0;
        let points = thin(&values, 200);
        assert_eq!(points.len(), 200);
        assert!(points.iter().any(|(_, v)| *v == 80.0), "the spike survives");
        assert_eq!(thin(&[3.0, 4.0], 200), [(0.0, 3.0), (1.0, 4.0)]);
        assert!(thin(&[], 200).is_empty());
    }

    #[test]
    fn stats_say_a_shared_unit_once() {
        let line = |a: &str, b: &str, c: &str| stats_line(a.into(), b.into(), c.into());
        assert_eq!(
            line("1.2 Mbit/s", "2.0 Mbit/s", "3.1 Mbit/s"),
            "min 1.2 · avg 2.0 · max 3.1 Mbit/s"
        );
        assert_eq!(
            line("900 kbit/s", "1.0 Mbit/s", "1.5 Mbit/s"),
            "min 900 kbit/s · avg 1.0 Mbit/s · max 1.5 Mbit/s"
        );
    }

    #[test]
    fn times_read_well() {
        assert_eq!(time_ago(30), "-30 s");
        assert_eq!(time_ago(60), "-1 min");
        assert_eq!(time_ago(450), "-7 min 30 s");
    }

    #[test]
    fn the_grid_makes_tiles_as_large_as_it_can() {
        let wide = (1600.0, 900.0);
        // One tile fills the room.
        let (cols, tile) = layout(1, wide, 0.0, ASPECT);
        assert_eq!(cols, 1);
        assert_eq!(tile, (1600.0, 900.0));
        // Two side by side beat two stacked in a wide room...
        assert_eq!(layout(2, wide, 0.0, ASPECT).0, 2);
        // ...and stack in a tall one.
        assert_eq!(layout(2, (600.0, 900.0), 0.0, ASPECT).0, 1);
        // Four make a 2×2 grid; five a 3-column one.
        assert_eq!(layout(4, wide, 12.0, ASPECT).0, 2);
        assert_eq!(layout(5, wide, 12.0, ASPECT).0, 3);
        // Tiles never overflow the room, gaps included.
        for n in 1..=25 {
            let (cols, tile) = layout(n, wide, 12.0, ASPECT);
            let rows = n.div_ceil(cols) as f32;
            assert!(tile.0 * cols as f32 + 12.0 * (cols as f32 - 1.0) <= wide.0 + 0.01);
            assert!(tile.1 * rows + 12.0 * (rows - 1.0) <= wide.1 + 0.01);
            assert!((tile.0 / tile.1 - ASPECT).abs() < 0.01);
        }
        // A room too small for anything gives empty tiles instead of panicking.
        assert_eq!(layout(3, (0.0, 0.0), 12.0, ASPECT).1, (0.0, 0.0));
        // Never smaller than TILE_MIN: fewer columns, and the rows scroll.
        let (cols, tile) = min_layout(layout(12, (500.0, 300.0), 12.0, ASPECT), 500.0, 12.0);
        assert_eq!(tile, TILE_MIN);
        assert_eq!(cols, 2, "two of 176 px fit across 500 px");
    }

    #[test]
    fn a_share_tile_takes_the_share_shape() {
        let room = (1600.0, 900.0);
        // Alone, a share grows until it meets the room's width or height.
        for (aspect, want) in [
            (4.0 / 3.0, (1200.0, 900.0)),
            (21.0 / 9.0, (1600.0, 1600.0 * 9.0 / 21.0)),
            (3.0 / 4.0, (675.0, 900.0)),
            (16.0 / 9.0, (1600.0, 900.0)),
        ] {
            let (_, cell) = layout(1, room, 0.0, aspect);
            let tile = fit_aspect(cell, aspect);
            assert!(
                (tile.0 - want.0).abs() < 0.5 && (tile.1 - want.1).abs() < 0.5,
                "{aspect}: {tile:?}"
            );
        }
        // Among others, it keeps its shape inside its 16:9 cell.
        let (_, cell) = layout(4, room, 12.0, ASPECT);
        let tall = fit_aspect(cell, 3.0 / 4.0);
        assert!(tall.0 < cell.0 && (tall.1 - cell.1).abs() < 0.01);
        assert_eq!(fit_aspect(cell, f32::NAN), cell);
    }

    fn link(sent: u64, lost: u64, down: u64, up: u64) -> VoiceLink {
        VoiceLink {
            rtt_ms: 30,
            sent_bytes: up,
            received_bytes: down,
            sent_packets: sent,
            lost_packets: lost,
            server: "127.0.0.1:7799".parse().unwrap(),
        }
    }

    #[test]
    fn network_samples_are_per_second_differences() {
        let mut net = NetHistory::default();
        net.push(30, Some(link(100, 0, 1000, 500)));
        assert_eq!(net.samples[0].down_kbit, 0.0, "nothing to compare with yet");
        net.push(31, Some(link(200, 10, 2000, 1000)));
        let sample = net.samples[1];
        assert_eq!(sample.ping_ms, 31);
        assert_eq!(sample.loss_pct, 10.0);
        assert_eq!(sample.down_kbit, 8.0);
        assert_eq!(sample.up_kbit, 4.0);
        for _ in 0..HISTORY * 2 {
            net.push(1, None);
        }
        assert_eq!(net.samples.len(), HISTORY);
    }
}
