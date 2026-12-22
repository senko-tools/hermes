//! Servers' own emoji: drawing them in text, on reactions and in the picker, and adding them.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Bounds, Context, Pixels, RenderImage, SharedString, TextLayout, Window, canvas,
    div, img, point, size,
};
use hermes_client_core::InstanceId;
use hermes_client_core::proto::api::{CreateEmojiRequest, EMOJI_MAX_BYTES};
use hermes_client_core::proto::id::Id;
use hermes_client_core::proto::markup;
use hermes_client_core::proto::models::AttachmentRef;

use crate::images::Img;
use crate::shell::Shell;
use crate::theme::{self, px};

/// Keeps an emoji's place in text, unseen: a square letter, so that lines may break beside it,
/// and a quarter of its width to spare. gpui can't put pictures into text.
pub const PLACE: &str = "口\u{2005}";
/// How large it is drawn, in text sizes.
const SIZE: f32 = 1.3;
/// How many pixels are decoded: enough for the picker and larger scales.
const PIXELS: u32 = 64;
/// What a still picture is made smaller to before it is sent.
const UPLOAD_PIXELS: u32 = 128;

/// An emoji in a text: at which byte its place starts, its name and its ID.
pub type Placed = (usize, String, Id);

enum Face {
    Picture(Arc<RenderImage>),
    /// Not here yet; the element asks for it.
    Loading(Option<AnyElement>),
    /// Removed, or it can't be read.
    Gone,
}

impl Shell {
    fn emoji_picture(&self, inst: &str, id: Id) -> Face {
        match self.images.avatars.get(&(inst.to_owned(), id)) {
            Some(Img::Ready(picture)) => Face::Picture(picture.shown(self.animating())),
            Some(Img::Failed) => Face::Gone,
            _ => {
                // By this name the original is fetched: a thumbnail would not move.
                let file = AttachmentRef {
                    id,
                    filename: "emoji.gif".into(),
                };
                Face::Loading(self.images.profile_marker(inst, &file, PIXELS))
            }
        }
    }

    /// Whether the emoji's picture is known to be gone: its name is written instead.
    pub fn emoji_gone(&self, inst: &str, id: Id) -> bool {
        matches!(
            self.images.avatars.get(&(inst.to_owned(), id)),
            Some(Img::Failed)
        )
    }

    /// An emoji by itself, `side` large: a server's own as its picture, any other as text.
    pub fn emoji_face(&self, inst: &str, emoji: &str, side: f32) -> AnyElement {
        let Some((name, id)) = markup::custom_emoji(emoji) else {
            return SharedString::from(emoji.to_owned()).into_any_element();
        };
        let space = div().relative().flex_shrink_0().size(px(side));
        match self.emoji_picture(inst, id) {
            Face::Picture(picture) => space
                .child(
                    img(picture)
                        .size_full()
                        .object_fit(gpui_kit::ObjectFit::Contain),
                )
                .into_any_element(),
            Face::Loading(marker) => space.children(marker).into_any_element(),
            Face::Gone => SharedString::from(format!(":{name}:")).into_any_element(),
        }
    }

    /// Draws the emoji of a text laid out as `layout` over their places. Goes after the text, in
    /// the same relative parent.
    pub fn emoji_overlay(
        &self,
        inst: &str,
        layout: TextLayout,
        emojis: Vec<Placed>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let mut pictures = Vec::new();
        for (at, _, id) in emojis {
            match self.emoji_picture(inst, id) {
                Face::Picture(picture) => pictures.push((at, picture)),
                Face::Loading(marker) => out.extend(marker),
                Face::Gone => {}
            }
        }
        if !pictures.is_empty() {
            let overlay = canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    for (at, picture) in &pictures {
                        paint(&layout, *at, picture, window);
                    }
                },
            );
            out.push(
                overlay
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .into_any_element(),
            );
        }
        out
    }

    /// Asks for pictures and adds each as an emoji of `space`, named after its file.
    pub fn add_emojis(&mut self, inst: InstanceId, space: Id, cx: &mut Context<Self>) {
        let taken: Vec<String> = {
            let store = self.core.store();
            let state = store.instance(&inst).and_then(|s| s.spaces.get(&space));
            state.map_or_else(Vec::new, |s| {
                s.emojis.iter().map(|e| e.name.clone()).collect()
            })
        };
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                let files = rfd::AsyncFileDialog::new()
                    .set_title("Choose pictures")
                    .add_filter("Images", &["png", "jpg", "jpeg", "webp", "gif", "apng"])
                    .pick_files()
                    .await
                    .unwrap_or_default();
                let (mut taken, mut added, mut failed) = (taken, 0, Vec::new());
                for file in files {
                    let name = free_name(&file.file_name(), &taken);
                    let add = async {
                        let bytes = tokio::fs::read(file.path())
                            .await
                            .map_err(|e| e.to_string())?;
                        let (name_as, kind, bytes) =
                            tokio::task::spawn_blocking(move || prepare(bytes))
                                .await
                                .map_err(|e| e.to_string())??;
                        let rest = core.rest(&inst).map_err(|e| e.to_string())?;
                        let picture = rest
                            .upload(name_as, kind, bytes)
                            .await
                            .map_err(|e| e.to_string())?;
                        let req = CreateEmojiRequest {
                            name: name.clone(),
                            picture_id: picture.id,
                        };
                        rest.create_emoji(space, &req)
                            .await
                            .map_err(|e| e.to_string())
                    };
                    match add.await {
                        Ok(_) => {
                            taken.push(name);
                            added += 1;
                        }
                        Err(err) => failed.push(format!("{}: {err}", file.file_name())),
                    }
                }
                (added, failed)
            },
            |this, (added, failed), _, cx| {
                if !failed.is_empty() {
                    this.error(format!("Could not add {}", failed.join("; ")), cx);
                } else if added > 0 {
                    let what = if added == 1 { "Emoji" } else { "Emojis" };
                    this.info(format!("{what} added"), cx);
                }
            },
        );
    }
}

/// Draws `picture` over the place at byte `at`.
fn paint(layout: &TextLayout, at: usize, picture: &Arc<RenderImage>, window: &mut Window) {
    // The place's end is on its own line even when the line breaks right before it.
    let (Some(start), Some(end)) = (
        layout.position_for_index(at),
        layout.position_for_index(at + PLACE.len()),
    ) else {
        return;
    };
    let text = theme::body_size();
    let width = if start.y == end.y && end.x > start.x {
        end.x - start.x
    } else {
        text * 1.25
    };
    let line = layout.line_height();
    let side = (text * SIZE).min(line);
    let pixels = picture.size(0);
    let (w, h) = (pixels.width.0.max(1) as f32, pixels.height.0.max(1) as f32);
    let fit = f32::from(side) / w.max(h);
    let drawn = size(gpui_kit::px(w * fit), gpui_kit::px(h * fit));
    let middle = point(end.x - width / 2., end.y + line / 2.);
    let bounds: Bounds<Pixels> = Bounds {
        origin: point(middle.x - drawn.width / 2., middle.y - drawn.height / 2.),
        size: drawn,
    };
    let _ = window.paint_image(
        bounds,
        bounds,
        Default::default(),
        picture.clone(),
        0,
        false,
    );
}

/// A name for the emoji in `file`, not one of `taken`.
fn free_name(file: &str, taken: &[String]) -> String {
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let mut name: String = stem
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c if c.is_ascii_alphanumeric() => c,
            _ => '_',
        })
        .take(markup::EMOJI_NAME_MAX)
        .collect();
    name = name.trim_matches('_').to_owned();
    if !markup::is_emoji_name(&name) {
        name = "emoji".into();
    }
    if !taken.contains(&name) {
        return name;
    }
    (2..)
        .map(|n| {
            let end = format!("_{n}");
            let keep = name.len().min(markup::EMOJI_NAME_MAX - end.len());
            format!("{}{end}", &name[..keep])
        })
        .find(|n| !taken.contains(n))
        .unwrap_or(name)
}

/// The picture as it is sent: an animation as it is, a still one as a small PNG.
fn prepare(bytes: Vec<u8>) -> Result<(&'static str, &'static str, Vec<u8>), String> {
    let moves = crate::images::animation_decoder(&bytes)?
        .is_some_and(|frames| frames.take(2).filter(Result::is_ok).count() > 1);
    if moves {
        if bytes.len() as u64 > EMOJI_MAX_BYTES {
            let max = EMOJI_MAX_BYTES / 1024;
            return Err(format!("an animated emoji may have at most {max} kB"));
        }
        return Ok(("emoji.gif", "image/gif", bytes));
    }
    let picture = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
    let picture = if picture.width().max(picture.height()) > UPLOAD_PIXELS {
        picture.resize(
            UPLOAD_PIXELS,
            UPLOAD_PIXELS,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        picture
    };
    let mut out = std::io::Cursor::new(Vec::new());
    picture
        .into_rgba8()
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(("emoji.png", "image/png", out.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_files_and_are_free() {
        let taken = vec!["fox".to_owned(), "fox_2".to_owned()];
        assert_eq!(free_name("Happy Fox!.PNG", &[]), "happy_fox");
        assert_eq!(free_name("fox.gif", &taken), "fox_3");
        assert_eq!(free_name("狐.png", &[]), "emoji");
        let long = free_name("a_name_much_longer_than_allowed.png", &[]);
        assert!(markup::is_emoji_name(&long), "{long}");
        let next = free_name("a_name_much_longer_than_allowed.png", &[long]);
        assert!(markup::is_emoji_name(&next), "{next}");
    }

    #[test]
    fn stills_are_made_small_and_animations_stay() {
        let mut big = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(900, 300)
            .write_to(&mut big, image::ImageFormat::Png)
            .unwrap();
        let (name, _, small) = prepare(big.into_inner()).unwrap();
        assert_eq!(name, "emoji.png");
        let small = image::load_from_memory(&small).unwrap();
        assert_eq!((small.width(), small.height()), (128, 43));
        let gif = crate::images::tests::gif(3, 40);
        let (name, _, same) = prepare(gif.clone()).unwrap();
        assert_eq!((name, same), ("emoji.gif", gif));
    }
}
