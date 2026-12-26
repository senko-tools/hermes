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

/// Avatars, icons, banners and emoji kept in memory. What was drawn lately stays past it.
const PROFILES_BYTES: usize = 96 << 20;
const PROFILE_KEPT: std::time::Duration = std::time::Duration::from_secs(60);
/// One that could not be loaded is tried again after this long.
const PROFILE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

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
        if self.has_profile(&key) {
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

    /// An avatar, icon, banner or emoji to draw now.
    pub fn profile(&self, inst: &str, id: Id) -> Option<&Img> {
        let key = (inst.to_owned(), id);
        let found = self.avatars.get(&key)?;
        self.profile_used
            .borrow_mut()
            .insert(key, std::time::Instant::now());
        Some(found)
    }

    /// Whether it is here or on its way; one that failed counts until it is tried again.
    pub(super) fn has_profile(&self, key: &ImageKey) -> bool {
        match self.avatars.get(key) {
            Some(Img::Failed) => {
                let at = self.profile_failed.get(key);
                at.is_some_and(|at| at.elapsed() < PROFILE_RETRY)
            }
            Some(_) => true,
            None => false,
        }
    }

    /// It could not be loaded, and is not due to be tried again.
    pub fn known_gone(&self, inst: &str, id: Id) -> bool {
        let key = (inst.to_owned(), id);
        matches!(self.avatars.get(&key), Some(Img::Failed)) && self.has_profile(&key)
    }

    /// Lets go of what was not drawn for longest, down to the budget.
    pub(super) fn trim_profiles(&mut self, budget: usize, kept: std::time::Duration) {
        let mut bytes: usize = self.avatars.values().map(Img::bytes).sum();
        if bytes <= budget {
            return;
        }
        let used = self.profile_used.take();
        let mut old: Vec<_> = (self.avatars.keys())
            .map(|key| (used.get(key).copied(), key.clone()))
            .filter(|(at, _)| at.is_none_or(|at| at.elapsed() >= kept))
            .collect();
        old.sort();
        for (_, key) in old {
            if bytes <= budget {
                break;
            }
            if matches!(self.avatars.get(&key), Some(Img::Ready(_)))
                && let Some(picture) = self.avatars.remove(&key)
            {
                bytes -= picture.bytes();
                self.retire(picture);
            }
        }
        let here = &self.avatars;
        let used = used.into_iter().filter(|(k, _)| here.contains_key(k));
        self.profile_used.replace(used.collect());
    }

    pub(super) fn trim_profiles_now(&mut self) {
        // Adding them up is work, and little changes from one frame to the next.
        let now = std::time::Instant::now();
        if (self.profiles_trimmed).is_none_or(|at| now - at >= std::time::Duration::from_secs(5)) {
            self.profiles_trimmed = Some(now);
            self.trim_profiles(PROFILES_BYTES, PROFILE_KEPT);
        }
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
