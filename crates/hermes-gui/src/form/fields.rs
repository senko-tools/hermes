//! Building a form's fields: text, passwords, choices and checks.

use super::*;

/// Builds the fields of a form: text fields need the window.
pub(super) struct Fields<'a, 'b> {
    pub(super) form: Form,
    pub(super) window: &'a mut Window,
    pub(super) cx: &'a mut Context<'b, Shell>,
}

impl Fields<'_, '_> {
    pub(super) fn text(self, label: &str, placeholder: &str, value: impl Into<String>) -> Self {
        self.input(label, "", placeholder, value.into(), false)
    }

    pub(super) fn text_hint(
        self,
        label: &str,
        hint: &str,
        placeholder: &str,
        value: impl Into<String>,
    ) -> Self {
        self.input(label, hint, placeholder, value.into(), false)
    }

    /// A day with a calendar under it, which opens at the month of `value`.
    pub(super) fn date(self, label: &str, value: impl Into<String>, page: (i64, u32)) -> Self {
        let mut this = self.input(label, "", "2026-11-19", value.into(), false);
        if let Some(Field::Text { label, hint, input }) = this.form.fields.pop() {
            this.form.fields.push(Field::Date {
                label,
                hint,
                input,
                page,
            });
        }
        this
    }

    pub(super) fn password(self, label: &str) -> Self {
        self.input(label, "", "", String::new(), true)
    }

    pub(super) fn input(
        mut self,
        label: &str,
        hint: &str,
        placeholder: &str,
        value: String,
        secure: bool,
    ) -> Self {
        let placeholder = placeholder.to_owned();
        let input = self.cx.new(|cx| {
            let mut state = InputState::new(self.window, cx)
                .placeholder(placeholder)
                .masked(secure);
            state.set_value(value, self.window, cx);
            state
        });
        let subscription = self.cx.subscribe_in(
            &input,
            self.window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.submit_form(window, cx),
                InputEvent::Change => {
                    if let Some(form) = &mut this.form {
                        form.error = None;
                    }
                    this.grow_poll_form(window, cx);
                }
                _ => {}
            },
        );
        self.form._inputs.push(subscription);
        self.form.fields.push(Field::Text {
            label: label.to_owned(),
            hint: hint.to_owned(),
            input,
        });
        self
    }

    pub(super) fn choice(self, label: &str, hint: &str, options: &[&str], selected: &str) -> Self {
        let index = options.iter().position(|o| *o == selected).unwrap_or(0);
        self.choice_at(label, hint, options, index)
    }

    pub(super) fn choice_at(
        mut self,
        label: &str,
        hint: &str,
        options: &[&str],
        selected: usize,
    ) -> Self {
        self.form.fields.push(Field::Choice {
            label: label.to_owned(),
            hint: hint.to_owned(),
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            selected,
        });
        self
    }

    pub(super) fn check(mut self, label: &str, hint: &str, value: bool) -> Self {
        self.form.fields.push(Field::Check {
            label: label.to_owned(),
            hint: hint.to_owned(),
            value,
        });
        self
    }
}

impl Shell {
    pub(super) fn fields<'a, 'b>(
        form: Form,
        window: &'a mut Window,
        cx: &'a mut Context<'b, Shell>,
    ) -> Fields<'a, 'b> {
        Fields { form, window, cx }
    }

    /// `Fields::open` needs the entity, which is being updated; this sets it directly.
    pub(super) fn finish(&mut self, fields: Fields<'_, '_>) {
        let Fields { form, window, cx } = fields;
        if let Some(Field::Text { input, .. }) =
            form.fields.iter().find(|f| matches!(f, Field::Text { .. }))
        {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.cancel_closing("form");
        self.form = Some(form);
        cx.notify();
    }
}
