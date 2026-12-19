//! What my share's link carries, estimated from how my frames are acknowledged (#104): the
//! encoder's bitrate follows it, fast down and slow up, instead of filling buffers until
//! watchers lose frames and ask for keyframes.

use std::time::{Duration, Instant};

use hermes_client_core::voice::ShareSendStats;

/// How often the estimate may change the bitrate.
pub const ESTIMATE_EVERY: Duration = Duration::from_millis(500);
/// A link this calm (acknowledgements this close to the best round trip) has room for more.
/// Leaves room for what is not queueing: the peer delays acknowledgements up to 25 ms,
/// mobile links jitter by tens of ms, and a frame takes a while to go out on a thin uplink.
const CALM_EXTRA: Duration = Duration::from_millis(80);
/// Queueing past the best round trip by this much means the link is full.
const FULL_EXTRA: Duration = Duration::from_millis(150);
/// Lost packets over the last half second, in percent, that count as a full link on their
/// own. Radio links lose packets at random without being full; a few lost packets out of the
/// few dozen a slow share sends in half a second say nothing.
const LOSSY_PERCENT: f64 = 10.0;
/// Lost packets that do count once acknowledgements also come late.
const LOSSY_AND_SLOW_PERCENT: f64 = 3.0;
/// The lowest bitrate the estimate goes to; below it the share steps down in size or frame
/// rate instead.
pub const ESTIMATE_FLOOR: u32 = 300_000;
/// After the share changes size or frame rate, this long before the estimate may step it down
/// for being far below the new bitrate (it climbs there in steps).
pub const ESTIMATE_SETTLE: Duration = Duration::from_secs(6);
/// The estimate has to stay too low for a size this long before the share steps down: the
/// estimate swings around what the link carries, and one dip is no reason.
pub const ESTIMATE_LOW_FOR: Duration = Duration::from_secs(3);
/// After a cut, this long without trouble before going up again.
const UP_AFTER: Duration = Duration::from_secs(2);
/// Fewer packets sent than this say nothing about loss.
const LOSS_SAMPLE: u64 = 30;
/// Going down: to this share of what got through (or of the bitrate, if more got through).
const DOWN: f64 = 0.9;
/// Going up: this much more per step, while below where the link was last full.
const UP: f64 = 1.08;
/// Near where the link was last full (or above it): only this much more per step, so the
/// share stays close to what the link carries instead of swinging around it.
const UP_NEAR: f64 = 1.02;

/// What the estimate decided this time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The link is full: the bitrate went down.
    Down(u32),
    /// The link had room: the bitrate went up.
    Up(u32),
    Hold,
}

/// The share's bitrate, following what its link carries.
#[derive(Debug)]
pub struct Estimate {
    bitrate: u32,
    floor: u32,
    ceiling: u32,
    last_cut: Option<Instant>,
    /// What got through when the link was last full.
    full_at: Option<f64>,
    last_step: Option<Instant>,
    /// The connection's lost and sent packet counters at the last step.
    counters: Option<(u64, u64)>,
}

impl Estimate {
    /// Starts at `start` bits per second, kept between `floor` and `ceiling`.
    pub fn new(start: u32, floor: u32, ceiling: u32) -> Self {
        let ceiling = ceiling.max(floor);
        Estimate {
            bitrate: start.clamp(floor, ceiling),
            floor,
            ceiling,
            last_cut: None,
            full_at: None,
            last_step: None,
            counters: None,
        }
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    /// The most the encoder may use (the user's limit or the preference's), which can change
    /// while sharing.
    pub fn set_ceiling(&mut self, ceiling: u32) {
        self.ceiling = ceiling.max(self.floor);
        self.bitrate = self.bitrate.min(self.ceiling);
    }

    /// Looks at the link every [`ESTIMATE_EVERY`]; `behind` is the share's
    /// [`ShareSendStats::behind`] at its frame rate.
    pub fn update(&mut self, now: Instant, stats: &ShareSendStats, behind: bool) -> Verdict {
        if self
            .last_step
            .is_some_and(|at| now.saturating_duration_since(at) < ESTIMATE_EVERY)
        {
            return Verdict::Hold;
        }
        self.last_step = Some(now);
        // Loss over at least `LOSS_SAMPLE` packets: three lost of seven (a still screen sends
        // little) said "43 % lost" on a link that lost nothing worth knowing. A smaller window
        // keeps adding up until it is big enough.
        let lost_percent = match self.counters {
            Some((lost, sent)) if stats.sent_packets >= sent + LOSS_SAMPLE => {
                self.counters = Some((stats.lost_packets, stats.sent_packets));
                stats.lost_packets.saturating_sub(lost) as f64 * 100.0
                    / (stats.sent_packets - sent) as f64
            }
            Some(_) => 0.0,
            None => {
                self.counters = Some((stats.lost_packets, stats.sent_packets));
                0.0
            }
        };
        let queueing = stats.ack_delay.saturating_sub(stats.min_rtt);
        let carried = stats.acked_bits_per_sec;
        // A frame waiting long alone can be one lost packet sent again (a round trip more); it
        // means a full link only when acknowledgements come late on the whole as well.
        let full = (behind && queueing > CALM_EXTRA)
            || lost_percent >= LOSSY_PERCENT
            || (lost_percent >= LOSSY_AND_SLOW_PERCENT && queueing > CALM_EXTRA)
            || queueing > FULL_EXTRA;
        if full {
            // What got through is the best guess of what fits; never above where it was, and
            // never below half of it in one step (right after a start little has gone out yet,
            // which says little about the link).
            let bitrate = f64::from(self.bitrate);
            let base = if carried > 0 {
                (carried as f64).clamp(bitrate * 0.5, bitrate)
            } else {
                bitrate
            };
            let next = ((base * DOWN) as u32).clamp(self.floor, self.ceiling);
            tracing::debug!(
                "share estimate: link full ({}{:.1} % lost, acknowledged {} ms past the best \
                 round trip, {} kbit/s carried): {} -> {} kbit/s",
                if behind { "frames waiting, " } else { "" },
                lost_percent,
                queueing.as_millis(),
                carried / 1000,
                self.bitrate / 1000,
                next / 1000
            );
            self.last_cut = Some(now);
            if carried > 0 {
                self.full_at = Some(carried as f64);
            }
            if next < self.bitrate {
                self.bitrate = next;
                return Verdict::Down(next);
            }
            return Verdict::Hold;
        }
        let calm = queueing <= CALM_EXTRA;
        let settled = self
            .last_cut
            .is_none_or(|at| now.saturating_duration_since(at) >= UP_AFTER);
        // Only a link that carries most of the bitrate proves it has room: a still screen
        // sends little, and that says nothing about more, and a link that carries less than
        // the bitrate is already full.
        let used = carried as f64 >= f64::from(self.bitrate) * 0.7;
        if calm && settled && used && self.bitrate < self.ceiling {
            let near = self
                .full_at
                .is_some_and(|full| f64::from(self.bitrate) >= full * 0.95);
            let step = if near { UP_NEAR } else { UP };
            let next = ((f64::from(self.bitrate) * step) as u32).clamp(self.floor, self.ceiling);
            self.bitrate = next;
            return Verdict::Up(next);
        }
        Verdict::Hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(ack_ms: u64, carried: u64, lost: u64, sent: u64) -> ShareSendStats {
        ShareSendStats {
            ack_delay: Duration::from_millis(ack_ms),
            min_rtt: Duration::from_millis(20),
            rtt: Duration::from_millis(25),
            acked_bits_per_sec: carried,
            lost_packets: lost,
            sent_packets: sent,
            ..ShareSendStats::default()
        }
    }

    #[test]
    fn a_full_link_cuts_to_what_got_through_and_waits_before_going_up() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut e = Estimate::new(8_000_000, 500_000, 8_000_000);
        // Queueing far past the round trip: down to 85 % of what got through.
        assert_eq!(
            e.update(at(0), &stats(400, 4_000_000, 0, 100), false),
            Verdict::Down(3_600_000)
        );
        // Not again within the half second.
        assert_eq!(
            e.update(at(100), &stats(400, 3_000_000, 0, 200), false),
            Verdict::Hold
        );
        // Calm again, but too soon after the cut.
        assert_eq!(
            e.update(at(600), &stats(30, 3_300_000, 0, 300), false),
            Verdict::Hold
        );
        // Two seconds later it creeps up.
        assert_eq!(
            e.update(at(2100), &stats(30, 3_300_000, 0, 400), false),
            Verdict::Up(3_888_000)
        );
        // Close to where the link was full (4 Mbit/s): small steps.
        assert_eq!(
            e.update(at(2600), &stats(30, 3_800_000, 0, 500), false),
            Verdict::Up(3_965_760)
        );
    }

    #[test]
    fn a_few_packets_say_nothing_about_loss() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut e = Estimate::new(4_000_000, 500_000, 8_000_000);
        e.update(at(0), &stats(30, 4_000_000, 0, 1000), false);
        // A still screen: 3 of 7 packets lost is no reason to cut.
        assert!(!matches!(
            e.update(at(500), &stats(30, 300_000, 3, 1007), false),
            Verdict::Down(_)
        ));
        // They still count once enough packets went out: 18 of 40.
        assert!(matches!(
            e.update(at(1000), &stats(30, 300_000, 18, 1040), false),
            Verdict::Down(_)
        ));
    }

    #[test]
    fn loss_and_waiting_frames_count_as_full() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut e = Estimate::new(4_000_000, 500_000, 8_000_000);
        assert_eq!(
            e.update(at(0), &stats(30, 4_000_000, 0, 1000), false),
            Verdict::Up(4_320_000)
        );
        // 5 of the next 100 packets lost on a calm link: random loss, not a full link.
        assert!(!matches!(
            e.update(at(500), &stats(30, 4_000_000, 5, 1100), false),
            Verdict::Down(_)
        ));
        // The same with late acknowledgements, or much more loss: full.
        assert!(matches!(
            e.update(at(1000), &stats(150, 4_000_000, 10, 1200), false),
            Verdict::Down(_)
        ));
        assert!(matches!(
            e.update(at(1500), &stats(30, 4_000_000, 25, 1300), false),
            Verdict::Down(_)
        ));
        // Frames waiting too long while acknowledgements come late.
        assert!(matches!(
            e.update(at(2000), &stats(120, 2_000_000, 25, 1400), true),
            Verdict::Down(_)
        ));
        // One frame waiting long on a calm link (a packet sent again) is no reason.
        assert!(!matches!(
            e.update(at(2500), &stats(30, 2_000_000, 25, 1500), true),
            Verdict::Down(_)
        ));
    }

    #[test]
    fn the_bitrate_stays_within_its_bounds() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut e = Estimate::new(600_000, 500_000, 1_000_000);
        assert_eq!(
            e.update(at(0), &stats(900, 100_000, 0, 10), false),
            Verdict::Down(500_000)
        );
        assert_eq!(
            e.update(at(500), &stats(900, 100_000, 0, 20), false),
            Verdict::Hold
        );
        let mut e = Estimate::new(990_000, 500_000, 1_000_000);
        assert_eq!(
            e.update(at(0), &stats(25, 990_000, 0, 10), false),
            Verdict::Up(1_000_000)
        );
        e.set_ceiling(700_000);
        assert_eq!(e.bitrate(), 700_000);
    }
}
