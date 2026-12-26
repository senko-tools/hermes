//! Files: uploading, pasting pictures and downloading.

use super::*;

impl Shell {
    /// Adds an upload chip and starts uploading `path`, to go with the message being written.
    pub fn start_upload(
        &mut self,
        key: &ChannelKey,
        path: std::path::PathBuf,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let feed = (self.core.store().instance(&key.0)).is_some_and(|s| s.is_feed(key.1));
        if feed {
            self.info("Only webhooks post here.", cx);
            return;
        }
        let file = NewUpload {
            path,
            name,
            info: None,
            after: After::Attach,
            temporary: false,
        };
        self.upload_file(key, file, cx);
    }

    /// Starts a failed upload over.
    pub(super) fn retry_upload(&mut self, key: &ChannelKey, local: u64, cx: &mut Context<Self>) {
        let Some(view) = self.chats.get_mut(key) else {
            return;
        };
        if let Some(at) = view.uploads.iter().position(|u| u.local == local) {
            let file = view.uploads.remove(at).file;
            self.upload_file(key, file, cx);
        }
    }

    pub(super) fn upload_file(
        &mut self,
        key: &ChannelKey,
        file: NewUpload,
        cx: &mut Context<Self>,
    ) {
        self.next_upload += 1;
        let local = self.next_upload;
        let (path, after, temporary) = (file.path.clone(), file.after, file.temporary);
        let known = file.info.clone();
        let name = file.name.clone().unwrap_or_else(|| {
            path.file_name()
                .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned())
        });
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        // Too large for the server, or one file too many: said at once, nothing is read or sent.
        let max_files = self.limits(&key.0).max_files as usize;
        let refusal = self
            .core
            .store()
            .instance(&key.0)
            .and_then(|s| s.upload_refusal(size));
        let Some(view) = self.chats.get_mut(key) else {
            return;
        };
        let waiting = view.waiting_files();
        let attached = waiting
            .iter()
            .filter(|u| !matches!(u.state, UploadState::Failed(_)))
            .count();
        let refusal = refusal.or_else(|| {
            (attached >= max_files)
                .then(|| format!("A message may carry at most {max_files} files on this server"))
        });
        let refused = refusal.is_some();
        let progress = std::sync::Arc::<hermes_client_core::progress::Progress>::default();
        // During an edit it waits with the draft: an edit adds no files.
        waiting.push(Upload {
            local,
            name,
            size,
            state: refusal.map_or(UploadState::Uploading, UploadState::Failed),
            file,
            can_retry: !refused,
            progress: progress.clone(),
            preview: None,
        });
        if refused {
            cx.notify();
            return;
        }
        let core = self.core.clone();
        let inst = key.0.clone();
        let channel = key.1;
        let key = key.clone();
        self.preview_upload(&key, local, path.clone(), cx);
        let work = async move {
            // A picture's size, a sound's waveform and a video's length go with it.
            let file = path.clone();
            let info = tokio::task::spawn_blocking(move || {
                if let Some(known) = known {
                    return known;
                }
                let measured = crate::media::measure_file(&file);
                hermes_client_core::secure::FileInfo {
                    size: image::image_dimensions(&file).ok().or(measured.size),
                    poster: measured.poster,
                    waveform: measured.waveform,
                    duration_ms: measured.duration_ms,
                }
            })
            .await
            .unwrap_or_default();
            let sent = core
                .upload_to(&inst, channel, &path, info)
                .await
                .map_err(|e| e.to_string());
            // Something said into an encrypted chat should not stay readable on the disk.
            if temporary && sent.is_ok() {
                let _ = tokio::fs::remove_file(&path).await;
            }
            sent
        };
        self.run(cx, progress.watch(work), move |this, result, window, cx| {
            if let (Ok(attachment), After::Send { reply_to }) = (&result, after) {
                this.send_uploaded(&key, local, attachment.clone(), reply_to, cx);
                return;
            }
            if let Some(upload) = this
                .chats
                .get_mut(&key)
                .and_then(|v| v.waiting_files().iter_mut().find(|u| u.local == local))
            {
                upload.state = match result {
                    Ok(attachment) => UploadState::Ready(attachment),
                    Err(err) => UploadState::Failed(err),
                };
            }
            this.send_if_ready(&key, window, cx);
        });
        cx.notify();
    }

    /// The message Enter was pressed for goes out once its files are up. Not when one failed:
    /// that is for the sender to see.
    fn send_if_ready(&mut self, key: &ChannelKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.chats.get_mut(key).filter(|v| v.send_when_ready) else {
            return;
        };
        let failed =
            (view.waiting_files().iter()).any(|u| matches!(u.state, UploadState::Failed(_)));
        if failed {
            view.send_when_ready = false;
        } else if view.editing.is_none() && view.ready_attachments().is_some() {
            view.send_when_ready = false;
            self.submit(key.clone(), window, cx);
        }
    }

    /// Makes the small picture its chip shows.
    fn preview_upload(
        &self,
        key: &ChannelKey,
        local: u64,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let name = path.to_string_lossy();
        if !hermes_client_core::content_type(&name).starts_with("image/") {
            return;
        }
        let key = key.clone();
        self.run(
            cx,
            async move {
                tokio::task::spawn_blocking(move || crate::images::small_picture(&path)).await
            },
            move |this, made, _, _| {
                let upload = (this.chats.get_mut(&key))
                    .and_then(|v| v.waiting_files().iter_mut().find(|u| u.local == local));
                if let (Some(upload), Ok(Some(picture))) = (upload, made) {
                    upload.preview = Some(picture);
                }
            },
        );
    }

    /// Covers a picture in the message box, or uncovers it.
    pub(super) fn toggle_spoiler(&mut self, key: &ChannelKey, local: u64, cx: &mut Context<Self>) {
        let upload =
            (self.chats.get_mut(key)).and_then(|v| v.uploads.iter_mut().find(|u| u.local == local));
        if let Some(sealed) = upload.and_then(Upload::sealed_picture) {
            sealed.spoiler = !sealed.spoiler;
        }
        cx.notify();
    }

    pub(crate) fn describe_upload(&mut self, key: &ChannelKey, local: u64, text: &str) {
        let upload =
            (self.chats.get_mut(key)).and_then(|v| v.uploads.iter_mut().find(|u| u.local == local));
        if let Some(sealed) = upload.and_then(Upload::sealed_picture) {
            let text: String = (text.trim().chars())
                .take(hermes_client_core::secure::ALT_MAX_CHARS)
                .collect();
            sealed.alt = (!text.is_empty()).then_some(text);
        }
    }

    /// Sends a file that goes out by itself, unless it was taken out of the message box meanwhile.
    fn send_uploaded(
        &mut self,
        key: &ChannelKey,
        local: u64,
        attachment: Attachment,
        reply_to: Option<Id>,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.chats.get_mut(key) else {
            return;
        };
        let waiting = view.waiting_files();
        let before = waiting.len();
        waiting.retain(|u| u.local != local);
        if waiting.len() == before {
            return;
        }
        let draft = Draft {
            content: String::new(),
            reply_to,
            attachments: vec![attachment],
            poll: None,
        };
        if let Err(err) = self.core.send_message(&key.0, key.1, draft) {
            self.error(err.to_string(), cx);
        }
        self.sync_rows(key);
    }

    pub(super) fn pick_files(&mut self, key: ChannelKey, cx: &mut Context<Self>) {
        self.run(
            cx,
            async move {
                rfd::AsyncFileDialog::new()
                    .set_title("Attach files")
                    .pick_files()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>()
            },
            move |this, paths, _, cx| {
                for path in paths.into_iter().filter(|p| p.is_file()) {
                    this.start_upload(&key, path, None, cx);
                }
                this.focus_composer = true;
            },
        );
    }

    /// Ctrl+V: an image on the clipboard is attached instead of pasted. `true` if one was.
    pub(super) fn paste_image(&mut self, key: &ChannelKey, cx: &mut Context<Self>) -> bool {
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            return false;
        };
        let Ok(image) = clipboard.get_image() else {
            return false;
        };
        let Some(buffer) = image::RgbaImage::from_raw(
            image.width as u32,
            image.height as u32,
            image.bytes.into_owned(),
        ) else {
            self.error("could not read the pasted image", cx);
            return true;
        };
        let dir = crate::open::paste_dir();
        self.next_upload += 1;
        let path = dir.join(format!(
            "paste-{}-{}.png",
            std::process::id(),
            self.next_upload
        ));
        // Encoding a large screenshot takes long enough to be felt on the UI thread.
        let key = key.clone();
        let written = path.clone();
        self.run(
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    buffer.save(&written).map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())?
            },
            move |this, saved, _, cx| match saved {
                Ok(()) => this.start_upload(&key, path, Some("pasted image.png".into()), cx),
                Err(err) => this.error(format!("could not keep the pasted image: {err}"), cx),
            },
        );
        true
    }

    /// Takes one file off a message; the message goes too when nothing is left of it.
    pub fn remove_attachment(
        &self,
        inst: InstanceId,
        channel: Id,
        message: Id,
        attachment: Id,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        self.run(
            cx,
            async move {
                core.remove_attachment(&inst, channel, message, attachment)
                    .await
            },
            |this, result, _, cx| {
                if let Err(err) = result {
                    this.error(format!("could not remove: {err}"), cx);
                }
            },
        );
    }

    /// A file card's download button.
    pub fn download_button(
        &self,
        inst: &InstanceId,
        a: &Attachment,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let (inst, attachment) = (inst.clone(), a.clone());
        crate::ui::tip_button(
            self,
            SharedString::from(format!("file-download-{}", a.id)),
            assets::DOWNLOAD,
            "Download",
            cx,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.download(inst.clone(), attachment.clone(), cx);
        }))
    }
}
