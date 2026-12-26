//! A text box: the kit's input in our frame, whose focus ring fades in and out instead of
//! switching on, with the label, hint and error lines every form puts around it.

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::{AnyElement, Entity, Focusable as _};

use super::*;

/// `ui::TextField::new(&input).large().render(shell, cx)`.
pub struct TextField {
    input: Entity<InputState>,
    label: Option<SharedString>,
    hint: Option<SharedString>,
    large: bool,
    disabled: bool,
    cleanable: bool,
    prefix: Option<AnyElement>,
}

impl TextField {
    pub fn new(input: &Entity<InputState>) -> Self {
        Self {
            input: input.clone(),
            label: None,
            hint: None,
            large: false,
            disabled: false,
            cleanable: false,
            prefix: None,
        }
    }

    /// A name over the box.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// A quiet line under the box; an empty one is left out.
    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into()).filter(|h| !h.is_empty());
        self
    }

    /// The tall size, for dialogs.
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A small cross that empties it.
    pub fn cleanable(mut self) -> Self {
        self.cleanable = true;
        self
    }

    /// Something before the text inside the box (a search glass).
    pub fn prefix(mut self, prefix: impl IntoElement) -> Self {
        self.prefix = Some(prefix.into_any_element());
        self
    }

    pub fn render(self, shell: &Shell, cx: &Context<Shell>) -> gpui_kit::Div {
        let focus = self.input.read(cx).focus_handle(cx);
        let on = !self.disabled && shell.focus_holder.as_ref() == Some(&focus);
        let mut input = Input::new(&self.input)
            .focus_bordered(false)
            .disabled(self.disabled)
            .cleanable(self.cleanable);
        if self.large {
            input = input.large();
        }
        if let Some(name) = self.label.clone() {
            input = input.aria_label(name);
        }
        if let Some(prefix) = self.prefix {
            input = input.prefix(prefix);
        }
        let radius = cx.theme().radius;
        let ring = div()
            .absolute()
            .inset_0()
            .rounded(radius)
            .border_1()
            .border_color(theme::focus_ring());
        let field = div().relative().w_full().child(input).child(fade_on(
            ring,
            SharedString::from(format!("field-{}-ring", self.input.entity_id())),
            on,
        ));
        if self.label.is_none() && self.hint.is_none() {
            return field;
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(6.))
            .children(self.label.map(|label| {
                div()
                    .text_size(theme::secondary_size())
                    .text_color(theme::text_secondary())
                    .child(label)
            }))
            .child(field)
            .children(self.hint.map(|hint| {
                div()
                    .text_size(theme::caption_size())
                    .text_color(theme::text_tertiary())
                    .child(hint)
            }))
    }
}

#[cfg(test)]
mod tests {
    /// Every text box goes through `TextField`, so all focus rings fade. The profile card's
    /// in-place editing draws no box at all.
    #[test]
    fn text_boxes_are_text_fields() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if !name.ends_with(".rs")
                    || ["text_field.rs", "editing.rs"].contains(&name.as_str())
                {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    if line.contains(" Input::new(") || line.contains("(Input::new(") {
                        found.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
        assert!(found.is_empty(), "use ui::TextField instead: {found:#?}");
    }
}
