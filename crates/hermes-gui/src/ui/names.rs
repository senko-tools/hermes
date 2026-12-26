//! What a screen reader is told (round 70). gpui passes on every element that has an id and a
//! role; text that is only drawn is not passed on, so whatever matters is named here or by the
//! control itself. Names cost nothing while no screen reader runs: gpui skips them then.

use gpui_kit::{InteractiveElement, Role, StatefulInteractiveElement};

use super::*;

/// Naming things in one short call.
pub trait Named: StatefulInteractiveElement + Sized {
    /// What this is, and what it is called.
    fn named(self, role: Role, name: impl Into<SharedString>) -> Self {
        self.role(role).aria_label(name)
    }

    /// Says `text` when the pointer rests on it, and to a screen reader as its name.
    fn tip(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.aria_label(text.clone()).tooltip(crate::ui::tip(text))
    }

    /// Shown, but cannot be used now.
    fn unavailable(self, unavailable: bool) -> Self {
        if !unavailable {
            return self;
        }
        self.a11y_synthetic_children(|b| b.parent_node().set_disabled())
    }
}

impl<E: StatefulInteractiveElement> Named for E {}

/// `element`, whose text is `text`, as something to read.
pub fn said(
    element: gpui_kit::Div,
    text: impl Into<SharedString>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let text = text.into();
    element
        .id(SharedString::from(format!("said-{text}")))
        .role(Role::Label)
        // Plain text is a label's value, not its name.
        .aria_value(text)
}

/// `element` as a heading, which readers jump between.
pub fn headline(
    element: gpui_kit::Div,
    level: usize,
    text: impl Into<SharedString>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let text = text.into();
    element
        .id(SharedString::from(format!("heading-{text}")))
        .named(Role::Heading, text)
        .aria_level(level)
}

/// Read out by itself when `text` changes, whatever has the focus. It draws nothing.
pub fn announcer(
    id: &'static str,
    text: impl Into<SharedString>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .absolute()
        .size(gpui_kit::px(1.))
        .named(Role::Status, text)
        .a11y_synthetic_children(|b| {
            b.parent_node().set_live(gpui_kit::accesskit::Live::Polite);
        })
}

#[cfg(test)]
mod tests {
    /// What takes clicks only to close, or to keep them from what lies under it.
    const NOT_CONTROLS: [&str; 8] = [
        "\"command-bar-backdrop\"",
        "\"thread-root\"",
        "\"viewer-picture\"",
        "\"viewer\"",
        "\"popout\"",
        "id(\"volume\")",
        // A dialog's backdrop, and the share picker's.
        "id",
        "ID",
    ];

    /// A clickable element without a role does not exist for a screen reader. Looks at the
    /// builder lines above each `.on_click(` for an `.id(` without a name or role.
    #[test]
    fn what_can_be_clicked_has_a_name() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let lines: Vec<&str> = text.lines().collect();
                    for n in 0..lines.len() {
                        if let Some(id) = unnamed(&lines, n) {
                            found.push(format!("{}:{} {id}", path.display(), n + 1));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "name them with ui::Named: {found:#?}");
    }

    /// The id of the element whose `.on_click(` is on line `n`, when nothing names it.
    fn unnamed(lines: &[&str], n: usize) -> Option<String> {
        let line = lines[n];
        if !line.trim_start().starts_with(".on_click(") {
            return None;
        }
        let indent = |l: &str| l.len() - l.trim_start().len();
        let mut id = None;
        for above in lines[..n].iter().rev().filter(|l| !l.trim().is_empty()) {
            if indent(above) > indent(line) {
                continue;
            }
            if ["role(", "named(", ".tip(", "aria_label", "ui::"]
                .iter()
                .any(|name| above.contains(name))
            {
                return None;
            }
            if let Some(rest) = above.trim_start().strip_prefix(".id(") {
                id = Some(rest.trim_end_matches(')').to_owned());
            }
            if indent(above) < indent(line) {
                break;
            }
        }
        id.filter(|id| {
            !NOT_CONTROLS
                .iter()
                .any(|known| id == known.trim_end_matches(')'))
        })
    }
}
