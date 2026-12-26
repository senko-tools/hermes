//! Avatars and attachment images, loaded from the server once and decoded off the UI thread.
//! Parts: `pictures` (what a decoded picture is), `decode`, `svg`, `cache`, `load`, `avatar`, and
//! `stream`/`svg_anim` for big and moving pictures.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, RenderImage, SharedString, Window, div, img};
use hermes_client_core::InstanceId;
use hermes_client_core::picture;
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::models::{Attachment, AttachmentRef};
use hermes_client_core::proto::models::{Status, User};
use image::Frame;

use crate::shell::Shell;
use crate::theme::{self, px};

/// The largest size an avatar is drawn at, in pixels on a 2x display.
pub(crate) const AVATAR_PIXELS: u32 = 192;
/// The same for a profile banner (300 by 120 on the card).
pub(crate) const BANNER_PIXELS: u32 = 640;

#[derive(Clone)]
pub enum Img {
    Loading,
    Ready(Picture),
    Failed,
}

impl Img {
    fn bytes(&self) -> usize {
        match self {
            Img::Ready(picture) => picture.bytes(),
            Img::Loading | Img::Failed => 0,
        }
    }
}

mod stream;
mod svg_anim;
pub use stream::advance_all as advance_streams;

mod avatar;
mod cache;
mod decode;
mod load;
mod pictures;
mod svg;
pub(crate) use avatar::*;
use cache::*;
pub use decode::*;
pub use pictures::*;
pub use svg::*;

thread_local! {
    /// The earliest moment a picture drawn in this frame changes (see [`wake_at`]).
    static WAKE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

type ImageKey = (InstanceId, Id);

#[derive(Default)]
struct DrawnMedia {
    pictures: HashMap<ImageKey, Attachment>,
    profiles: HashMap<ImageKey, (String, u32)>,
}

#[derive(Default)]
pub struct Images {
    pub thumbs: HashMap<(InstanceId, Id), Img>,
    /// When each thumbnail arrived: one that just did fades in, one shown again does not.
    pub thumb_arrived: HashMap<(InstanceId, Id), std::time::Instant>,
    pub avatars: HashMap<(InstanceId, Id), Img>,
    /// When each of them was last drawn, and when loading one failed.
    profile_used: RefCell<HashMap<(InstanceId, Id), std::time::Instant>>,
    profile_failed: HashMap<(InstanceId, Id), std::time::Instant>,
    profiles_trimmed: Option<std::time::Instant>,
    /// The thumbnails in the order they were asked for: the oldest go first.
    thumb_order: std::collections::VecDeque<(InstanceId, Id)>,
    /// Pictures no longer used, to be freed the next time the window draws.
    pub retired: Vec<Arc<RenderImage>>,
    /// The viewer's picture as last drawn, freed from the GPU once the viewer lets go of it.
    viewer_drawn: Option<Picture>,
    /// What the other windows that draw pictures still hold of what the main window freed: each
    /// window has its own GPU memory (`free_unused_in`).
    elsewhere: HashMap<gpui_kit::WindowId, Vec<Arc<RenderImage>>>,
    drawn: Rc<RefCell<DrawnMedia>>,
    visible: HashMap<ImageKey, Attachment>,
    originals: VecDeque<(ImageKey, Arc<Vec<u8>>)>,
    banner_saved: RefCell<Option<(ImageKey, std::time::Instant)>>,
    active: HashSet<ImageKey>,
    failed: HashSet<ImageKey>,
    /// Originals fetched ahead of a click once already: not fetched ahead again once evicted.
    warmed: HashSet<ImageKey>,
    accounts: HashMap<InstanceId, String>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A GIF of `frames` frames, `side` pixels square, each a different grey.
    pub fn gif(frames: u8, side: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            let frames = (0..frames).map(|n| {
                let pixels = image::RgbaImage::from_pixel(
                    side,
                    side,
                    image::Rgba([n.wrapping_mul(20), 0, 0, 255]),
                );
                Frame::from_parts(pixels, 0, 0, image::Delay::from_numer_denom_ms(50, 1))
            });
            encoder.encode_frames(frames).unwrap();
        }
        bytes
    }

    /// Avatars seen long ago go first; one on screen stays, and one that failed is asked for
    /// again after a while.
    #[test]
    fn avatars_have_a_budget() {
        let mut images = Images::default();
        let key = |n: u64| ("h".to_owned(), Id(n));
        for n in 0..4 {
            let picture = decode_preview(&gif(1, 64), Some(64)).unwrap();
            images.avatars.insert(key(n), Img::Ready(picture));
        }
        let one = images.avatars[&key(0)].bytes();
        assert_eq!(one, 64 * 64 * 4);
        for n in [1, 2, 3, 0] {
            assert!(images.profile("h", Id(n)).is_some());
        }
        let kept = std::time::Duration::from_secs(60);
        images.trim_profiles(one * 2, kept);
        assert_eq!(images.avatars.len(), 4, "all of them were just drawn");
        images.trim_profiles(one * 2, std::time::Duration::ZERO);
        assert!(images.avatars.contains_key(&key(3)) && images.avatars.contains_key(&key(0)));
        assert_eq!((images.avatars.len(), images.retired.len()), (2, 2));

        images.avatars.insert(key(9), Img::Failed);
        images.profile_failed.insert(key(9), Instant::now());
        assert!(images.has_profile(&key(9)));
        images.profile_failed.clear();
        assert!(!images.has_profile(&key(9)));
    }

    #[test]
    fn originals_keep_the_last_few() {
        let mut images = Images::default();
        for n in 0..8 {
            images
                .originals
                .push_back((("h".into(), Id(n)), Arc::new(vec![0; 10])));
        }
        let open = ("h".into(), Id(0));
        images.trim_originals(Some(&open), 60);
        assert!(images.original(&open).is_some(), "the open one stays");
        assert!(images.original(&("h".into(), Id(1))).is_none());
        assert!(images.original(&("h".into(), Id(7))).is_some());
        assert_eq!(images.originals.len(), 6);
    }

    #[test]
    fn svg_pictures_are_drawn() {
        let svg = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#e8a33d"/></svg>"##;
        assert!(looks_like_svg(svg));
        assert!(!looks_like_svg(b"\x89PNG\r\n"));
        assert!(is_svg("application/octet-stream", "Logo.SVG"));
        let picture = decode(svg, Some(200)).expect("an SVG is drawn");
        let size = picture.still.size(0);
        assert_eq!(
            (size.width.0, size.height.0),
            (200, 100),
            "drawn at the asked size"
        );
    }

    #[test]
    fn a_flipbook_svg_moves() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"><style>.f{visibility:hidden;animation:0.5s step-end infinite}@keyframes k0{0%{visibility:visible}50%{visibility:hidden}}.f0{animation-name:k0}@keyframes k1{0%{visibility:hidden}50%{visibility:visible}100%{visibility:hidden}}.f1{animation-name:k1}</style><rect class="f f0" width="2" height="2" fill="red"/><rect class="f f1" x="2" width="2" height="2" fill="blue"/></svg>"#;
        let picture = decode(svg, Some(4)).unwrap();
        let Some(Moving::Frames(frames)) = &picture.moving else {
            panic!("animated");
        };
        assert_eq!(frames.len(), 2);
        // BGRA: the red half shows first, then only the blue one.
        let first = frames.frame(0).as_bytes(0).unwrap();
        let second = frames.frame(1).as_bytes(0).unwrap();
        assert_eq!(&first[..4], &[0, 0, 255, 255]);
        assert_eq!(first[4 * 3 + 3], 0, "blue hidden");
        assert_eq!(second[3], 0, "red hidden");
        assert_eq!(&second[4 * 3..4 * 3 + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn an_animated_gif_keeps_its_frames_and_a_still_first_one() {
        let picture = decode(&gif(3, 16), None).unwrap();
        let Some(Moving::Frames(moving)) = &picture.moving else {
            panic!("all frames held");
        };
        assert_eq!(moving.len(), 3);
        assert_eq!(picture.still.frame_count(), 1);
        assert!(
            Arc::ptr_eq(&picture.still, moving.frame(0)),
            "the still is its first frame"
        );
    }

    #[test]
    fn a_held_animation_shows_the_frame_due_and_says_when_the_next_is() {
        let picture = decode(&gif(3, 4), None).unwrap();
        let Some(Moving::Frames(held)) = &picture.moving else {
            panic!("held");
        };
        // Three frames of 50 ms: 120 ms in is the third, the first again 30 ms later.
        let now = held.start + Duration::from_millis(120);
        let (n, next) = held.at(now);
        assert_eq!(n, 2);
        assert_eq!(next - now, Duration::from_millis(30));
        let (n, _) = held.at(held.start + Duration::from_millis(155));
        assert_eq!(n, 0, "and round again");
        let _ = take_wake();
        let shown = picture.shown(true);
        assert!(take_wake().is_some(), "drawing it asks for the next frame");
        assert!(held.frames.iter().any(|f| Arc::ptr_eq(f, &shown)));
        picture.shown(false);
        assert!(take_wake().is_none(), "a still one asks for nothing");
    }

    #[test]
    fn halving_averages_each_block() {
        let mut pixels = image::RgbaImage::new(5, 2);
        pixels.put_pixel(0, 0, image::Rgba([200, 0, 0, 255]));
        pixels.put_pixel(1, 1, image::Rgba([100, 40, 0, 255]));
        let half = halve(&pixels);
        assert_eq!(half.dimensions(), (2, 1));
        assert_eq!(half.get_pixel(0, 0).0, [75, 10, 0, 128]);
        let fitted = fit(image::RgbaImage::new(1920, 1080), 480);
        assert_eq!(fitted.dimensions(), (480, 270));
    }

    #[test]
    fn a_one_frame_gif_is_still() {
        assert!(decode(&gif(1, 16), None).unwrap().moving.is_none());
    }

    #[test]
    fn a_long_animation_is_made_smaller_to_fit_the_budget() {
        // 30 frames of 200 px: 4.8 MB at full size, against a 1 MB budget.
        let frames = frames_within(&gif(30, 200), None, 1 << 20)
            .unwrap()
            .unwrap();
        let total: usize = frames.iter().map(|f| f.buffer().as_raw().len()).sum();
        assert!(total <= 1 << 20, "{total}");
        assert_eq!(frames.len(), 30);
        assert!(
            frames
                .iter()
                .all(|f| f.buffer().width() == frames[0].buffer().width())
        );
    }

    #[test]
    fn the_first_frame_comes_alone_and_the_animation_after_it() {
        let moving = gif(3, 64);
        let first = decode_first_frame(&moving, 32).unwrap();
        assert!(first.moving.is_none());
        assert_eq!(first.still.size(0).width.0, 32);
        assert!(
            decode_animation_sized(&moving, ANIMATED_PREVIEW)
                .unwrap()
                .is_some()
        );
        assert!(
            decode_animation_sized(&gif(1, 64), ANIMATED_PREVIEW)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_big_animation_streams_at_full_size_and_a_small_one_is_held() {
        // 12 frames of 1200 px: 69 MB decoded, over the 24 MB of a preview.
        let big = Arc::new(gif(12, 1200));
        let picture = decode_streamed(big.clone(), None).unwrap();
        assert!(
            matches!(picture.moving, Some(Moving::Frames(_))),
            "fits 96 MB"
        );
        let picture = decode_streamed(big, Some(1000)).unwrap();
        assert!(matches!(picture.moving, Some(Moving::Stream(_))));
        assert_eq!(picture.still.size(0).width.0, 1000, "not made smaller");
        let small = decode_streamed(Arc::new(gif(3, 64)), Some(480)).unwrap();
        assert!(matches!(small.moving, Some(Moving::Frames(_))));
        let still = decode_streamed(Arc::new(gif(1, 64)), Some(480)).unwrap();
        assert!(still.moving.is_none());
    }

    /// Times decoding an animation from `HERMES_ANIM_SAMPLE` (run with `--ignored --nocapture`).
    #[test]
    #[ignore]
    fn time_an_animation() {
        let Ok(path) = std::env::var("HERMES_ANIM_SAMPLE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let start = std::time::Instant::now();
        let picture = decode_streamed(Arc::new(bytes.clone()), None).unwrap();
        let size = picture.still.size(0);
        let how = match &picture.moving {
            None => "still".to_owned(),
            Some(Moving::Frames(f)) => format!("{} frames held", f.len()),
            Some(Moving::Stream(_)) => "streamed".to_owned(),
        };
        eprintln!(
            "viewer: {}x{} {how} in {:?}",
            size.width.0,
            size.height.0,
            start.elapsed()
        );
        // HERMES_ANIM_OUT: the held frames as PNGs there, to look at.
        if let (Ok(out), Some(Moving::Frames(frames))) =
            (std::env::var("HERMES_ANIM_OUT"), &picture.moving)
        {
            for n in 0..frames.len() {
                let frame = frames.frame(n);
                let size = frame.size(0);
                let mut pixels = image::RgbaImage::from_raw(
                    size.width.0 as u32,
                    size.height.0 as u32,
                    frame.as_bytes(0).unwrap().to_vec(),
                )
                .unwrap();
                to_bgra(&mut pixels);
                pixels.save(format!("{out}/frame{n}.png")).unwrap();
            }
        }
        let start = std::time::Instant::now();
        let Ok(Some(frames)) = animation_decoder(&bytes) else {
            return;
        };
        let mut n = 0;
        for frame in frames {
            frame.unwrap();
            n += 1;
        }
        let total = start.elapsed();
        eprintln!("{n} frames in {total:?}: {:?} each", total / n.max(1));
    }

    #[test]
    fn gifs_and_webps_may_be_animated() {
        assert!(maybe_animated("image/gif", "a"));
        assert!(maybe_animated("application/octet-stream", "Party.GIF"));
        assert!(!maybe_animated("image/png", "a.png"));
    }
}
