//! Playing decoded media (a sound or video file in a chat), apart from calls: a thread that owns
//! an output device and keeps it fed from a queue that a decoder fills. The frames it has given
//! the device are the clock a video follows.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ringbuf::traits::{Observer as _, Producer as _};

use crate::devices;

/// How much the thread keeps in the device's ring: little, so pausing and seeking feel immediate.
const AHEAD_MS: u32 = 60;
/// How much a decoder may queue before it waits.
const QUEUE_SECONDS: usize = 2;

struct Shared {
    /// Interleaved stereo samples at [`MediaOutput::rate`].
    queue: Mutex<VecDeque<f32>>,
    paused: AtomicBool,
    stop: AtomicBool,
    /// The gain, as `f32` bits.
    gain: AtomicU32,
    /// Stereo frames the device has played (given to it, less what still waits in its ring).
    played: AtomicU64,
}

/// An output for one media file. Dropping it stops the sound.
pub struct MediaOutput {
    shared: Arc<Shared>,
    rate: u32,
    thread: Option<JoinHandle<()>>,
}

impl MediaOutput {
    /// Opens `device` (`None` or `"default"`: the system's). Starts paused.
    pub fn open(device: Option<&str>) -> Result<MediaOutput, String> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            paused: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            gain: AtomicU32::new(1.0f32.to_bits()),
            played: AtomicU64::new(0),
        });
        let (opened, rate) = mpsc::channel();
        let device = device.map(str::to_owned);
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("media-output".into())
            .spawn(move || feed(worker, device.as_deref(), &opened))
            .map_err(|e| e.to_string())?;
        let rate = rate
            .recv()
            .map_err(|_| "the media output stopped".to_owned())??;
        Ok(MediaOutput {
            shared,
            rate,
            thread: Some(thread),
        })
    }

    /// The device's sample rate: decoders produce stereo at this rate.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// A handle a decoder thread fills the queue through.
    pub fn sink(&self) -> MediaSink {
        MediaSink {
            shared: self.shared.clone(),
            rate: self.rate,
        }
    }

    /// Stereo frames waiting to be played.
    pub fn queued_frames(&self) -> u64 {
        let queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.len() as u64 / 2
    }

    /// Drops everything queued (a seek).
    pub fn clear(&self) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
    }

    /// The volume as a slider position (see [`crate::volume_gain`]).
    pub fn set_volume(&self, position: f32) {
        let gain = crate::volume_gain(position);
        self.shared.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// Stereo frames played since the output opened.
    pub fn played_frames(&self) -> u64 {
        self.shared.played.load(Ordering::Relaxed)
    }
}

/// Where a decoder puts its samples.
#[derive(Clone)]
pub struct MediaSink {
    shared: Arc<Shared>,
    rate: u32,
}

impl MediaSink {
    /// Queues interleaved stereo samples.
    pub fn push(&self, samples: &[f32]) {
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.extend(samples.iter().copied());
    }

    /// Whether the queue has room for more: a decoder waits while it has not.
    pub fn wants_more(&self) -> bool {
        let queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.len() < self.rate as usize * 2 * QUEUE_SECONDS
    }
}

impl Drop for MediaOutput {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The output thread: opens the device (cpal streams stay on the thread that made them) and
/// tops its ring up from the queue every few milliseconds. When the device goes (a headset is
/// unplugged) it goes on with the next best one from where it was.
fn feed(shared: Arc<Shared>, device: Option<&str>, opened: &mpsc::Sender<Result<u32, String>>) {
    let open = || {
        devices::find(device, false)
            .and_then(|d| devices::open_output(&d))
            .or_else(|_| devices::find(None, false).and_then(|d| devices::open_output(&d)))
    };
    let mut output = match open() {
        Ok(output) => {
            let _ = opened.send(Ok(output.stream.rate));
            Some(output)
        }
        Err(err) => {
            let _ = opened.send(Err(err));
            return;
        }
    };
    // What the decoder was told; another device may run at another rate.
    let rate = output.as_ref().map_or(0, |o| o.stream.rate);
    let mut resample = Resample::new(rate, rate);
    let mut given: u64 = 0;
    let mut tried = Instant::now();
    while !shared.stop.load(Ordering::Relaxed) {
        if (output.as_ref()).is_some_and(|o| o.stream.failed.load(Ordering::Relaxed)) {
            tracing::info!("media output: the device is gone, looking for another");
            // What it had not played yet counts as played: a few hundredths of a second.
            output = None;
        }
        let Some(out) = &mut output else {
            if tried.elapsed() >= REOPEN_EVERY {
                tried = Instant::now();
                output = open().ok();
                if let Some(out) = &output {
                    tracing::info!("media output: going on with {}", out.stream.name);
                    resample = Resample::new(rate, out.stream.rate);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        let ahead = (out.stream.rate * AHEAD_MS / 1000) as usize * 2;
        let in_ring = out.ring.occupied_len();
        if !shared.paused.load(Ordering::Relaxed) && in_ring < ahead {
            // Lowered while someone in the call speaks, when that is switched on.
            let gain = f32::from_bits(shared.gain.load(Ordering::Relaxed)) * crate::mixer::ducked();
            let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            for _ in 0..(ahead - in_ring) / 2 {
                let Some((frame, used)) = resample.next(&mut queue) else {
                    break;
                };
                for sample in frame {
                    let _ = out.ring.try_push(sample * gain);
                }
                given += used;
            }
        }
        let waiting = out.ring.occupied_len() as u64 / 2;
        let waiting = waiting * u64::from(rate) / u64::from(out.stream.rate.max(1));
        shared
            .played
            .store(given.saturating_sub(waiting), Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// How often another device is looked for once this one is gone.
const REOPEN_EVERY: Duration = Duration::from_millis(500);

/// Stereo frames at one rate from frames at another; the same ones where the rates are equal.
struct Resample {
    /// Frames of the queue per frame given out.
    step: f64,
    /// Where between `last` and `next` the coming frame is.
    at: f64,
    last: [f32; 2],
    next: Option<[f32; 2]>,
}

impl Resample {
    fn new(from: u32, to: u32) -> Resample {
        Resample {
            step: f64::from(from) / f64::from(to.max(1)),
            at: 0.0,
            last: [0.0; 2],
            next: None,
        }
    }

    /// The next frame and how many it took off the queue; `None` when that is empty.
    fn next(&mut self, queue: &mut VecDeque<f32>) -> Option<([f32; 2], u64)> {
        let mut pop = || {
            // Whole stereo frames only.
            (queue.len() >= 2)
                .then(|| [queue.pop_front(), queue.pop_front()].map(Option::unwrap_or_default))
        };
        if self.step == 1.0 {
            return Some((pop()?, 1));
        }
        let mut used = 0;
        let mut next = match self.next {
            Some(next) => next,
            None => {
                used += 1;
                pop()?
            }
        };
        while self.at >= 1.0 {
            // The queue ran dry in between: it goes on here once there is more.
            let Some(frame) = pop() else {
                self.next = Some(next);
                return None;
            };
            used += 1;
            self.last = std::mem::replace(&mut next, frame);
            self.at -= 1.0;
        }
        self.next = Some(next);
        let mix = |side: usize| self.last[side] + (next[side] - self.last[side]) * self.at as f32;
        let frame = [mix(0), mix(1)];
        self.at += self.step;
        Some((frame, used))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second of sound for a device at another rate is a second there, too, at the same pitch.
    #[test]
    fn another_devices_rate_keeps_the_length() {
        for (from, to) in [(48_000u32, 44_100u32), (44_100, 48_000), (48_000, 48_000)] {
            let ramp = |n: u32| n as f32 / from as f32;
            let mut queue: VecDeque<f32> = (0..from).flat_map(|n| [ramp(n), -ramp(n)]).collect();
            let mut resample = Resample::new(from, to);
            let (mut frames, mut used, mut last) = (0u32, 0, 0.0);
            while let Some((frame, took)) = resample.next(&mut queue) {
                assert!(frame[0] >= last && (frame[0] + frame[1]).abs() < 1e-6);
                last = frame[0];
                (frames, used) = (frames + 1, used + took);
            }
            assert!(frames.abs_diff(to) <= 2, "{from} to {to}: {frames}");
            assert!(
                used <= u64::from(from) && used + 2 >= u64::from(from),
                "{used}"
            );
        }
    }
}
