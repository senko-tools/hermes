//! Drawing the whole window each frame.

use super::*;

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        watchdog::beat();
        let _phase = watchdog::in_view();
        let first_frame = !self.first_frame.replace(true);
        self.frame_rate.count(self.focused);
        self.prepare_media_frame(window, cx);
        self.images
            .free_unused(self.viewer.as_ref().map(|v| &v.image), window);
        self.scale = window.scale_factor();
        self.viewport = window.viewport_size();
        self.sync_overlay(cx);
        // This frame paints them again.
        self.popup_triggers.borrow_mut().clear();
        self.popup_bars.borrow_mut().clear();
        self.forget_vanished_hovers();
        self.focus_holder = window.focused(cx);
        self.focus_shown = if window.last_input_was_keyboard() {
            self.control_focus
                .borrow()
                .iter()
                .find(|(_, focus)| focus.is_focused(window))
                .map(|(key, _)| key.clone())
        } else {
            None
        };
        let title = self.page_title();
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        let bar = theme::sidebar();
        if self.title_bar != Some(bar) {
            crate::desktop::window::set_title_bar(window, bar);
            self.title_bar = Some(bar);
        }
        let count = crate::desktop::badge_count(&self.core.store(), &self.core.instance_ids());
        if self.taskbar_count != Some(count) {
            crate::desktop::taskbar::set_count(window, count);
            self.taskbar_count = Some(count);
        }
        // What the pictures and players drawn this time ask for is gathered from here on (see
        // `redraw_waker`).
        let _ = crate::images::take_wake();
        self.advance_media(window);
        crate::images::advance_streams(window);
        self.advance_selection(window);
        self.code_blocks.advance();
        if std::mem::take(&mut self.focus_composer) {
            self.focus_open_composer(window, cx);
        }
        let rail = self.render_rail(cx).into_any_element();
        let sidebar = self.render_sidebar(cx);
        self.note_page_change(cx);
        // The page that is leaving goes first, so the new one is drawn over it.
        let leaving = self
            .leaving
            .as_ref()
            .map(|(page, serial)| (page.clone(), *serial));
        let leaving = leaving.map(|(page, serial)| {
            use gpui_kit::AnimationExt as _;
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(self.render_page(page, cx))
                .with_animation(
                    gpui_kit::SharedString::from(format!("page-leave-{serial}")),
                    // It fades to the background before the new page starts to come in: the
                    // two never show at once (#4).
                    gpui_kit::Animation::new(theme::page_out()),
                    |d, t| d.opacity(1. - t),
                )
        });
        let main = self.render_page(self.page.clone(), cx);
        let footer = self.render_page_footer(cx);
        // In a small window the chat needs the room more than the member list does.
        let room = window.viewport_size().width.as_f32() / crate::theme::scale();
        let sidebar_room = if self.sidebar_visible {
            f32::from(self.config.sidebar.width)
        } else {
            0.
        };
        let member_room = f32::from(self.config.sidebar.member_list_width);
        let members = match &self.page {
            Page::Chat(inst, channel)
                if room - theme::RAIL_WIDTH - sidebar_room - member_room >= 480. =>
            {
                self.render_members(inst, *channel, cx)
            }
            _ => None,
        };
        let full_page = self
            .render_space_settings(cx)
            .or_else(|| self.render_settings(cx));
        let showing_page = full_page.is_some();
        // The notices go over whichever content area shows: the chat's, or the settings'.
        let notices = self.render_notices(cx);
        let (notices, page_notices) = if showing_page {
            (None, notices)
        } else {
            (notices, None)
        };
        let header = self.render_header(cx);
        let main_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .children(leaving)
                                    .child({
                                        let id = gpui_kit::SharedString::from(format!(
                                            "page-{:?}",
                                            self.page
                                        ));
                                        theme::enter_after_dip(id, main)
                                    })
                                    .children(notices),
                            )
                            .child(footer),
                    )
                    .children(members),
            );
        let body = match full_page {
            // Settings replace the sidebar and the chat.
            Some(page) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .child(div().flex_1().min_h_0().child(theme::enter(
                    if self.open_space_page.is_some() {
                        "space-settings"
                    } else {
                        "settings"
                    },
                    // Its own way back fades it out before the chat comes back.
                    crate::ui::in_out(
                        div().size_full().child(page),
                        "settings-leave",
                        crate::modal::closing(crate::settings::LEAVING),
                        crate::modal::pop(),
                        |d, t| d.opacity(t),
                    ),
                )))
                // Over the page's content only, never its navigation and way back (#61).
                .children(page_notices.map(|notices| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .left(crate::theme::px(crate::settings::PAGE_NAV_WIDTH))
                        .child(notices)
                }))
                .into_any_element(),
            None => main_column.into_any_element(),
        };
        let on_right =
            self.config.sidebar.position == hermes_client_core::config::SidebarPosition::Right;
        let width = f32::from(self.config.sidebar.width).clamp(180., 480.);
        // The rail and the sidebar side by side, with the voice and user panels across both.
        let left = if showing_page || !self.sidebar_visible {
            rail
        } else {
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .w(crate::theme::px(theme::RAIL_WIDTH + width))
                .h_full()
                .bg(theme::sidebar())
                .when(on_right, |d| d.border_l_1())
                .when(!on_right, |d| d.border_r_1())
                .border_color(theme::border())
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .when(on_right, |d| d.flex_row_reverse())
                        .child(rail)
                        .child(div().flex_1().min_w_0().h_full().child(sidebar)),
                )
                .children(self.render_bottom_panels(cx))
                .child(self.render_resize_handle(on_right, cx))
                .into_any_element()
        };
        let resizing = self.resizing.is_some();
        // Linux: key events pass the root only when something in it has focus, and the focused
        // push-to-talk needs every key (see `ptt_focused`).
        if cfg!(target_os = "linux") && window.focused(cx).is_none() {
            self.root_focus.focus(window, cx);
        }
        let root = div()
            .flex()
            .size_full()
            .font_family(crate::theme::font())
            .bg(theme::background())
            .text_color(theme::text())
            .text_size(crate::theme::body_size())
            .when(cfg!(target_os = "linux"), |d| {
                d.track_focus(&self.root_focus)
            })
            // Push-to-talk while focused, where it cannot be heard globally.
            .capture_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                this.ptt_focused(crate::ptt::focused_key(&event.keystroke.key), true, cx);
            }))
            .capture_key_up(cx.listener(|this, event: &gpui_kit::KeyUpEvent, _, cx| {
                this.ptt_focused(crate::ptt::focused_key(&event.keystroke.key), false, cx);
            }))
            .on_modifiers_changed(cx.listener(
                |this, event: &gpui_kit::ModifiersChangedEvent, _, cx| {
                    this.ptt_focused_modifiers(&event.modifiers, cx);
                },
            ))
            .capture_any_mouse_down(
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, cx| {
                    this.ptt_focused(crate::ptt::mouse_vk(event.button), true, cx);
                }),
            )
            .capture_any_mouse_up(cx.listener(|this, event: &gpui_kit::MouseUpEvent, _, cx| {
                this.ptt_focused(crate::ptt::mouse_vk(event.button), false, cx);
            }))
            // Each press starts with nothing closed by it. Captured here, before the popups' own
            // "pressed outside" listeners and before any element could stop it. A popup closed
            // some other way (Escape, an entry chosen) is forgotten at the next press too.
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.dismissed_by_press = None))
            // After any element has seen the release: it bubbles from them up to here.
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, _, _, _| this.right_pressed = None),
            )
            .on_mouse_up_out(
                MouseButton::Right,
                cx.listener(|this, _, _, _| this.right_pressed = None),
            )
            .when(resizing, |d| {
                d.cursor_col_resize()
                    .on_mouse_move(
                        cx.listener(|this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                            this.resize_to(event.position.x.as_f32(), cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_resize(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_resize(cx)),
                    )
            })
            .child(self.smooth_scroll.catcher())
            .children(self.media_scrub_catcher(cx))
            .children(self.selection_catcher(cx))
            .children(self.code_scroll_catcher(cx))
            // Any press lets go of the video Space plays and pauses; a press on a video takes it
            // again when it is let go (its click).
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.media.focused = None))
            // The text cursor: while selecting, and over letters of selectable text (#2).
            .on_mouse_move(
                cx.listener(|this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                    let over = this.selection.over_text(event.position);
                    if over != this.pointer_over_text {
                        this.pointer_over_text = over;
                        cx.notify();
                    }
                }),
            )
            .when(self.selection.dragging() || self.pointer_over_text, |d| {
                d.cursor_text()
            })
            .when(on_right, |d| d.flex_row_reverse())
            .child(left)
            .child(body)
            .children(self.render_modals(cx))
            .children(self.render_menu())
            .child(self.redraw_waker(cx))
            .children(first_frame.then(|| self.first_paint_marker()));
        // Desktops that leave the title bar to the app (GNOME on Wayland) get Hermes' own.
        let shell = cx.entity().downgrade();
        let on_close = move |window: &mut Window, cx: &mut gpui_kit::App| {
            let close = shell
                .update(cx, |this, cx| this.close_requested(window, cx))
                .unwrap_or(true);
            if close {
                window.remove_window();
            }
        };
        crate::csd::frame(root.into_any_element(), &self.title, on_close, window)
    }
}

impl Shell {
    /// Drawn last: by its paint every picture of this frame has said when it changes next (the
    /// chat's rows are built during layout, after `render`). One timer then draws the window
    /// again at the earliest of those moments, instead of on every screen refresh (#60).
    /// Says in the log when the first frame is painted: the window shows something.
    pub(super) fn first_paint_marker(&self) -> AnyElement {
        let launched = self.launched;
        gpui_kit::canvas(
            |_, _, _| {},
            move |_, (), _, _| {
                tracing::info!(
                    elapsed_ms = launched.elapsed().as_millis(),
                    "first frame painted"
                );
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    pub(super) fn redraw_waker(&self, cx: &mut Context<Self>) -> AnyElement {
        let shell = cx.entity().downgrade();
        let pending = self.redraw_at.clone();
        gpui_kit::canvas(
            |_, _, _| {},
            move |_, (), _, cx| {
                let Some(at) = crate::images::take_wake() else {
                    return;
                };
                // A timer for this moment or an earlier one waits already.
                if pending.get().is_some_and(|p| p <= at) {
                    return;
                }
                pending.set(Some(at));
                let wait = at.saturating_duration_since(std::time::Instant::now());
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(wait).await;
                    if pending.get() == Some(at) {
                        pending.set(None);
                        let _ = shell.update(cx, |_, cx| cx.notify());
                    }
                })
                .detach();
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }
}

impl Shell {
    /// The current page's footer (the message box), drawn outside the page's fade: going from
    /// one chat to another it stays where it is and only its contents change. It fades only when
    /// a page change also changes its kind; then the old one fades out over it as the page does.
    fn render_page_footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::AnimationExt as _;
        let page = self.page.clone();
        let footer = self.render_footer(&page, cx);
        let kind = footer.as_ref().map(|(kind, _)| *kind);
        if self.footer_seen != self.page_serial {
            self.footer_seen = self.page_serial;
            if kind != self.footer_kind {
                self.footer_serial += 1;
                self.footer_leaving = self.footer_kind.and(self.leaving.clone());
            }
        }
        self.footer_kind = kind;
        if self.footer_leaving.as_ref().map(|(_, s)| *s) != self.leaving.as_ref().map(|(_, s)| *s) {
            self.footer_leaving = None;
        }
        let old = self
            .footer_leaving
            .clone()
            .and_then(|(page, serial)| Some((self.render_footer(&page, cx)?.1, serial)))
            .map(|(old, serial)| {
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .child(old)
                    .with_animation(
                        gpui_kit::SharedString::from(format!("footer-out-{serial}")),
                        gpui_kit::Animation::new(theme::page_out()),
                        |d, t| d.opacity(1. - t),
                    )
            });
        let (out, into) = (theme::page_out(), theme::page_in());
        let wait = out.as_secs_f32() / (out + into).as_secs_f32().max(f32::EPSILON);
        div()
            .relative()
            .flex_shrink_0()
            .w_full()
            .children(old)
            .children(footer.map(|(_, footer)| {
                div().w_full().child(footer).with_animation(
                    gpui_kit::SharedString::from(format!("footer-in-{}", self.footer_serial)),
                    gpui_kit::Animation::new(out + into),
                    move |d, t| {
                        let t = ((t - wait) / (1. - wait)).clamp(0., 1.);
                        d.opacity(1. - (1. - t).powi(3))
                    },
                )
            }))
            .into_any_element()
    }
}
