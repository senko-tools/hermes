//! Drawing a form.

use super::*;
use crate::ui::HoverFill as _;
use crate::ui::Named as _;

pub(super) fn render_field(
    shell: &Shell,
    i: usize,
    field: &Field,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let hint_line = |hint: &str| {
        (!hint.is_empty()).then(|| {
            div()
                .text_size(theme::caption_size())
                .text_color(theme::text_tertiary())
                .child(SharedString::from(hint.to_owned()))
        })
    };
    let name_line = |name: &str| {
        div()
            .text_size(theme::secondary_size())
            .text_color(theme::text_secondary())
            .child(SharedString::from(name.to_owned()))
    };
    let column = div().flex().flex_col().gap(px(6.));
    match field {
        Field::Text { label, hint, input } => crate::ui::TextField::new(input)
            .label(SharedString::from(label.clone()))
            .hint(SharedString::from(hint.clone()))
            .large()
            .render(shell, cx)
            .into_any_element(),
        Field::Date {
            label,
            hint,
            input,
            page,
        } => column
            .child(
                crate::ui::TextField::new(input)
                    .label(SharedString::from(label.clone()))
                    .hint(SharedString::from(hint.clone()))
                    .large()
                    .render(shell, cx),
            )
            .child(calendar(shell, i, *page, input, cx))
            .into_any_element(),
        Field::Choice {
            label,
            hint,
            options,
            selected,
        } => {
            let pick =
                move |this: &mut Shell, n: usize, _: &mut Window, cx: &mut Context<Shell>| {
                    if let Some(Field::Choice { selected, .. }) =
                        this.form.as_mut().and_then(|f| f.fields.get_mut(i))
                    {
                        *selected = n;
                    }
                    cx.notify();
                };
            // A few short ones side by side in a track; more stack as a radio list.
            let id = SharedString::from(format!("form-{i}"));
            let picker = if options.len() <= 4 {
                crate::ui::segmented(
                    shell,
                    id,
                    options
                        .iter()
                        .map(|o| crate::ui::Segment::new(o.clone()))
                        .collect(),
                    Some(*selected),
                    true,
                    pick,
                    cx,
                )
                .into_any_element()
            } else {
                crate::ui::radio_list(
                    shell,
                    id,
                    options
                        .iter()
                        .map(|o| (SharedString::from(o.clone()), None))
                        .collect(),
                    Some(*selected),
                    pick,
                    cx,
                )
                .into_any_element()
            };
            column
                .child(name_line(label))
                .child(div().flex().child(picker))
                .children(hint_line(hint))
                .into_any_element()
        }
        Field::Check { label, hint, value } => column
            .child(
                Checkbox::new(SharedString::from(format!("form-check-{i}")))
                    .cursor_pointer()
                    .label(SharedString::from(label.clone()))
                    .checked(*value)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        if let Some(Field::Check { value, .. }) =
                            this.form.as_mut().and_then(|f| f.fields.get_mut(i))
                        {
                            *value = *checked;
                        }
                        cx.notify();
                    })),
            )
            .children(hint_line(hint))
            .into_any_element(),
    }
}

/// A month to pick a day from. Days yet to come can't be picked.
fn calendar(
    shell: &Shell,
    field: usize,
    page: (i64, u32),
    input: &gpui_kit::Entity<InputState>,
    cx: &mut Context<Shell>,
) -> AnyElement {
    use hermes_client_core::time;
    const CELL: f32 = 32.;
    let (year, month) = page;
    let (title, before, days) = time::month_page(year, month);
    let now = hermes_client_core::now_ms();
    let today = time::format(now, "%Y-%m-%d", shell.utc_offset);
    let this_month = time::month_of(now, shell.utc_offset);
    let chosen = input.read(cx).value().trim().to_owned();
    let turn = |id: &'static str, label: &'static str, by: i64, cx: &mut Context<Shell>| {
        crate::ui::button(
            shell,
            id,
            label,
            ButtonKind::Secondary,
            true,
            move |this, _, cx| {
                if let Some(Field::Date { page, .. }) =
                    this.form.as_mut().and_then(|f| f.fields.get_mut(field))
                {
                    *page = time::shift_month(page.0, page.1, by);
                }
                cx.notify();
            },
            cx,
        )
    };
    let earlier = turn("calendar-earlier", "\u{2039}", -1, cx);
    let later = turn("calendar-later", "\u{203a}", 1, cx);
    let cell = || {
        div()
            .size(px(CELL))
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::secondary_size())
    };
    let names = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        .map(|day| cell().text_color(theme::text_tertiary()).child(day));
    let blank = (0..before).map(|_| cell());
    let mut picks = Vec::new();
    for day in 1..=days {
        let date = format!("{year:04}-{month:02}-{day:02}");
        // Written like this, dates sort as text.
        if date > today {
            picks.push(
                cell()
                    .text_color(theme::alpha(theme::text_tertiary(), 0.5))
                    .child(day.to_string())
                    .into_any_element(),
            );
            continue;
        }
        let (on, is_today) = (date == chosen, date == today);
        let input = input.clone();
        picks.push(
            cell()
                .id(("calendar-day", day as usize))
                .named(gpui_kit::Role::Button, date.clone())
                .map(|d| {
                    crate::ui::quiet_tab_stop(
                        d,
                        shell,
                        &SharedString::from(format!("calendar-day-{day}")),
                        cx,
                    )
                })
                .aria_selected(on)
                .rounded(theme::radius_small())
                .cursor_pointer()
                .when(on, |d| d.bg(theme::selected()))
                .when(!on, |d| d.hover_fill(shell, theme::hover(), cx))
                .when(is_today, |d| d.text_color(theme::accent()))
                .child(day.to_string())
                .on_click(cx.listener(move |_, _, window, cx| {
                    input.update(cx, |state, cx| state.set_value(date.clone(), window, cx));
                    cx.notify();
                }))
                .into_any_element(),
        );
    }
    div()
        .w(px(CELL * 7.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(earlier)
                .child(div().text_size(theme::secondary_size()).child(title))
                // Nothing was written after this month.
                .child(match page < this_month {
                    true => later.into_any_element(),
                    false => cell().into_any_element(),
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .children(names)
                .children(blank)
                .children(picks),
        )
        .into_any_element()
}

impl Shell {
    pub fn render_form(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.form.as_ref()?;
        let mut content: Vec<AnyElement> = vec![heading(form.title.clone()).into_any_element()];
        if !form.text.is_empty() {
            content.push(paragraph(form.text.clone()).into_any_element());
        }
        for (i, field) in form.fields.iter().enumerate() {
            if form.shows(i) {
                content.push(render_field(self, i, field, cx));
            }
        }
        if let Some(error) = &form.error {
            content.push(error_line(self, "form-error", error.clone(), cx).into_any_element());
        }
        let cancel = crate::ui::button(
            self,
            "form-cancel",
            "Cancel",
            ButtonKind::Secondary,
            true,
            |this, _, cx| {
                this.close_later("form", |s| s.form = None, cx);
                cx.notify();
            },
            cx,
        );
        let label = if form.busy {
            "Please wait…"
        } else {
            form.submit
        };
        // While busy it says so and does nothing.
        let submit = crate::ui::button(
            self,
            "form-submit",
            label,
            if form.danger {
                ButtonKind::Danger
            } else {
                ButtonKind::Primary
            },
            !form.busy,
            |this, window, cx| this.submit_form(window, cx),
            cx,
        );
        content.push(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(cancel)
                .child(submit)
                .into_any_element(),
        );
        Some(dialog(
            "form",
            480.,
            div().flex().flex_col().gap(px(14.)).children(content),
        ))
    }
}
