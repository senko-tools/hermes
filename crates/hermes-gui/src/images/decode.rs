//! Turning bytes into pictures off the UI thread, within a memory budget.

use super::*;

/// How many bytes of decoded frames one animation may hold; a longer one is made smaller.
pub(super) const ANIMATION_BUDGET: usize = 96 << 20;

/// The same for one in the chat, an avatar, icon or banner: many of these stay loaded at once.
pub(super) const PREVIEW_ANIMATION_BUDGET: usize = 24 << 20;

/// The long side an animated picture in the chat is decoded at (it is shown at most 400 wide).
pub(super) const ANIMATED_PREVIEW: u32 = 480;

/// Below this many pixels on its long side an animation stays still instead.
pub(super) const ANIMATION_MIN_SIDE: u32 = 48;

/// Whether an attachment may be animated: its original is loaded instead of the still thumbnail.
pub fn maybe_animated(content_type: &str, filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    matches!(content_type, "image/gif" | "image/webp" | "image/apng")
        || [".gif", ".webp", ".apng"]
            .iter()
            .any(|e| lower.ends_with(e))
}

/// Decodes image bytes for drawing. gpui wants BGRA.
/// The size encrypted pictures are made into previews at, here on the device.
pub(super) const SEALED_PREVIEW: u32 = 800;

pub fn decode(bytes: &[u8], max: Option<u32>) -> Result<Picture, String> {
    decode_within(bytes, max, ANIMATION_BUDGET)
}

/// [`decode`] for a picture that stays loaded: an animation gets a smaller budget.
pub(crate) fn decode_preview(bytes: &[u8], max: Option<u32>) -> Result<Picture, String> {
    decode_within(bytes, max, PREVIEW_ANIMATION_BUDGET)
}

/// [`decode`] for the viewer (`max` `None`) or a chat preview: an animation too big to hold
/// decoded at `max` is played from `bytes` instead of being made smaller.
pub(crate) fn decode_streamed(bytes: Arc<Vec<u8>>, max: Option<u32>) -> Result<Picture, String> {
    let budget = if max.is_none() {
        ANIMATION_BUDGET
    } else {
        PREVIEW_ANIMATION_BUDGET
    };
    if looks_like_svg(&bytes) {
        return decode_within(&bytes, max, budget);
    }
    // A WebP says its size and frame count up front: one too big is not decoded twice.
    let too_big = crate::webp_anim::size_and_count(&bytes).is_some_and(|((w, h), n)| {
        let (w, h) = fitted((w, h), max);
        w as usize * h as usize * 4 * n > budget
    });
    if !too_big {
        match frames_fitting(&bytes, max, budget, false) {
            Ok(Fit::Frames(frames)) => return Ok(animated(frames)),
            Ok(Fit::TooBig) => {}
            Ok(Fit::Still) => return decode_still(&bytes, max),
            Err(err) => {
                tracing::debug!("not animated: {err}");
                return decode_still(&bytes, max);
            }
        }
    }
    let (mut pixels, _) = BgraFrames::new(&bytes)?
        .and_then(|mut frames| frames.next_frame())
        .ok_or("no frames")??;
    if let Some(max) = max {
        pixels = fit(pixels, max);
    }
    Ok(Picture {
        still: Arc::new(RenderImage::new(vec![Frame::new(pixels)])),
        moving: Some(Moving::Stream(stream::AnimStream::new(bytes, max))),
    })
}

/// The size `size` is made to fit `max` at, as [`fit`] makes it.
pub(super) fn fitted((w, h): (u32, u32), max: Option<u32>) -> (u32, u32) {
    match max {
        Some(side) if w > side || h > side => {
            let scale = f64::from(side) / f64::from(w.max(h));
            (
                ((f64::from(w) * scale).round() as u32).max(1),
                ((f64::from(h) * scale).round() as u32).max(1),
            )
        }
        _ => (w, h),
    }
}

/// A picture of `frames` (BGRA), all decoded.
pub(super) fn animated(frames: Vec<Frame>) -> Picture {
    let held = Held::new(frames);
    Picture {
        still: held.frames[0].clone(),
        moving: Some(Moving::Frames(Arc::new(held))),
    }
}

pub(super) fn decode_within(
    bytes: &[u8],
    max: Option<u32>,
    budget: usize,
) -> Result<Picture, String> {
    // An SVG is drawn first (#5), then read like any picture.
    if looks_like_svg(bytes) {
        let side = max.map_or(SVG_SIDE, |m| m as f32);
        if let Some(picture) = svg_animation(bytes, side, budget)? {
            return Ok(picture);
        }
        let png = svg_to_png(bytes, side)?;
        return decode_within(&png, max, budget);
    }
    let moving = match frames_within(bytes, max, budget) {
        Ok(Some(frames)) => Some(frames),
        Ok(None) => None,
        Err(err) => {
            tracing::debug!("not animated: {err}");
            None
        }
    };
    if let Some(frames) = moving {
        return Ok(animated(frames));
    }
    decode_still(bytes, max)
}

/// A picture as one still frame, at most `max` on a side.
pub(super) fn decode_still(bytes: &[u8], max: Option<u32>) -> Result<Picture, String> {
    let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let mut pixels = image.to_rgba8();
    if let Some(max) = max {
        pixels = picture::fit(pixels, max, image::imageops::FilterType::Lanczos3);
    }
    to_bgra(&mut pixels);
    Ok(Picture {
        still: Arc::new(RenderImage::new(vec![Frame::new(pixels)])),
        moving: None,
    })
}

/// The picture in a file, small enough for a chip in the message box.
pub fn small_picture(path: &std::path::Path) -> Option<Arc<RenderImage>> {
    const SIDE: u32 = 96;
    let source = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .inspect_err(|err| tracing::debug!("no preview of an upload: {err}"))
        .ok()?;
    Some(first_frame_pixels(&source.into_rgba8(), SIDE).still)
}

/// Only a picture's first frame, at most `max` pixels on a side, decoded and shrunk quickly: what
/// is shown right after picking a file. See [`decode_animation`] for the rest of it.
#[cfg(test)]
pub fn decode_first_frame(bytes: &[u8], max: u32) -> Result<Picture, String> {
    let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    Ok(first_frame_pixels(&image.into_rgba8(), max))
}

pub fn first_frame_pixels(source: &image::RgbaImage, max: u32) -> Picture {
    let mut pixels = if source.width() > max || source.height() > max {
        picture::thumbnail(source, max, max)
    } else {
        source.clone()
    };
    to_bgra(&mut pixels);
    Picture {
        still: Arc::new(RenderImage::new(vec![Frame::new(pixels)])),
        moving: None,
    }
}

/// All frames of an animated picture at most `side` pixels on a side, for a picture looked at
/// closely for a while (the crop view): the larger budget of the viewer.
pub fn decode_animation_sized(bytes: &[u8], side: u32) -> Result<Option<Moving>, String> {
    let frames = frames_within(bytes, Some(side), ANIMATION_BUDGET)?;
    Ok(frames.map(|frames| Moving::Frames(Arc::new(Held::new(frames)))))
}

/// gpui wants BGRA.
pub(super) fn to_bgra(pixels: &mut image::RgbaImage) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

/// The frames of a GIF, an animated WebP or an APNG, undecoded until asked for; `None` for any
/// other picture. A GIF of one frame counts too.
pub fn animation_decoder(bytes: &[u8]) -> Result<Option<image::Frames<'_>>, String> {
    use image::AnimationDecoder as _;
    use std::io::Cursor;
    let err = |e: image::ImageError| e.to_string();
    Ok(Some(match image::guess_format(bytes).map_err(err)? {
        image::ImageFormat::Gif => image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
            .map_err(err)?
            .into_frames(),
        // Put together here: `image-webp` leaves disposed frames behind (see `webp_anim`).
        image::ImageFormat::WebP => match crate::webp_anim::frames(bytes) {
            Some(frames) => frames,
            None => return Ok(None),
        },
        image::ImageFormat::Png => {
            let decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes)).map_err(err)?;
            if !decoder.is_apng().map_err(err)? {
                return Ok(None);
            }
            decoder.apng().map_err(err)?.into_frames()
        }
        _ => return Ok(None),
    }))
}

/// The frames of an animation in BGRA (what gpui draws), decoded as they are asked for.
pub(crate) enum BgraFrames<'a> {
    /// libwebp writes BGRA itself.
    WebP(crate::webp_anim::Decoder<'a>),
    Other(image::Frames<'a>),
}

impl<'a> BgraFrames<'a> {
    /// `None` for a picture that is not a GIF, an animated WebP or an APNG.
    pub fn new(bytes: &'a [u8]) -> Result<Option<Self>, String> {
        if let Some(decoder) = crate::webp_anim::Decoder::new(bytes, true) {
            return Ok(Some(BgraFrames::WebP(decoder)));
        }
        Ok(animation_decoder(bytes)?.map(BgraFrames::Other))
    }

    /// The next frame and how long it shows; `None` after the last one.
    pub fn next_frame(&mut self) -> Option<Result<(image::RgbaImage, image::Delay), String>> {
        match self {
            BgraFrames::WebP(decoder) => decoder.next_frame(),
            BgraFrames::Other(frames) => {
                Some(frames.next()?.map_err(|e| e.to_string()).map(|frame| {
                    let delay = frame.delay();
                    let mut pixels = frame.into_buffer();
                    to_bgra(&mut pixels);
                    (pixels, delay)
                }))
            }
        }
    }
}

/// The frames of an animated GIF, WebP or PNG, at most `max` pixels on a side and within
/// `budget` bytes, in BGRA. `None`: one frame only, or too long to keep moving.
pub(super) fn frames_within(
    bytes: &[u8],
    max: Option<u32>,
    budget: usize,
) -> Result<Option<Vec<Frame>>, String> {
    Ok(match frames_fitting(bytes, max, budget, true)? {
        Fit::Frames(frames) => Some(frames),
        Fit::Still | Fit::TooBig => None,
    })
}

pub(super) enum Fit {
    /// Not animated.
    Still,
    Frames(Vec<Frame>),
    /// Its frames do not fit the budget (at the asked size, or at any when shrinking).
    TooBig,
}

/// [`frames_within`]; without `shrink`, an animation over the budget is [`Fit::TooBig`] instead
/// of made smaller.
pub(super) fn frames_fitting(
    bytes: &[u8],
    max: Option<u32>,
    budget: usize,
    shrink: bool,
) -> Result<Fit, String> {
    let Some(mut frames) = BgraFrames::new(bytes)? else {
        return Ok(Fit::Still);
    };
    let mut side = max.unwrap_or(u32::MAX);
    let mut out: Vec<Frame> = Vec::new();
    let mut bytes_used = 0usize;
    while let Some(frame) = frames.next_frame() {
        let (pixels, delay) = frame?;
        let mut pixels = fit(pixels, side);
        bytes_used += pixels.as_raw().len();
        if bytes_used > budget && !shrink {
            return Ok(Fit::TooBig);
        }
        // Over the budget: everything so far and everything after at half the size.
        while bytes_used > budget {
            side = pixels.width().max(pixels.height()) / 2;
            if side < ANIMATION_MIN_SIDE {
                return Ok(Fit::TooBig);
            }
            for f in &mut out {
                let smaller = fit(f.buffer().clone(), side);
                *f = Frame::from_parts(smaller, 0, 0, f.delay());
            }
            pixels = fit(pixels, side);
            bytes_used = out.iter().map(|f| f.buffer().as_raw().len()).sum::<usize>()
                + pixels.as_raw().len();
        }
        out.push(Frame::from_parts(pixels, 0, 0, delay));
    }
    Ok(if out.len() > 1 {
        Fit::Frames(out)
    } else {
        Fit::Still
    })
}

/// `pixels` made to fit `side` on its long side, keeping its shape. While it is still at least
/// twice too big it is halved by averaging each 2×2 block, which looks the same as the filter
/// over that span and costs a fraction of it (a streamed full-HD frame for the chat: #60).
pub(super) fn fit(mut pixels: image::RgbaImage, side: u32) -> image::RgbaImage {
    while pixels.width().max(pixels.height()) >= side.saturating_mul(2)
        && pixels.width() >= 2
        && pixels.height() >= 2
    {
        pixels = halve(&pixels);
    }
    picture::fit(pixels, side, image::imageops::FilterType::Triangle)
}

/// `pixels` at half the size, each pixel the average of a 2×2 block (an odd last row or column
/// is left out).
pub(super) fn halve(pixels: &image::RgbaImage) -> image::RgbaImage {
    let (w, h) = (pixels.width() / 2, pixels.height() / 2);
    let stride = pixels.width() as usize * 4;
    let source = pixels.as_raw();
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h as usize {
        let top = &source[2 * y * stride..][..stride];
        let bottom = &source[(2 * y + 1) * stride..][..stride];
        for x in 0..w as usize {
            let i = x * 8;
            for c in 0..4 {
                let sum = u16::from(top[i + c])
                    + u16::from(top[i + 4 + c])
                    + u16::from(bottom[i + c])
                    + u16::from(bottom[i + 4 + c]);
                out.push(((sum + 2) / 4) as u8);
            }
        }
    }
    image::RgbaImage::from_raw(w, h, out).expect("the size matches")
}
