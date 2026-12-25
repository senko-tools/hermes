//! Drawing a form.

use super::*;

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

impl Shell {
    pub fn render_form(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.form.as_ref()?;
        let mut content: Vec<AnyElement> = vec![heading(form.title.clone()).into_any_element()];
        if !form.text.is_empty() {
            content.push(paragraph(form.text.clone()).into_any_element());
        }
        let fields: Vec<AnyElement> = (form.fields.iter().enumerate())
            .map(|(i, field)| render_field(self, i, field, cx))
            .collect();
        if matches!(form.purpose, Purpose::BotReads { .. }) {
            // A server can have many channels.
            content.push(
                div()
                    .id("form-fields")
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .children(fields)
                    .into_any_element(),
            );
        } else {
            content.extend(fields);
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
