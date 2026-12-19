//! What is kept: thumbnails, originals and what was drawn, and what is let go.

use super::*;

/// Originals kept in memory; ones on screen or open stay even past it.
pub(super) const ORIGINALS_BYTES: usize = 192 << 20;

/// Larger originals are only downloaded when opened.
pub(super) const WARM_MAX_BYTES: u64 = 16 << 20;

pub(super) fn original_preview(a: &Attachment) -> bool {
    maybe_animated(&a.content_type, &a.filename)
        || is_svg(&a.content_type, &a.filename)
        || a.sealed
            .as_ref()
            .map_or(!a.has_thumb, |s| s.thumb.is_none())
}

pub(super) fn when_visible(work: impl FnOnce() + 'static) -> AnyElement {
    gpui_kit::canvas(
        move |bounds, window, _| {
            if bounds.intersects(&window.content_mask().bounds) {
                work();
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Thumbnails kept in memory.
pub(super) const MAX_THUMBNAILS: usize = 400;

impl Images {
    pub fn account(&self, host: &str) -> Option<String> {
        self.accounts.get(host).cloned()
    }

    pub fn track_banner(&self, key: ImageKey, started: std::time::Instant) {
        self.banner_saved.replace(Some((key, started)));
    }

    pub(super) fn original(&self, key: &ImageKey) -> Option<Arc<Vec<u8>>> {
        self.originals
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, b)| b.clone())
    }

    pub(super) fn originals_bytes(&self) -> usize {
        self.originals.iter().map(|(_, b)| b.len()).sum()
    }

    pub(super) fn trim_originals(&mut self, viewer: Option<&ImageKey>, budget: usize) {
        let mut bytes = self.originals_bytes();
        while bytes > budget {
            let Some(i) = self
                .originals
                .iter()
                .position(|(k, _)| !self.visible.contains_key(k) && Some(k) != viewer)
            else {
                break;
            };
            bytes -= self.originals.remove(i).unwrap().1.len();
        }
    }

    pub fn attachment_marker(&self, inst: &str, attachment: &Attachment) -> AnyElement {
        let drawn = self.drawn.clone();
        let key = (inst.to_owned(), attachment.id);
        let attachment = attachment.clone();
        when_visible(move || {
            drawn.borrow_mut().pictures.insert(key, attachment);
        })
    }

    pub fn profile_marker(&self, inst: &str, file: &AttachmentRef, max: u32) -> Option<AnyElement> {
        let key = (inst.to_owned(), file.id);
        if self.avatars.contains_key(&key) {
            return None;
        }
        let drawn = self.drawn.clone();
        let filename = file.filename.clone();
        Some(when_visible(move || {
            let mut drawn = drawn.borrow_mut();
            let entry = drawn.profiles.entry(key).or_insert((filename, max));
            entry.1 = entry.1.max(max);
        }))
    }

    /// At the start of each draw: frees the GPU copies of pictures nothing draws any more
    /// (dropped or replaced ones, and the full-size picture of a closed viewer; gpui keeps every
    /// drawn image until told).
    pub fn free_unused(&mut self, viewer: Option<&Img>, window: &mut Window) {
        let mut freed: Vec<Arc<RenderImage>> = std::mem::take(&mut self.retired);
        let shown = match viewer {
            Some(Img::Ready(picture)) => Some(picture),
            _ => None,
        };
        if let Some(old) = self.viewer_drawn.take() {
            let keep = shown.map(Picture::gpu_images).unwrap_or_default();
            for image in old.gpu_images() {
                if !keep.iter().any(|k| Arc::ptr_eq(k, &image)) {
                    freed.push(image);
                }
            }
        }
        self.viewer_drawn = shown.cloned();
        for list in self.elsewhere.values_mut() {
            list.extend(freed.iter().cloned());
        }
        for image in freed {
            let _ = window.drop_image(image);
        }
    }

    /// Another window draws pictures from now on: what the main window frees, it frees too.
    pub fn add_window(&mut self, id: gpui_kit::WindowId) {
        self.elsewhere.entry(id).or_default();
    }

    /// That window closed, and its GPU memory with it.
    pub fn forget_window(&mut self, id: gpui_kit::WindowId) {
        self.elsewhere.remove(&id);
    }

    /// In another window's frame: frees there what the main window freed.
    pub fn free_unused_in(&mut self, window: &mut Window) {
        let id = window.window_handle().window_id();
        if let Some(list) = self.elsewhere.get_mut(&id) {
            for image in list.drain(..) {
                let _ = window.drop_image(image);
            }
        }
    }

    pub(super) fn retire(&mut self, picture: Img) {
        if let Img::Ready(picture) = picture {
            self.retired.extend(picture.gpu_images());
        }
    }

    /// Puts a picture made here in place of a thumbnail (a video's sharper poster, #76); it
    /// fades in as one that just arrived.
    pub fn put_thumbnail(&mut self, key: ImageKey, picture: Picture) {
        match self.thumbs.remove(&key) {
            Some(old) => self.retire(old),
            None => {
                self.evict_thumbnails();
                self.thumb_order.push_back(key.clone());
            }
        }
        self.thumb_arrived
            .insert(key.clone(), std::time::Instant::now());
        self.thumbs.insert(key, Img::Ready(picture));
    }

    /// Makes room for one more thumbnail.
    pub(super) fn evict_thumbnails(&mut self) {
        while self.thumb_order.len() >= MAX_THUMBNAILS {
            let Some(oldest) = self.thumb_order.pop_front() else {
                break;
            };
            self.thumb_arrived.remove(&oldest);
            if let Some(picture) = self.thumbs.remove(&oldest) {
                self.retire(picture);
            }
        }
    }
}
