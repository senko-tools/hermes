//! Echo cancellation (WebRTC's AEC3, ported to Rust): takes what the speakers played out of what
//! the microphone hears, so people on speakers or a laptop's own microphone don't send the call
//! back to it. It runs before noise suppression.
//!
//! What was played reaches the canceller through one queue for the process: playback adds each
//! mixed frame while cancellation is on, capture takes them as it goes. There is one call at a
//! time, and both run on the engine's thread.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use aec3::nodes::audio::AudioFormat;
use aec3::pipelines::linear::{self, LinearPipeline};

use crate::{FRAME, SAMPLE_RATE};

/// 10 ms at 48 kHz: what the canceller takes at a time.
const HALF: usize = FRAME / 2;
/// Played sound kept for the canceller at most (anything older is of no use to it).
const MAX_QUEUED: usize = FRAME * 25;
/// Where the canceller starts guessing how late the microphone hears the speakers.
const INITIAL_DELAY_MS: i32 = 60;

/// Whether playback keeps what it plays for the canceller.
static ON: AtomicBool = AtomicBool::new(false);
static PLAYED: Mutex<Played> = Mutex::new(Played::new());

/// How many of the canceller's 10 ms are looked at before the queue is judged.
const WINDOW: u32 = 100;

/// What was played and not yet taken.
///
/// Speakers and microphone have clocks of their own. Where the speakers' is the faster one, more
/// and more waits here, and the canceller would hear about a sound long after the microphone did:
/// after half an hour it cancelled nothing any more. What always stays behind is let go, a sample
/// at a time so that the canceller can follow.
struct Played {
    queue: VecDeque<f32>,
    /// The least that waited in this window, and how much of the window has gone by.
    least: usize,
    seen: u32,
}

impl Played {
    const fn new() -> Played {
        Played {
            queue: VecDeque::new(),
            least: usize::MAX,
            seen: 0,
        }
    }

    fn add(&mut self, frame: &[f32]) {
        self.queue.extend(frame.iter().copied());
        let extra = self.queue.len().saturating_sub(MAX_QUEUED);
        self.queue.drain(..extra);
    }

    fn take(&mut self, out: &mut [f32; HALF]) {
        for sample in out.iter_mut() {
            *sample = self.queue.pop_front().unwrap_or(0.0);
        }
        self.least = self.least.min(self.queue.len());
        self.seen += 1;
        if self.seen < WINDOW {
            return;
        }
        let extra = self.least.saturating_sub(HALF);
        // A long hiccup of the microphone: at once, the canceller has to start over anyway.
        let gone = if extra > FRAME * 2 {
            extra
        } else {
            extra.div_ceil(16)
        };
        self.queue.drain(..gone);
        (self.least, self.seen) = (usize::MAX, 0);
    }
}

/// Tests run in parallel, and playback tests mix frames too: only the thread that made the
/// canceller feeds it, so they cannot slip into the echo test's queue.
#[cfg(test)]
static OWNER: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);

/// Playback: one mixed mono frame, as it goes to the speakers.
pub fn played(frame: &[f32]) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(test)]
    if *OWNER.lock().expect("owner") != Some(std::thread::current().id()) {
        return;
    }
    PLAYED.lock().expect("played sound").add(frame);
}

/// Takes 10 ms of what was played, or silence when nothing was.
fn take_played(out: &mut [f32; HALF]) {
    PLAYED.lock().expect("played sound").take(out);
}

pub struct EchoCanceller {
    pipeline: LinearPipeline,
    reference: [f32; HALF],
    out: [f32; HALF],
}

impl EchoCanceller {
    /// `None` if the canceller can't be built (it then simply stays off).
    pub fn new() -> Option<Self> {
        let format = AudioFormat::ten_ms(SAMPLE_RATE, 1);
        // Only the canceller: noise suppression and gain have their own steps here.
        let pipeline = linear::builder(format, format)
            .enable_noise_suppression(false)
            .enable_gain_controller2(false)
            .enable_post_filter(false)
            .initial_delay_ms(INITIAL_DELAY_MS)
            .build()
            .inspect_err(|err| tracing::warn!("echo cancellation unavailable: {err}"))
            .ok()?;
        ON.store(true, Ordering::Relaxed);
        *PLAYED.lock().expect("played sound") = Played::new();
        #[cfg(test)]
        {
            *OWNER.lock().expect("owner") = Some(std::thread::current().id());
        }
        Some(EchoCanceller {
            pipeline,
            reference: [0.0; HALF],
            out: [0.0; HALF],
        })
    }

    /// Cancels the echo in one 20 ms microphone frame, in place.
    pub fn process(&mut self, frame: &mut [f32; FRAME]) {
        for half in frame.as_chunks_mut::<HALF>().0 {
            take_played(&mut self.reference);
            if self.pipeline.handle_render_frame(&self.reference).is_err() {
                continue;
            }
            if let Ok(true) = self.pipeline.process_capture_frame(half, &mut self.out) {
                half.copy_from_slice(&self.out);
            }
        }
    }
}

impl Drop for EchoCanceller {
    fn drop(&mut self) {
        ON.store(false, Ordering::Relaxed);
        *PLAYED.lock().expect("played sound") = Played::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An hour's call on speakers whose clock is 0.02 % faster than the microphone's: what was
    /// played stays close to what is heard.
    #[test]
    fn different_clocks_do_not_pile_up() {
        let mut played = Played::new();
        let mut out = [0.0; HALF];
        let (mut owed, mut most) = (0.0, 0);
        for half in 0..360_000u32 {
            owed += HALF as f64 * 1.0002;
            while owed >= FRAME as f64 {
                played.add(&[0.1; FRAME]);
                owed -= FRAME as f64;
            }
            played.take(&mut out);
            if half > 1000 {
                most = most.max(played.queue.len());
            }
        }
        assert!(most < FRAME * 2, "{most} samples behind");
    }

    /// A tone played and heard back by the microphone a little later and quieter is mostly gone
    /// once the canceller has settled.
    #[test]
    fn an_echo_goes_away() {
        let mut aec = EchoCanceller::new().expect("canceller");
        // Noise-like, as speech is to the filter: a hash of the sample index.
        let tone = |n: usize| {
            let x = (n as u64)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .rotate_left(17);
            ((x >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.4
        };
        let delay = 48 * 40; // 40 ms
        let (mut before, mut after) = (0.0f32, 0.0f32);
        for i in 0..600 {
            let start = i * FRAME;
            let speaker: Vec<f32> = (start..start + FRAME).map(tone).collect();
            played(&speaker);
            let mut mic = [0.0; FRAME];
            for (k, s) in mic.iter_mut().enumerate() {
                let n = start + k;
                *s = if n >= delay {
                    tone(n - delay) * 0.5
                } else {
                    0.0
                };
            }
            let energy = |f: &[f32]| f.iter().map(|s| s * s).sum::<f32>();
            let heard = energy(&mic);
            aec.process(&mut mic);
            if i >= 500 {
                before += heard;
                after += energy(&mic);
            }
        }
        assert!(after < before * 0.1, "left {after} of {before}");
    }
}
