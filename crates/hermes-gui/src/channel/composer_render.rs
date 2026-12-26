//! Drawing the message box.

use super::*;
use crate::ui::HoverFill as _;
use crate::ui::Named as _;

impl Shell {
    /// On the chip of an encrypted picture: cover it, and say what it shows. Without encryption
    /// there is no place in the message for either.
    fn picture_buttons(
        &self,
        key: &ChannelKey,
        upload: &Upload,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let UploadState::Ready(a) = &upload.state else {
            return Vec::new();
        };
        let Some(sealed) = a.sealed.as_ref().filter(|_| is_image(a) || has_poster(a)) else {
            return Vec::new();
        };
        let local = upload.local;
        let (cover, describe) = (key.clone(), key.clone());
        let on = |on: bool| {
            if on {
                theme::accent()
            } else {
                theme::text_secondary()
            }
        };
        let button = |id: &'static str, glyph, tip: &'static str, lit: bool| {
            div()
                .id((id, local as usize))
                .cursor_pointer()
                .tip(tip)
                .child(icon(glyph, 14., on(lit)))
        };
        let tip = if sealed.spoiler {
            "Covered until it is clicked"
        } else {
            "Cover it as a spoiler"
        };
        vec![
            button("upload-spoiler", assets::EYE, tip, sealed.spoiler)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_spoiler(&cover, local, cx);
                }))
                .into_any_element(),
            button(
                "upload-describe",
                assets::PENCIL,
                "Describe it for those who can't see it",
                sealed.alt.is_some(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_form_describe(describe.clone(), local, window, cx);
            }))
            .into_any_element(),
        ]
    }

    pub(super) fn render_composer(
        &self,
        key: &ChannelKey,
        reply_name: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = self.chats.get(key) else {
            return div().into_any_element();
        };
        let mode = match (view.editing, reply_name) {
            (Some(_), _) => Some((assets::PENCIL, "Editing message".to_owned())),
            (None, Some(name)) => Some((assets::REPLY, format!("Replying to {name}"))),
            _ => None,
        };
        // Both play out when they go: what they showed is kept for a moment.
        let mode = self.outgoing(&format!("composer-mode-{}", key.1), mode);
        let suggestions = (!view.suggestions.is_empty()).then(|| {
            let labels: Vec<_> = view.suggestions.iter().map(|s| s.label.clone()).collect();
            (labels, view.suggestion)
        });
        // The keyboard stays in the message box, so the chosen one is read out.
        let says = suggestions
            .as_ref()
            .and_then(|(labels, chosen)| labels.get(*chosen).cloned())
            .unwrap_or_default();
        let suggestions = self.outgoing(&format!("suggestions-{}", key.1), suggestions);
        let popup = suggestions.map(|((labels, chosen), leaving)| {
            let rows = labels.into_iter().enumerate().map(|(n, label)| {
                let accept = key.clone();
                div()
                    .id(("suggestion", n))
                    .named(gpui_kit::Role::ListItem, label.clone())
                    .aria_selected(n == chosen)
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(theme::radius_small())
                    .cursor_pointer()
                    .text_size(theme::secondary_size())
                    // The chosen row keeps its own highlight.
                    .when(n != chosen, |d| d.hover_fill(self, theme::hover(), cx))
                    .child(label)
                    .when(!leaving, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.accept_suggestion(&accept, n, window, cx);
                        }))
                    })
                    // The highlight flows from row to row as the arrows move it.
                    .with_spring(
                        ("suggestion-chosen", n),
                        gpui_kit::SpringAnimation::new(crate::theme::paced(
                            crate::hover::HOVER_SPRING,
                        ))
                        .to(n == chosen),
                        |d, phase| d.bg(theme::alpha(theme::selected(), phase.0.clamp(0., 1.))),
                    )
            });
            div()
                .absolute()
                .bottom_full()
                .left(px(16.))
                .right(px(16.))
                .mb(px(6.))
                .p(px(6.))
                .rounded(theme::radius_large())
                .bg(theme::sidebar())
                .border_1()
                .border_color(theme::border())
                .shadow_md()
                .children(rows)
                .child(crate::ui::announcer("suggestion-says", says))
                // It rises out of the message box as it fades in, and sinks back.
                .map(|d| {
                    crate::ui::in_out(d, "suggestions-in", leaving, theme::fade(), |d, t| {
                        d.opacity(t).mb(px(6. - 4. * (1. - t)))
                    })
                })
        });
        let cancel_key = key.clone();
        let mode_bar = mode.map(|((glyph, text), leaving)| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .pb(px(6.))
                .mb(px(6.))
                .border_b_1()
                .border_color(theme::border())
                .child(icon(glyph, 16., theme::accent()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::secondary_size())
                        .text_color(theme::text_secondary())
                        .child(text),
                )
                .child(
                    crate::ui::tip_button(self, "composer-cancel", assets::CLOSE, "Cancel", cx)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.composer_cancel(&cancel_key, window, cx);
                        })),
                )
                // It opens out of the message box instead of pushing it at once, and closes.
                .overflow_hidden()
                .map(|d| {
                    crate::ui::in_out(
                        d,
                        SharedString::from(format!("composer-mode-{glyph}")),
                        leaving,
                        theme::fade() * 2,
                        |d, t| d.max_h(px(44. * t)).opacity(t),
                    )
                })
        });
        let upload_key = key.clone();
        let mut chips: Vec<AnyElement> = Vec::new();
        for upload in &view.uploads {
            let (state, color) = match &upload.state {
                UploadState::Uploading => (
                    match upload.progress.part() {
                        Some(part) => format!("{:.0} %", part * 100.),
                        None => "preparing…".to_owned(),
                    },
                    theme::text_tertiary(),
                ),
                UploadState::Ready(_) => (view::human_size(upload.size), theme::text_tertiary()),
                UploadState::Failed(e) => (format!("failed: {e}"), theme::danger()),
            };
            let local = upload.local;
            let remove = upload_key.clone();
            let uploading = matches!(upload.state, UploadState::Uploading);
            let failed = matches!(upload.state, UploadState::Failed(_));
            let state = div().text_color(color).child(state);
            // Still going up: the state breathes.
            let state = if uploading {
                state
                    .with_animation(
                        ("upload-busy", local as usize),
                        gpui_kit::Animation::new(std::time::Duration::from_millis(1200))
                            .repeat()
                            .with_easing(gpui_kit::pulsating_between(0.4, 1.)),
                        |d, t| d.opacity(t),
                    )
                    .into_any_element()
            } else {
                state.into_any_element()
            };
            let chip = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(4.))
                .rounded(theme::radius_small())
                .bg(theme::selected())
                .border_1()
                .border_color(if failed {
                    theme::danger()
                } else {
                    theme::alpha(theme::border(), 0.)
                })
                .text_size(theme::caption_size())
                .child(match &upload.preview {
                    Some(picture) => gpui_kit::img(picture.clone())
                        .size(px(36.))
                        .rounded(theme::radius_small())
                        .object_fit(gpui_kit::ObjectFit::Cover)
                        .into_any_element(),
                    None => icon(assets::FILE, 14., theme::text_secondary()).into_any_element(),
                })
                .child(div().max_w(px(240.)).truncate().child(upload.name.clone()))
                .child(state)
                .children(self.picture_buttons(&upload_key, upload, cx))
                .when(failed && upload.can_retry, |d| {
                    let key = upload_key.clone();
                    d.child(
                        div()
                            .id(("upload-retry", local as usize))
                            .named(gpui_kit::Role::Button, "Try the upload again")
                            .map(|d| {
                                crate::ui::quiet_tab_stop(
                                    d,
                                    self,
                                    &SharedString::from(format!("upload-retry-{local}")),
                                    cx,
                                )
                            })
                            .cursor_pointer()
                            .text_color(theme::accent())
                            .child("Try again")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.retry_upload(&key, local, cx);
                            })),
                    )
                })
                .child(
                    crate::ui::tip_button(
                        self,
                        ("upload-remove", local as usize),
                        assets::CLOSE,
                        "Remove",
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(view) = this.chats.get_mut(&remove) {
                            view.uploads.retain(|u| u.local != local);
                        }
                        cx.notify();
                    })),
                );
            chips.push(chip.into_any_element());
        }
        let waits_key = key.clone();
        let waits = view.send_when_ready.then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(theme::caption_size())
                .text_color(theme::text_secondary())
                .child("Sends when the files are up")
                .child(
                    div()
                        .id("send-not-yet")
                        .named(gpui_kit::Role::Button, "Don't send yet")
                        .map(|d| crate::ui::quiet_tab_stop(d, self, &"send-not-yet".into(), cx))
                        .cursor_pointer()
                        .text_color(theme::accent())
                        .child("Don't")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(view) = this.chats.get_mut(&waits_key) {
                                view.send_when_ready = false;
                            }
                            cx.notify();
                        })),
                )
        });
        let uploads = (!view.uploads.is_empty()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .pb(px(6.))
                .children(chips)
                .children(waits)
        });
        let pick_key = key.clone();
        let emoji_key = key.clone();
        let paste_key = key.clone();
        let max_mb = self
            .core
            .store()
            .instance(&key.0)
            .and_then(|s| s.max_upload_mb());
        let attach_tip = SharedString::from(match max_mb {
            Some(mb) => format!("Attach files up to {mb} MB (or drop them here)"),
            None => "Attach files (or drop them here)".to_owned(),
        });
        let max_length = self
            .core
            .store()
            .instance(&key.0)
            .and_then(|s| s.max_message_length());
        let counter = max_length.and_then(|max| {
            let len = view.input.read(cx).value().chars().count();
            let (text, over) = length_counter(len, max as usize)?;
            Some(
                div()
                    .flex_shrink_0()
                    .px(px(4.))
                    .text_size(theme::caption_size())
                    .text_color(if over {
                        theme::danger()
                    } else {
                        theme::text_tertiary()
                    })
                    .child(text),
            )
        });
        let bots_note = (view.editing.is_none())
            .then(|| self.bots_get_this(key, &view.input.read(cx).value()))
            .flatten();
        // What is written, formatted, while the preview is on and there is something to show.
        let preview = (self.config.buffer.composer_preview && self.config.buffer.markdown)
            .then(|| view.input.read(cx).value().to_string())
            .filter(|text| !text.trim().is_empty())
            .map(|text| self.composer_preview(key, &text));
        let preview_on = self.config.buffer.composer_preview;
        let shell = cx.entity().downgrade();
        let input = Textarea::new(&view.input)
            .large()
            .appearance(false)
            .on_paste(move |_, _: &mut Window, cx: &mut App| {
                shell
                    .update(cx, |this, cx| this.paste_image(&paste_key, cx))
                    .unwrap_or(false)
            });
        let recording = self
            .voice_message
            .as_ref()
            .filter(|v| v.key == *key)
            .map(|v| self.render_voice_message(v, cx));
        let voice_key = key.clone();
        // An edit can't take new files.
        let can_record = view.editing.is_none();
        let can_poll = view.editing.is_none() && self.can_poll(key);
        let poll_key = key.clone();
        div()
            .relative()
            .flex_shrink_0()
            .children(popup)
            .child(
                // Flush with the panel's sides and bottom, as tall as the user panel next to it.
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .min_h(px(theme::FOOTER_HEIGHT))
                    .px(px(12.))
                    .py(px(4.))
                    .bg(theme::raised())
                    .border_t_1()
                    .border_color(theme::border())
                    .children(mode_bar)
                    .children(bots_note)
                    .children(uploads)
                    .children(preview)
                    .child(if let Some(recording) = recording {
                        recording
                    } else {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                crate::ui::icon_button(self, "composer-attach", assets::ATTACH, cx)
                                    .tip(attach_tip.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_files(pick_key.clone(), cx);
                                    })),
                            )
                            .children(can_poll.then(|| {
                                crate::ui::icon_button(self, "composer-poll", assets::POLL, cx)
                                    .tip("Make a poll")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_form_poll(poll_key.clone(), window, cx);
                                    }))
                            }))
                            .child(div().flex_1().min_w_0().child(input))
                            .children(counter)
                            .child(
                                crate::ui::icon_button(self, "composer-preview", assets::EYE, cx)
                                    .when(preview_on, |d| d.bg(theme::selected()))
                                    .tip(if preview_on {
                                        "Hide the formatted preview"
                                    } else {
                                        "Show it formatted while you write"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_config(
                                            |c| c.buffer.composer_preview = !preview_on,
                                            cx,
                                        );
                                    })),
                            )
                            .child({
                                let key = emoji_key.clone();
                                crate::ui::icon_button(self, "composer-emoji", assets::EMOJI, cx)
                                    .tip("Emoji")
                                    .on_click(cx.listener(
                                        move |this, event: &gpui_kit::ClickEvent, window, cx| {
                                            this.open_emoji_picker(
                                                crate::emoji_picker::PickFor::Compose(key.clone()),
                                                event.position(),
                                                window,
                                                cx,
                                            );
                                        },
                                    ))
                            })
                            .when(can_record, |d| {
                                d.child(
                                    crate::ui::icon_button(self, "composer-voice", assets::MIC, cx)
                                        .tip("Record a voice message")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_voice_message(voice_key.clone(), cx);
                                        })),
                                )
                            })
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }
}
