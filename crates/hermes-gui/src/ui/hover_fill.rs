//! A background that fades in under the pointer and back out: what gpui's `.hover(|d| d.bg(..))`
//! does, without the snap.

use gpui_kit::{Rgba, Stateful};

use super::*;

pub trait HoverFill: Sized {
    /// Fills the element with `color` while the pointer is over it, on the hover spring both
    /// ways. Call it before the element's children (the fill is drawn under them) and after
    /// its corners are set (the fill takes the same ones). It notes the hover itself, so the
    /// element must have no `on_hover` of its own.
    fn hover_fill(self, shell: &Shell, color: impl Into<Rgba>, cx: &Context<Shell>) -> Self;
}

impl HoverFill for Stateful<gpui_kit::Div> {
    fn hover_fill(mut self, shell: &Shell, color: impl Into<Rgba>, cx: &Context<Shell>) -> Self {
        let color = color.into();
        let id = self
            .interactivity()
            .element_id
            .clone()
            .expect("hover_fill needs an element with an id");
        let key = fill_key(&id);
        let radii = self.style().corner_radii.clone();
        if self.style().position.is_none() {
            self = self.relative();
        }
        let mut layer = div().absolute().inset_0();
        layer.style().corner_radii = radii;
        let to = if shell.is_hovered(&key) { 1. } else { 0. };
        self.on_hover(shell.track_hover(key.clone(), cx))
            .child(layer.with_spring(key, spring(to), move |d, t| {
                d.bg(theme::alpha(color, t.clamp(0., 1.)))
            }))
    }
}

/// The hover key [`HoverFill::hover_fill`] notes for the element `id`, for children that
/// follow the same hover (a label that brightens with the fill).
pub fn fill_key(id: &gpui_kit::ElementId) -> SharedString {
    SharedString::from(format!("{id:?}-fill"))
}

/// Springs `element`'s text (or icon) colour from `rest` to `to` while `on`, and back on the
/// hover spring: a text-colour hover that fades both ways. Wrap it last in its chain.
pub fn tint<E: Styled + IntoElement + 'static>(
    element: E,
    key: impl Into<SharedString>,
    on: bool,
    rest: Rgba,
    to: Rgba,
) -> gpui_kit::SpringAnimationElement<E> {
    element.with_spring(key.into(), spring(if on { 1. } else { 0. }), move |e, t| {
        let t = t.clamp(0., 1.);
        e.when(t > 0.001, |e| e.text_color(theme::mix(rest, to, t)))
    })
}

/// `element` shows while `on` (its parent is under the pointer), fading in and out on the hover
/// spring: a pencil or a shade that only shows under the pointer.
pub fn fade_on<E: Styled + IntoElement + 'static>(
    element: E,
    key: impl Into<SharedString>,
    on: bool,
) -> gpui_kit::SpringAnimationElement<E> {
    element.with_spring(key.into(), spring(if on { 1. } else { 0. }), |e, t| {
        e.opacity(t.clamp(0., 1.))
    })
}

#[cfg(test)]
mod tests {
    /// Background hovers fade both ways through `hover_fill`. These few cannot reach the shell
    /// yet (notices, media overlays, the updater's own window, a channel row's lit fill).
    const ALLOWED: [&str; 5] = [
        "notice.rs",
        "cards.rs",
        "updater_window.rs",
        "sidebar.rs",
        "hover_fill.rs",
    ];

    #[test]
    fn background_hovers_fade_out_too() {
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
                if !name.ends_with(".rs") || ALLOWED.contains(&name.as_str()) {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    if line.contains(".hover(") && line.contains("d.bg(") {
                        found.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
        assert!(found.is_empty(), "use ui::HoverFill instead: {found:#?}");
    }

    /// Text and border colours, and what shows under the pointer, spring both ways too
    /// (`ui::tint`, `ui::fade_on`, `Shell::track_hover`).
    #[test]
    fn colour_hovers_fade_out_too() {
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
                if !name.ends_with(".rs") || name == "hover_fill.rs" {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    // (Not the other guard's own pattern.)
                    let hover = (line.contains(".hover(") || line.contains("group_hover("))
                        && !line.contains("line.contains(");
                    let snaps = line.contains("text_color(")
                        || line.contains("border_color(")
                        || line.contains("opacity(");
                    if hover && snaps {
                        found.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "use ui::tint and track_hover instead: {found:#?}"
        );
    }
}
