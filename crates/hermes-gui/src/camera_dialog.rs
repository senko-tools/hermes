//! Turning my camera on: a look at my own picture first, and which camera. Nobody else sees
//! anything until *Turn on camera* is pressed, and closing this turns the camera off again.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, ObjectFit, SharedString, div, img};

use crate::assets::{self, icon};
use crate::modal::{dialog_closed_outside, heading, paragraph};
use crate::screen::camera::{self, Camera, CameraInfo};
use crate::shell::Shell;
use crate::theme::{self, px};

/// The dialog's id, for its animations and `close_later`.
pub const DIALOG: &str = "camera-dialog";
const WIDTH: f32 = 520.;
const PICTURE: f32 = 270.;

/// The open dialog.
#[derive(Debug, Default)]
pub struct CameraDialog {
    /// `None` until they are listed.
    cameras: Option<Vec<CameraInfo>>,
    /// Why there is no picture.
    error: Option<String>,
    /// Tells openings apart: a slow list of an earlier one is not for this one.
    opened: u64,
}

impl Shell {
    /// The camera button: turns a running camera off at once, else shows the preview.
    pub fn camera_button(&mut self, cx: &mut Context<Self>) {
        if self.core.camera_on() {
            self.core.stop_camera();
            self.camera = None;
            cx.notify();
            return;
        }
        self.cancel_closing(DIALOG);
        self.camera = None;
        self.share_generation += 1;
        let opened = self.share_generation;
        self.camera_dialog = Some(CameraDialog {
            opened,
            ..CameraDialog::default()
        });
        self.run(
            cx,
            async {
                tokio::task::spawn_blocking(camera::list)
                    .await
                    .unwrap_or_default()
            },
            move |this, cameras, _, cx| {
                let open = |d: &&mut CameraDialog| d.opened == opened;
                let Some(dialog) = this.camera_dialog.as_mut().filter(open) else {
                    return;
                };
                let first = camera::pick(&cameras, &this.config.voice.camera).cloned();
                dialog.cameras = Some(cameras);
                // On its way out: the camera stays off.
                if let Some(first) = first.filter(|_| !crate::modal::closing(DIALOG)) {
                    this.preview_camera(first.id, cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Opens camera `id` for me alone.
    fn preview_camera(&mut self, id: String, cx: &mut Context<Self>) {
        self.camera = None;
        if let Some(dialog) = &mut self.camera_dialog {
            dialog.error = None;
        }
        let (Some(me), Some(latest)) = (self.my_picture_key(), self.screen_latest.clone()) else {
            return;
        };
        match Camera::start(self.core.clone(), id.clone(), latest, me) {
            Ok((camera, ended)) => {
                self.camera = Some(camera);
                cx.spawn(async move |this, cx| {
                    if let Ok(why) = ended.await {
                        let _ = this.update(cx, |this, cx| this.camera_ended(&id, why, cx));
                    }
                })
                .detach();
            }
            Err(err) => self.camera_ended(&id, err, cx),
        }
        cx.notify();
    }

    /// The camera stopped by itself: unplugged, or taken by another app.
    fn camera_ended(&mut self, id: &str, why: String, cx: &mut Context<Self>) {
        // Another one has been opened since.
        if self.camera.as_ref().is_some_and(|c| c.id != id) {
            return;
        }
        self.camera = None;
        if self.core.camera_on() {
            self.core.stop_camera();
            self.error(format!("Your camera is off. {why}"), cx);
        } else if let Some(dialog) = &mut self.camera_dialog {
            dialog.error = Some(why);
        }
        cx.notify();
    }

    fn turn_camera_on(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.camera.as_ref().map(|c| c.id.clone()) else {
            return;
        };
        if let Err(err) = self.core.start_camera() {
            self.error(err.to_string(), cx);
        } else {
            self.set_config(|c| c.voice.camera = id, cx);
        }
        self.close_camera_dialog(cx);
    }

    /// Closes the dialog; a camera that is not on for the room goes off at once.
    pub fn close_camera_dialog(&mut self, cx: &mut Context<Self>) {
        if !self.core.camera_on() {
            self.camera = None;
        }
        self.close_later(DIALOG, |s| s.camera_dialog = None, cx);
        cx.notify();
    }

    pub fn render_camera_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.camera_dialog.as_ref()?;
        let picture = self
            .my_picture_key()
            .and_then(|me| self.cameras.get(&me))
            .map(|c| c.image.clone());
        let none = dialog.cameras.as_ref().is_some_and(Vec::is_empty);
        let note = match &dialog.error {
            Some(err) => err.clone(),
            None if none => "No camera was found. Is it plugged in?".into(),
            None if dialog.cameras.is_none() => "Looking for cameras…".into(),
            None => "Turning the camera on for you…".into(),
        };
        let ready = picture.is_some() && self.camera.is_some();
        let view = div()
            .w_full()
            .h(px(PICTURE))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .p(px(1.))
            .rounded(theme::radius_large())
            .bg(theme::code_background())
            .map(|d| match picture.filter(|_| self.camera.is_some()) {
                Some(picture) => d.child(
                    img(picture)
                        .size_full()
                        .rounded(theme::radius_large())
                        .object_fit(ObjectFit::Contain),
                ),
                None => d
                    .child(icon(assets::VIDEO_OFF, 32., theme::text_tertiary()))
                    .child(paragraph(note).text_center().px(px(24.))),
            });
        let list = dialog.cameras.as_deref().unwrap_or_default();
        let chosen = self.camera.as_ref().map(|c| c.id.as_str());
        let choices = (list.len() > 1 || dialog.error.is_some()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(list.iter().enumerate().map(|(n, camera)| {
                    let id = camera.id.clone();
                    let name = SharedString::from(camera.name.clone());
                    crate::ui::chip(self, ("camera", n), name, chosen == Some(&*id), cx).on_click(
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.preview_camera(id.clone(), cx);
                        }),
                    )
                }))
        });
        let close = crate::ui::tip_button(self, "camera-close", assets::CLOSE, "Close", cx)
            .on_click(cx.listener(|this, _, _, cx| this.close_camera_dialog(cx)));
        Some(dialog_closed_outside(
            DIALOG,
            WIDTH,
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(heading("Your camera"))
                                .child(paragraph(
                                    "Only you see this until you turn the camera on. You see \
                                     yourself as in a mirror, the others don't.",
                                )),
                        )
                        .child(close),
                )
                .child(view)
                .children(choices)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            crate::ui::Button::new("camera-cancel", "Cancel")
                                .on_click(|this, _, cx| this.close_camera_dialog(cx))
                                .render(self, cx),
                        )
                        .child(
                            crate::ui::Button::new("camera-on", "Turn on camera")
                                .primary()
                                .disabled(!ready)
                                .on_click(|this, _, cx| this.turn_camera_on(cx))
                                .render(self, cx),
                        ),
                ),
            Box::new(cx.listener(|this, _, _, cx| this.close_camera_dialog(cx))),
        ))
    }
}
