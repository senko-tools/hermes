//! Saving files: progress while they come, then *Open* and *Show in folder*. Also copying a
//! picture to the clipboard.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::{Context, SharedString, div};
use hermes_client_core::InstanceId;
use hermes_client_core::os_open;
use hermes_client_core::progress::Progress;
use hermes_client_core::proto::models::Attachment;

use crate::assets;
use crate::notice::{Notice, Severity};
use crate::shell::Shell;
use crate::theme::{self, px};

/// How long a finished download is offered to open.
const OFFERED: Duration = Duration::from_secs(12);
/// How often a running one is drawn again.
const DRAWN_EVERY: Duration = Duration::from_millis(200);

pub struct Download {
    id: u64,
    name: String,
    progress: Arc<Progress>,
    /// Where it was saved, once it is.
    saved: Option<PathBuf>,
}

impl Shell {
    /// Downloads an attachment into the Downloads folder (never overwriting a file), or where the
    /// person says.
    pub fn download(&mut self, inst: InstanceId, attachment: Attachment, cx: &mut Context<Self>) {
        self.next_upload += 1;
        let id = self.next_upload;
        let ask = self.config.general.ask_where_to_save;
        let progress = Arc::<Progress>::default();
        let name = crate::open::safe_filename(&attachment.filename);
        let download = Download {
            id,
            name: name.clone(),
            progress: progress.clone(),
            saved: None,
        };
        if !ask {
            self.downloads.push(download);
            self.draw_downloads(cx);
            self.fetch_file(id, inst, attachment, None, progress, cx);
            return;
        }
        self.run(
            cx,
            async move {
                let dialog = rfd::AsyncFileDialog::new().set_file_name(name);
                dialog.save_file().await.map(|f| f.path().to_path_buf())
            },
            move |this, chosen, _, cx| {
                if let Some(chosen) = chosen {
                    this.downloads.push(download);
                    this.draw_downloads(cx);
                    this.fetch_file(id, inst, attachment, Some(chosen), progress, cx);
                }
            },
        );
    }

    /// Writes my messages into a text file the person chooses, opened on this device.
    pub fn export_readable(&mut self, inst: InstanceId, cx: &mut Context<Self>) {
        self.next_upload += 1;
        let id = self.next_upload;
        let progress = Arc::<Progress>::default();
        let name = "hermes-messages.txt";
        self.run(
            cx,
            async move {
                let dialog = rfd::AsyncFileDialog::new().set_file_name(name);
                dialog.save_file().await.map(|f| f.path().to_path_buf())
            },
            move |this, chosen, _, cx| {
                let Some(path) = chosen else {
                    return;
                };
                this.downloads.push(Download {
                    id,
                    name: "your messages".to_owned(),
                    progress: progress.clone(),
                    saved: None,
                });
                this.draw_downloads(cx);
                let (core, offset) = (this.core.clone(), this.utc_offset);
                let work = async move {
                    let text =
                        (core.readable_export(&inst, offset).await).map_err(|e| e.to_string())?;
                    (tokio::fs::write(&path, text).await).map_err(|e| e.to_string())?;
                    Ok(path)
                };
                this.run(cx, progress.watch(work), move |this, result, _, cx| {
                    this.downloaded(id, result, cx);
                });
            },
        );
    }

    fn fetch_file(
        &mut self,
        id: u64,
        inst: InstanceId,
        attachment: Attachment,
        chosen: Option<PathBuf>,
        progress: Arc<Progress>,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        let folder = self.config.general.download_dir.clone();
        let work = async move {
            let bytes = (core.download(&inst, &attachment).await).map_err(|e| e.to_string())?;
            let dir = if folder.is_empty() {
                crate::open::downloads_dir()
            } else {
                PathBuf::from(folder)
            };
            tokio::task::spawn_blocking(move || match chosen {
                Some(path) => {
                    std::fs::write(&path, &bytes)?;
                    hermes_client_core::files::mark_downloaded(&path);
                    Ok(path)
                }
                None => crate::open::save_new(&dir, &attachment.filename, &bytes),
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
        };
        self.run(cx, progress.watch(work), move |this, result, _, cx| {
            this.downloaded(id, result, cx);
        });
    }

    /// A file is on the disk, or never will be.
    fn downloaded(&mut self, id: u64, result: Result<PathBuf, String>, cx: &mut Context<Self>) {
        match result {
            Ok(path) => {
                if let Some(download) = self.downloads.iter_mut().find(|d| d.id == id) {
                    download.saved = Some(path);
                }
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(OFFERED).await;
                    let _ = this.update(cx, |this, cx| this.drop_download(id, cx));
                })
                .detach();
            }
            Err(err) => {
                self.downloads.retain(|d| d.id != id);
                self.error(format!("download failed: {err}"), cx);
            }
        }
        cx.notify();
    }

    fn drop_download(&mut self, id: u64, cx: &mut Context<Self>) {
        self.downloads.retain(|d| d.id != id);
        cx.notify();
    }

    /// Draws the progress a few times a second while something is coming.
    fn draw_downloads(&self, cx: &mut Context<Self>) {
        cx.notify();
        let running = |this: &Self| this.downloads.iter().filter(|d| d.saved.is_none()).count();
        if running(self) > 1 {
            return; // The first one's clock is running.
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(DRAWN_EVERY).await;
                let going = this.update(cx, |this, cx| {
                    cx.notify();
                    running(this) > 0
                });
                if !going.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    pub fn download_notices(&self, cx: &mut Context<Self>) -> Vec<Notice> {
        (self.downloads.iter())
            .map(|d| match &d.saved {
                None => self.running_notice(d),
                Some(path) => self.saved_notice(d, path.clone(), cx),
            })
            .collect()
    }

    fn running_notice(&self, d: &Download) -> Notice {
        let part = d.progress.part();
        let text = match part {
            Some(part) => format!("Downloading {}: {:.0} %", d.name, part * 100.),
            None => format!("Downloading {}…", d.name),
        };
        let bar = div()
            .h(px(3.))
            .w_full()
            .rounded_full()
            .bg(theme::border())
            .child(
                div()
                    .h_full()
                    .rounded_full()
                    .bg(theme::accent())
                    .w(gpui_kit::relative(part.unwrap_or(0.))),
            );
        let key = format!("download-{}", d.id);
        let text = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().truncate().child(text))
            .child(bar);
        Notice::new(key, Severity::Info, text).icon(crate::assets::icon(
            assets::DOWNLOAD,
            18.,
            theme::accent(),
        ))
    }

    fn saved_notice(&self, d: &Download, path: PathBuf, cx: &mut Context<Self>) -> Notice {
        let id = d.id;
        // The name it got on the disk: "(1)" when there was one already.
        let name = path
            .file_name()
            .map_or(d.name.clone(), |n| n.to_string_lossy().into_owned());
        let open = os_open::opens_harmlessly(&name).then(|| {
            let path = path.clone();
            crate::ui::Button::new(SharedString::from(format!("download-open-{id}")), "Open")
                .on_click(move |this, _, cx| {
                    if let Err(err) = os_open::file(&path) {
                        this.error(format!("could not open it: {err}"), cx);
                    }
                    this.drop_download(id, cx);
                })
                .render(self, cx)
        });
        let folder = crate::ui::Button::new(
            SharedString::from(format!("download-folder-{id}")),
            "Show in folder",
        )
        .on_click(move |this, _, cx| {
            if let Err(err) = os_open::reveal(&path) {
                this.error(format!("could not open the folder: {err}"), cx);
            }
            this.drop_download(id, cx);
        })
        .render(self, cx);
        let words = format!("Saved {name}");
        let text = div().truncate().child(words.clone());
        let mut notice = Notice::new(format!("saved-{id}"), Severity::Success, text).words(words);
        if let Some(open) = open {
            notice = notice.button(open);
        }
        notice
            .button(folder)
            .dismiss(
                crate::ui::tip_button(
                    self,
                    SharedString::from(format!("download-dismiss-{id}")),
                    assets::CLOSE,
                    "Dismiss",
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.drop_download(id, cx))),
            )
            .countdown(OFFERED)
    }

    /// Puts a picture itself on the clipboard, to paste into another program.
    pub fn copy_picture(
        &mut self,
        inst: InstanceId,
        attachment: Attachment,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        self.run_status(cx, async move {
            let bytes = (core.download(&inst, &attachment).await).map_err(|e| e.to_string())?;
            tokio::task::spawn_blocking(move || to_clipboard(&bytes))
                .await
                .map_err(|e| e.to_string())??;
            Ok("Picture copied".to_owned())
        });
    }
}

fn to_clipboard(bytes: &[u8]) -> Result<(), String> {
    // On Linux what is copied is gone when the clipboard's owner is: this one stays.
    static CLIPBOARD: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);
    let picture = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let pixels = picture.into_rgba8();
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    let mut clipboard = CLIPBOARD.lock().map_err(|e| e.to_string())?;
    if clipboard.is_none() {
        *clipboard = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
    }
    let Some(clipboard) = clipboard.as_mut() else {
        return Err("there is no clipboard".to_owned());
    };
    clipboard
        .set_image(arboard::ImageData {
            width,
            height,
            bytes: pixels.into_raw().into(),
        })
        .map_err(|e| format!("could not copy the picture: {e}"))
}
