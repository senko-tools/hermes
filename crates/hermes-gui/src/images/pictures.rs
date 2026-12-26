//! A decoded picture: still, held in memory frame by frame, or streamed.

use super::*;

/// How an animated picture moves.
#[derive(Clone)]
pub enum Moving {
    /// All its frames, decoded.
    Frames(Arc<Held>),
    /// Too big to hold decoded: played from its file a few frames ahead.
    Stream(Arc<stream::AnimStream>),
}

/// An animation with all its frames decoded, each its own image. It picks the frame due itself
/// instead of handing gpui one image of many frames: gpui would draw the whole window again on
/// every screen refresh for that, however slowly the animation moves (#60).
pub struct Held {
    pub(super) frames: Vec<Arc<RenderImage>>,
    /// When each frame ends, from the start of a loop.
    pub(super) ends: Vec<Duration>,
    pub(super) start: Instant,
}

impl Held {
    /// `frames` in BGRA, each with how long it shows.
    pub(super) fn new(frames: Vec<Frame>) -> Self {
        let mut ends = Vec::with_capacity(frames.len());
        let mut end = Duration::ZERO;
        let frames = frames
            .into_iter()
            .map(|f| {
                end += frame_delay(f.delay());
                ends.push(end);
                Arc::new(RenderImage::new(vec![Frame::new(f.into_buffer())]))
            })
            .collect();
        Held {
            frames,
            ends,
            start: Instant::now(),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    #[cfg(test)]
    pub fn frame(&self, n: usize) -> &Arc<RenderImage> {
        &self.frames[n]
    }

    /// The frame shown at `now`, and when the next one is due.
    pub(super) fn at(&self, now: Instant) -> (usize, Instant) {
        let total = self.ends.last().copied().unwrap_or_default();
        if total.is_zero() {
            return (0, now + Duration::from_secs(3600));
        }
        let into = now.duration_since(self.start);
        let t = Duration::from_nanos((into.as_nanos() % total.as_nanos()) as u64);
        let n = self
            .ends
            .partition_point(|end| *end <= t)
            .min(self.ends.len() - 1);
        (n, now + (self.ends[n] - t))
    }
}

/// How long a frame shows: like browsers, 10 ms or less counts as 100 ms.
pub(super) fn frame_delay(delay: image::Delay) -> Duration {
    let (numer, denom) = delay.numer_denom_ms();
    let ms = numer / denom.max(1);
    Duration::from_millis(if ms <= 10 { 100 } else { u64::from(ms) })
}

/// A picture being drawn changes at `at`: the window is drawn again then.
pub(crate) fn wake_at(at: Instant) {
    WAKE.with(|w| w.set(Some(w.get().map_or(at, |old| old.min(at)))));
}

/// When the pictures drawn since the last call change next, if any moves.
pub(crate) fn take_wake() -> Option<Instant> {
    WAKE.with(std::cell::Cell::take)
}

/// A decoded picture: its first frame, and how it moves when it is animated.
#[derive(Clone)]
pub struct Picture {
    pub still: Arc<RenderImage>,
    pub moving: Option<Moving>,
}

impl Picture {
    /// What to draw: the animation only while `animate` (the window has the focus).
    pub fn shown(&self, animate: bool) -> Arc<RenderImage> {
        match (&self.moving, animate) {
            (Some(Moving::Frames(held)), true) => {
                let (n, next) = held.at(Instant::now());
                wake_at(next);
                held.frames[n].clone()
            }
            (Some(Moving::Stream(stream)), true) => {
                stream.frame().unwrap_or_else(|| self.still.clone())
            }
            _ => self.still.clone(),
        }
    }

    /// The memory it takes.
    pub(super) fn bytes(&self) -> usize {
        let of = |image: &Arc<RenderImage>| -> usize {
            let frames = 0..image.frame_count();
            frames
                .filter_map(|n| image.as_bytes(n))
                .map(<[u8]>::len)
                .sum()
        };
        self.gpu_images().iter().map(of).sum()
    }

    /// Everything of it that may be on the GPU.
    pub(super) fn gpu_images(&self) -> Vec<Arc<RenderImage>> {
        let mut out = vec![self.still.clone()];
        match &self.moving {
            // The still is its first frame.
            Some(Moving::Frames(held)) => out.extend(held.frames.iter().skip(1).cloned()),
            Some(Moving::Stream(stream)) => out.extend(stream.current()),
            None => {}
        }
        out
    }
}
