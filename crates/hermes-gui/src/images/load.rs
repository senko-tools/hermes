//! Loading pictures from the servers: avatars, banners, icons, thumbnails and originals.

use super::*;

impl Shell {
    /// Resolve this frame's clipped attachment and profile elements after layout.
    pub fn prepare_media_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = self.core.connected_accounts();
        for (host, old) in &std::mem::take(&mut self.images.accounts) {
            if accounts.get(host) == Some(old) {
                continue;
            }
            let images = &mut self.images;
            images.originals.retain(|(k, _)| &k.0 != host);
            images.active.retain(|k| &k.0 != host);
            images.failed.retain(|k| &k.0 != host);
            images.warmed.retain(|k| &k.0 != host);
            images.profile_failed.retain(|k, _| &k.0 != host);
            images.thumb_order.retain(|k| &k.0 != host);
            images.thumb_arrived.retain(|k, _| &k.0 != host);
            let stale: Vec<_> = images
                .thumbs
                .extract_if(|k, _| &k.0 == host)
                .chain(images.avatars.extract_if(|k, _| &k.0 == host))
                .map(|(_, p)| p)
                .collect();
            for img in stale {
                images.retire(img);
            }
            if self.viewer.as_ref().is_some_and(|v| &v.inst == host) {
                self.viewer = None;
            }
        }
        self.images.accounts = accounts;
        self.images.drawn.replace(DrawnMedia::default());
        let shell = cx.entity().downgrade();
        window.defer(cx, move |_, cx| {
            let _ = shell.update(cx, |this, cx| this.load_drawn_media(cx));
        });
    }

    pub(super) fn load_drawn_media(&mut self, cx: &mut Context<Self>) {
        let drawn = self.images.drawn.take();
        self.images.visible = drawn.pictures;
        self.images
            .failed
            .retain(|k| self.images.visible.contains_key(k));
        let viewer = self
            .viewer
            .as_ref()
            .map(|v| (v.inst.clone(), v.attachment.id));
        self.images.trim_originals(viewer.as_ref(), ORIGINALS_BYTES);
        self.images.trim_profiles_now();
        let pictures: Vec<_> = self
            .images
            .visible
            .iter()
            .map(|(k, a)| (k.0.clone(), a.clone()))
            .collect();
        for (host, attachment) in &pictures {
            if !original_preview(attachment) {
                self.load_thumbnail(host, attachment, cx);
            }
        }
        self.start_video_fills(cx);
        // Originals that are themselves needed to draw a preview go first; the rest are fetched
        // ahead of a click once each, within the memory budget.
        for need_preview in [true, false] {
            for (host, a) in &pictures {
                let key = (host.clone(), a.id);
                let images = &self.images;
                if images.failed.contains(&key) || images.active.contains(&key) {
                    continue;
                }
                let preview = original_preview(a) && !images.thumbs.contains_key(&key);
                if need_preview != preview {
                    continue;
                }
                if !preview
                    && (images.warmed.contains(&key)
                        || a.size > WARM_MAX_BYTES
                        || !matches!(images.thumbs.get(&key), Some(Img::Ready(_)))
                        || images.original(&key).is_some()
                        || images.originals_bytes() + a.size as usize > ORIGINALS_BYTES)
                {
                    continue;
                }
                if images.active.iter().filter(|k| &k.0 == host).count() >= 2 {
                    continue;
                }
                self.images.warmed.insert(key.clone());
                self.request_original(key, a.clone(), false, cx);
            }
        }

        for (key, (filename, max)) in drawn.profiles {
            if self.images.has_profile(&key) {
                continue; // two users with the same avatar
            }
            self.images.avatars.insert(key.clone(), Img::Loading);
            let core = self.core.clone();
            let (inst, id) = key.clone();
            let account = self.images.accounts.get(&inst).cloned();
            self.run(
                cx,
                async move {
                    // The thumbnail of an animated picture is still: its original moves.
                    let moves = maybe_animated("", &filename);
                    let bytes = core.profile_picture(&inst, id, &filename, moves).await?;
                    tokio::task::spawn_blocking(move || decode_preview(&bytes, Some(max)))
                        .await
                        .map_err(|e| e.to_string())?
                        // Nothing that can't be read stays on the disk.
                        .inspect_err(|_| core.forget_picture(&inst, id))
                },
                move |this, result, _, _| {
                    let img = match result {
                        Ok(image) => Img::Ready(image),
                        Err(err) => {
                            tracing::warn!("avatar {}: {err}", key.1);
                            let now = std::time::Instant::now();
                            this.images.profile_failed.insert(key.clone(), now);
                            Img::Failed
                        }
                    };
                    if this.images.accounts.get(&key.0) == account.as_ref()
                        && matches!(this.images.avatars.get(&key), Some(Img::Loading))
                    {
                        this.images.avatars.insert(key, img);
                    }
                },
            );
        }
    }

    /// Someone's profile banner, once loaded.
    pub fn banner_picture(&self, inst: &str, user: Option<&User>) -> Option<Arc<RenderImage>> {
        let banner = user?.banner.as_ref()?;
        let key = (inst.to_owned(), banner.id);
        match self.images.profile(inst, banner.id) {
            Some(Img::Ready(picture)) => {
                let mut saved = self.images.banner_saved.borrow_mut();
                if saved.as_ref().is_some_and(|(k, _)| k == &key)
                    && let Some((_, at)) = saved.take()
                {
                    tracing::info!(
                        elapsed_ms = at.elapsed().as_millis(),
                        "new banner displayed"
                    );
                }
                Some(picture.shown(self.animating()))
            }
            _ => None,
        }
    }

    /// A server's icon, once loaded.
    pub fn space_picture(
        &self,
        inst: &str,
        space: Id,
    ) -> (Option<Arc<RenderImage>>, Option<AnyElement>) {
        let store = self.core.store();
        let Some(icon) = store
            .instance(inst)
            .and_then(|s| s.spaces.get(&space))
            .and_then(|s| s.space.icon.as_ref())
        else {
            return (None, None);
        };
        let picture = match self.images.profile(inst, icon.id) {
            Some(Img::Ready(picture)) => Some(picture.shown(self.animating())),
            _ => None,
        };
        (
            picture,
            self.images.profile_marker(inst, icon, AVATAR_PIXELS),
        )
    }

    /// Frees every thumbnail; those on screen load again.
    pub fn clear_pictures(&mut self) {
        let pictures: Vec<Img> = self.images.thumbs.drain().map(|(_, p)| p).collect();
        self.images.thumb_order.clear();
        for picture in pictures {
            self.images.retire(picture);
        }
    }

    pub(super) fn begin_thumbnail(&mut self, key: &ImageKey) {
        self.images.evict_thumbnails();
        self.images.thumb_order.push_back(key.clone());
        self.images.thumbs.insert(key.clone(), Img::Loading);
    }

    pub(super) fn finish_thumbnail(&mut self, key: ImageKey, result: Result<Picture, String>) {
        if !matches!(self.images.thumbs.get(&key), Some(Img::Loading)) {
            return;
        }
        let image = match result {
            Ok(picture) => {
                self.images
                    .thumb_arrived
                    .insert(key.clone(), std::time::Instant::now());
                Img::Ready(picture)
            }
            Err(err) => {
                tracing::warn!("preview {}: {err}", key.1);
                Img::Failed
            }
        };
        self.images.thumbs.insert(key, image);
    }

    pub fn load_thumbnail(&mut self, inst: &InstanceId, a: &Attachment, cx: &mut Context<Self>) {
        let key = (inst.clone(), a.id);
        if self.images.thumbs.contains_key(&key) {
            return;
        }
        self.begin_thumbnail(&key);
        let core = self.core.clone();
        let account = self.images.accounts.get(inst).cloned();
        let (inst, attachment) = (inst.clone(), a.clone());
        self.run(
            cx,
            async move {
                let bytes = core.thumbnail(&inst, &attachment).await?;
                tokio::task::spawn_blocking(move || decode_preview(&bytes, Some(SEALED_PREVIEW)))
                    .await
                    .map_err(|e| e.to_string())?
                    .inspect_err(|_| core.forget_picture(&inst, attachment.id))
            },
            move |this, result, _, _| {
                if this.images.accounts.get(&key.0) == account.as_ref() {
                    this.finish_thumbnail(key, result);
                }
            },
        );
    }

    pub fn request_original(
        &mut self,
        key: ImageKey,
        a: Attachment,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(bytes) = self.images.original(&key) {
            self.decode_original(key, &a, bytes, open, cx);
            return;
        }
        if !self.images.active.insert(key.clone()) {
            return;
        }
        let core = self.core.clone();
        let host = key.0.clone();
        let account = self.images.accounts.get(&host).cloned();
        let file = a.clone();
        self.run(
            cx,
            async move { core.download(&host, &file).await },
            move |this, result, _, cx| {
                if this.images.accounts.get(&key.0) != account.as_ref() {
                    return;
                }
                this.images.active.remove(&key);
                let open = this
                    .viewer
                    .as_ref()
                    .is_some_and(|v| v.inst == key.0 && v.attachment.id == key.1);
                match result {
                    Ok(bytes) => {
                        let bytes = Arc::new(bytes);
                        this.images
                            .originals
                            .push_back((key.clone(), bytes.clone()));
                        this.decode_original(key, &a, bytes, open, cx);
                    }
                    Err(err) => {
                        tracing::warn!("original {}: {err}", key.1);
                        this.images.failed.insert(key.clone());
                        if open {
                            this.viewer.as_mut().unwrap().image = Img::Failed;
                        }
                        if original_preview(&a) && !this.images.thumbs.contains_key(&key) {
                            this.begin_thumbnail(&key);
                            this.finish_thumbnail(key, Err(err.to_string()));
                        }
                    }
                }
            },
        );
    }

    pub(super) fn decode_original(
        &mut self,
        key: ImageKey,
        a: &Attachment,
        bytes: Arc<Vec<u8>>,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let account = self.images.accounts.get(&key.0).cloned();
        if original_preview(a)
            && self.images.visible.contains_key(&key)
            && !matches!(
                self.images.thumbs.get(&key),
                Some(Img::Loading | Img::Ready(_))
            )
        {
            self.begin_thumbnail(&key);
            let bytes = bytes.clone();
            let preview_key = key.clone();
            let preview_account = account.clone();
            let max = if maybe_animated(&a.content_type, &a.filename)
                || is_svg(&a.content_type, &a.filename)
            {
                ANIMATED_PREVIEW
            } else {
                SEALED_PREVIEW
            };
            self.run(
                cx,
                async move {
                    tokio::task::spawn_blocking(move || decode_streamed(bytes, Some(max)))
                        .await
                        .map_err(|e| e.to_string())?
                },
                move |this, result, _, _| {
                    if this.images.accounts.get(&preview_key.0) == preview_account.as_ref() {
                        if result.is_err() {
                            this.images.failed.insert(preview_key.clone());
                        }
                        this.finish_thumbnail(preview_key, result);
                    }
                },
            );
        }
        if open {
            self.run(
                cx,
                async move {
                    tokio::task::spawn_blocking(move || decode_streamed(bytes, None))
                        .await
                        .map_err(|e| e.to_string())?
                },
                move |this, result, _, _| {
                    if this.images.accounts.get(&key.0) == account.as_ref()
                        && let Some(viewer) = &mut this.viewer
                        && viewer.inst == key.0
                        && viewer.attachment.id == key.1
                    {
                        viewer.image = result.map(Img::Ready).unwrap_or_else(|err| {
                            tracing::warn!("image {}: {err}", key.1);
                            Img::Failed
                        });
                    }
                },
            );
        }
    }
}
