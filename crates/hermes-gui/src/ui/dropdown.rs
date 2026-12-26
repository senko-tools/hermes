//! Dropdowns.

use super::*;

/// How wide a [`dropdown`] is, by what it holds.
#[derive(Debug, Clone, Copy)]
pub enum DropWidth {
    /// Fonts, themes, account names.
    Medium,
    /// Device and screen names.
    Wide,
}

/// A field showing the current value with a chevron, opening the list of options: for many
/// options or long names. `name` says what it chooses, for screen readers. Wraps the kit's `Select` at the family's height.
pub fn dropdown<D>(
    name: impl Into<SharedString>,
    state: &gpui_kit::Entity<gpui_kit::component::select::SelectState<D>>,
    width: DropWidth,
) -> gpui_kit::Div
where
    D: gpui_kit::component::select::SelectDelegate + 'static,
{
    let w = match width {
        DropWidth::Medium => 220.,
        DropWidth::Wide => 300.,
    };
    div().w(px(w)).max_w_full().flex_shrink_0().child(
        gpui_kit::component::select::Select::new(state)
            .h(control_h())
            .text_size(theme::secondary_size())
            .cursor_pointer()
            .accessibility_label(name),
    )
}
