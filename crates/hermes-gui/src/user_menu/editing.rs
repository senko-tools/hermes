//! Changing my own card in place: its texts, pictures and status, with their pencils.

use super::*;
use crate::ui::Named as _;

/// An input in place of a text of my card, without a box of its own, in the text's size and
/// as tall as its lines: what is being changed stays where it was and looks the same.
pub(super) fn field_input(input: &FieldInput, size: Pixels, bold: bool) -> AnyElement {
    let line = gpui_kit::relative(LINE);
    match input {
        FieldInput::Line(input) => Styled::h(Input::new(input).appearance(false), size * LINE)
            .px_0()
            .py_0()
            .text_size(size)
            .line_height(line)
            .when(bold, |i| i.font_weight(FontWeight::BOLD))
            .into_any_element(),
        FieldInput::Area(input) => div()
            .mx(px(-AREA_INSET))
            .child(
                Textarea::new(input)
                    .xsmall()
                    .appearance(false)
                    .text_size(size)
                    .line_height(line),
            )
            .into_any_element(),
    }
}

/// A small round pencil that shows over a picture of my card while the pointer is on it (`on`).
pub(super) fn pencil_badge(key: &'static str, on: bool) -> impl IntoElement {
    crate::ui::fade_on(
        div()
            .size(px(22.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::sidebar())
            .child(crate::assets::icon(
                crate::assets::PENCIL,
                12.,
                theme::text(),
            )),
        key,
        on,
    )
}

/// Notes where its parent (a part of my card) is painted, for its menu to open beside it.
pub(super) fn note_part(
    parts: Rc<RefCell<HashMap<ProfilePart, Bounds<Pixels>>>>,
    part: ProfilePart,
) -> AnyElement {
    gpui_kit::canvas(
        move |bounds, _, _| {
            parts.borrow_mut().insert(part, bounds);
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .into_any_element()
}

/// The menu of my banner (`banner`) or picture: change it, or remove it when one is `set`.
pub(super) fn picture_lines(inst: InstanceId, banner: bool, set: bool) -> Vec<Line> {
    let pick = inst.clone();
    let mut lines = vec![run_line("Change image", move |this, _, cx| {
        let purpose = if banner {
            crate::crop::CropFor::Banner(pick.clone())
        } else {
            crate::crop::CropFor::Avatar(pick.clone())
        };
        this.pick_picture(purpose, cx);
    })];
    if set {
        lines.push(Line::Item {
            label: "Remove image".into(),
            checked: false,
            danger: true,
            dot: None,
            run: Rc::new(move |this, _, cx| {
                let req = if banner {
                    UpdateMeRequest {
                        banner_id: Some(None),
                        ..UpdateMeRequest::default()
                    }
                } else {
                    UpdateMeRequest {
                        avatar_id: Some(None),
                        ..UpdateMeRequest::default()
                    }
                };
                this.call_status(
                    &inst,
                    if banner {
                        "Banner removed"
                    } else {
                        "Avatar removed"
                    },
                    move |r| async move { r.update_me(&req).await },
                    cx,
                );
            }),
        });
    }
    lines
}

impl Shell {
    /// Starts editing `field` of my profile on the open card: an input in its place, saved on
    /// Enter or when it loses focus.
    pub(super) fn edit_profile_field(
        &mut self,
        field: ProfileField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_profile_field(cx);
        let Some(card) = &self.profile else { return };
        let (current, username) = {
            let store = self.core.store();
            let me = store
                .instance(&card.inst)
                .and_then(|s| s.me.as_ref().map(|m| m.user.clone()));
            let username = me.as_ref().map(|u| u.username.clone()).unwrap_or_default();
            let current = match field {
                ProfileField::Name => me.and_then(|u| u.display_name),
                ProfileField::Status => me.and_then(|u| u.status_text),
                ProfileField::Bio => card.bio.clone(),
            }
            .unwrap_or_default();
            (current, username)
        };
        let (input, events) = if field == ProfileField::Bio {
            let input = cx.new(|cx| {
                let mut state = TextareaState::new(window, cx)
                    .auto_grow(1, 8)
                    .submit_on_enter(true);
                state.set_value(current, window, cx);
                state
            });
            let events = cx.subscribe_in(&input, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { shift: false, .. } | InputEvent::Blur => {
                    this.save_profile_field(cx);
                }
                _ => {}
            });
            // The caret at the end, where one goes on writing.
            input.update(cx, |input, cx| {
                let end = input.text().offset_to_position(input.value().len());
                input.set_cursor_position(end, window, cx);
            });
            (FieldInput::Area(input), events)
        } else {
            // An empty name falls back to the username: it shows dimmed while there is none.
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx);
                if field == ProfileField::Name {
                    state = state.placeholder(username);
                }
                state.set_value(current, window, cx);
                state
            });
            let events = cx.subscribe_in(&input, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.save_profile_field(cx);
                }
            });
            // The caret at the end, where one goes on writing.
            input.update(cx, |input, cx| {
                let end = input.text().offset_to_position(input.value().len());
                input.set_cursor_position(end, window, cx);
            });
            (FieldInput::Line(input), events)
        };
        if let Some(card) = &mut self.profile {
            card.field = Some(FieldEdit {
                field,
                input,
                _events: events,
            });
        }
        cx.notify();
    }

    /// Stops editing a text of my card without saving it (Escape). `false` if none was.
    pub fn cancel_profile_field(&mut self, cx: &mut Context<Self>) -> bool {
        let edited = self.profile.as_mut().and_then(|c| c.field.take()).is_some();
        if edited {
            cx.notify();
        }
        edited
    }

    /// Saves the text being edited on my card, when it changed: one request for that field.
    pub(super) fn save_profile_field(&mut self, cx: &mut Context<Self>) {
        let Some(card) = &mut self.profile else {
            return;
        };
        let Some(edit) = card.field.take() else {
            return;
        };
        cx.notify();
        let text = edit.input.value(cx).trim().to_owned();
        let inst = card.inst.clone();
        if text.chars().count() > edit.field.max_chars() {
            self.error(
                format!(
                    "that is too long: at most {} characters",
                    edit.field.max_chars()
                ),
                cx,
            );
            return;
        }
        let value = (!text.is_empty()).then_some(text);
        let current = {
            let store = self.core.store();
            let me = store
                .instance(&inst)
                .and_then(|s| s.me.as_ref().map(|m| m.user.clone()));
            match edit.field {
                ProfileField::Name => me.and_then(|u| u.display_name),
                ProfileField::Status => me.and_then(|u| u.status_text),
                ProfileField::Bio => card.bio.clone(),
            }
            .filter(|t| !t.is_empty())
        };
        if value == current {
            return;
        }
        let mut req = UpdateMeRequest::default();
        match edit.field {
            ProfileField::Name => req.display_name = Some(value),
            ProfileField::Status => req.status_text = Some(value),
            ProfileField::Bio => {
                // The card shows it at once; the server's answer does not carry it.
                card.bio = value.clone();
                if let Some(FetchedProfile::Ready { bio, .. }) =
                    self.profile_cache.get_mut(&(inst.clone(), card.user))
                {
                    bio.clone_from(&value);
                }
                req.bio = Some(value);
            }
        }
        self.call_status(
            &inst,
            "Profile saved",
            move |r| async move { r.update_me(&req).await },
            cx,
        );
    }

    /// Opens the menu of `part` of my card (clicked at `position`) beside it.
    pub(super) fn open_part_menu(
        &mut self,
        part: ProfilePart,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_profile_field(cx);
        let Some(card) = &self.profile else { return };
        let inst = card.inst.clone();
        // The banner is as wide as the card: its menu opens at the pointer, not beside it.
        let trigger = card
            .parts
            .borrow()
            .get(&part)
            .copied()
            .filter(|_| part != ProfilePart::Banner)
            .unwrap_or_else(|| crate::modal::PopupFrom::point(position).trigger);
        let lines = match part {
            ProfilePart::Banner | ProfilePart::Avatar => {
                let banner = part == ProfilePart::Banner;
                let set = {
                    let store = self.core.store();
                    store
                        .instance(&inst)
                        .and_then(|s| s.me.as_ref().map(|m| m.user.clone()))
                        .is_some_and(|u| {
                            if banner {
                                u.banner.is_some()
                            } else {
                                u.avatar.is_some()
                            }
                        })
                };
                picture_lines(inst, banner, set)
            }
            ProfilePart::Presence => {
                let mut lines = presence_lines(self.core.presence());
                if self.several_accounts() {
                    lines.push(Line::Separator);
                    lines.push(Line::Submenu {
                        label: "Only for this account".into(),
                        lines: own_presence_lines(&inst, self.core.own_presence(&inst)),
                    });
                }
                lines
            }
        };
        self.open_lines(
            crate::modal::PopupKey::ProfilePart(part),
            lines,
            position,
            trigger,
            window,
            cx,
        );
    }

    /// A text of my card as it shows (`shown`), with a pencil after it under the pointer; a
    /// click turns it into an input in its place. `fill`: it takes the whole width (text that
    /// wraps), else only its own.
    pub(super) fn editable_text(
        &self,
        field: ProfileField,
        shown: AnyElement,
        fill: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = SharedString::from(format!("profile-text-{field:?}"));
        let hot = self.is_hovered(&key);
        div()
            .id(key.clone())
            .named(
                gpui_kit::Role::Button,
                format!("Change your {}", field.words()),
            )
            .map(|d| crate::ui::quiet_tab_stop(d, self, &key.clone(), cx))
            .on_hover(self.track_hover(key.clone(), cx))
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .when(fill, |d| d.flex_1())
            .cursor_text()
            .child(div().min_w_0().when(fill, |d| d.flex_1()).child(shown))
            .child(crate::ui::fade_on(
                crate::assets::icon(crate::assets::PENCIL, 12., theme::text_tertiary()),
                format!("{key}-pencil"),
                hot,
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.edit_profile_field(field, window, cx);
            }))
            .into_any_element()
    }

    /// A plain text link (like a link on a web page) that starts writing `field` of my card.
    pub(super) fn add_link(
        &self,
        field: ProfileField,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(SharedString::from(format!("profile-add-{field:?}")))
            .named(gpui_kit::Role::Button, label)
            .map(|d| {
                crate::ui::quiet_tab_stop(
                    d,
                    self,
                    &SharedString::from(format!("profile-add-{field:?}")),
                    cx,
                )
            })
            .flex_shrink_0()
            .cursor_pointer()
            .text_size(theme::caption_size())
            .text_color(theme::accent())
            .hover(|d| d.underline())
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.edit_profile_field(field, window, cx);
            }))
            .into_any_element()
    }
}
