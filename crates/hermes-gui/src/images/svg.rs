//! SVG pictures, drawn to pixels, and flipbook SVGs that move.

use super::*;

/// Whether an attachment is an SVG picture: it has no thumbnail, so its original is drawn.
pub fn is_svg(content_type: &str, filename: &str) -> bool {
    content_type == "image/svg+xml" || filename.to_ascii_lowercase().ends_with(".svg")
}

/// Whether `bytes` look like an SVG document rather than a bitmap.
pub(super) fn looks_like_svg(bytes: &[u8]) -> bool {
    let start = &bytes[..bytes.len().min(512)];
    let text = String::from_utf8_lossy(start);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    text.starts_with("<svg") || (text.starts_with("<?xml") && text.contains("<svg"))
}

/// Draws an SVG into a PNG whose long side is `side` pixels. Fonts come from the system.
pub fn svg_to_png(bytes: &[u8], side: f32) -> Result<Vec<u8>, String> {
    svg_pixmap(bytes, side, &svg_options())?
        .encode_png()
        .map_err(|e| e.to_string())
}

pub(super) fn svg_options() -> resvg::usvg::Options<'static> {
    let mut options = resvg::usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    options
}

/// An SVG drawn with its long side `side` pixels, as straight (not premultiplied) RGBA.
pub(super) fn svg_pixels(
    bytes: &[u8],
    side: f32,
    options: &resvg::usvg::Options,
) -> Result<image::RgbaImage, String> {
    let pixmap = svg_pixmap(bytes, side, options)?;
    let mut out = image::RgbaImage::new(pixmap.width(), pixmap.height());
    for (to, from) in out.pixels_mut().zip(pixmap.pixels()) {
        let c = from.demultiply();
        *to = image::Rgba([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    Ok(out)
}

pub(super) fn svg_pixmap(
    bytes: &[u8],
    side: f32,
    options: &resvg::usvg::Options,
) -> Result<resvg::tiny_skia::Pixmap, String> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(bytes, options).map_err(|e| format!("not an SVG: {e}"))?;
    let size = tree.size();
    let scale = side / size.width().max(size.height());
    let (w, h) = (
        ((size.width() * scale).round() as u32).max(1),
        ((size.height() * scale).round() as u32).max(1),
    );
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("the SVG has no size")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(pixmap)
}

/// An SVG animated by CSS keyframes that switch its parts (see [`svg_anim`]), drawn moment by
/// moment with its long side at most `side` and all frames within `budget`; `None` if it does not
/// move.
pub(super) fn svg_animation(
    bytes: &[u8],
    side: f32,
    budget: usize,
) -> Result<Option<Picture>, String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(None);
    };
    let svg_anim::Plan::Frames(moments) = svg_anim::plan(text) else {
        return Ok(None);
    };
    let options = svg_options();
    let first = svg_pixels(moments[0].0.as_bytes(), side, &options)?;
    // All frames within the budget: drawn smaller if need be.
    let per_frame = first.as_raw().len() * moments.len();
    let side = if per_frame > budget {
        let shrink = (budget as f64 / per_frame as f64).sqrt() as f32;
        (side * shrink).max(ANIMATION_MIN_SIDE as f32)
    } else {
        side
    };
    if moments.len() == 1 {
        let mut pixels = svg_pixels(moments[0].0.as_bytes(), side, &options)?;
        to_bgra(&mut pixels);
        return Ok(Some(Picture {
            still: Arc::new(RenderImage::new(vec![Frame::new(pixels)])),
            moving: None,
        }));
    }
    let mut frames = Vec::with_capacity(moments.len());
    for (text, ms) in &moments {
        let mut pixels = svg_pixels(text.as_bytes(), side, &options)?;
        to_bgra(&mut pixels);
        frames.push(Frame::from_parts(
            pixels,
            0,
            0,
            image::Delay::from_numer_denom_ms(*ms, 1),
        ));
    }
    Ok(Some(animated(frames)))
}

/// How large an SVG is drawn when shown: big enough for the full view.
pub(super) const SVG_SIDE: f32 = 2048.;
