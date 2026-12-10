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
        let key = SharedString::from(format!("{id:?}-fill"));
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
}
