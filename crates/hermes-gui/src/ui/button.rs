//! Buttons with a label.

use super::*;

/// What a [`button`] is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// The main action of a form or dialog: filled accent.
    Primary,
    /// "Change", "Test", "Reset": a subtle filled surface, a shade lighter under the pointer.
    Secondary,
    /// Delete, leave, log out: red text, filling red under the pointer.
    Danger,
}

/// A button with a label. Its colours spring under the pointer like every other control's.
/// Short for [`Button`] with its kind, enabled state and action.
#[allow(clippy::too_many_arguments)]
pub fn button(
    shell: &Shell,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    enabled: bool,
    action: impl Fn(&mut Shell, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    Button::new(id, label)
        .kind(kind)
        .enabled(enabled)
        .on_click(action)
        .render(shell, cx)
}

type ButtonAction = Box<dyn Fn(&mut Shell, &mut gpui_kit::Window, &mut Context<Shell>)>;

/// A button with a label, built up: `Button::new(id, "Save").primary().on_click(..)`, then
/// `.render(shell, cx)`. Every labelled button in the app is one of these, so they all look,
/// move and answer the keyboard the same way.
pub struct Button {
    id: SharedString,
    label: SharedString,
    kind: ButtonKind,
    enabled: bool,
    small: bool,
    full_width: bool,
    action: Option<ButtonAction>,
}

impl Button {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: ButtonKind::Secondary,
            enabled: true,
            small: false,
            full_width: false,
            action: None,
        }
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn primary(self) -> Self {
        self.kind(ButtonKind::Primary)
    }

    pub fn danger(self) -> Self {
        self.kind(ButtonKind::Danger)
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Greyed out and does nothing: while busy, say so in the label too ("Saving…").
    pub fn disabled(self, disabled: bool) -> Self {
        self.enabled(!disabled)
    }

    /// Lower and tighter, for rows and cards.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// As wide as what holds it.
    pub fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    pub fn on_click(
        mut self,
        action: impl Fn(&mut Shell, &mut gpui_kit::Window, &mut Context<Shell>) + 'static,
    ) -> Self {
        self.action = Some(Box::new(action));
        self
    }

    pub fn render(self, shell: &Shell, cx: &Context<Shell>) -> gpui_kit::Stateful<gpui_kit::Div> {
        let Self {
            id,
            label,
            kind,
            enabled,
            small,
            full_width,
            action,
        } = self;
        let hover = enabled && hovered(shell, &id);
        let shown = label.clone();
        let face = div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .h_full()
            .px(px(if small { 8. } else { 12. }))
            .rounded(theme::radius_small())
            .whitespace_nowrap()
            // A light line along the top edge, inside.
            .shadow(vec![shadow(0.07, true, 1., 0., true)])
            .with_spring(
                SharedString::from(format!("{id}-face")),
                spring(if hover { 1. } else { 0. }),
                move |d, t| {
                    let t = t.clamp(0., 1.);
                    let (bg, text) = button_colors(kind, t);
                    // An edge a shade lighter than the face, so it reads as a raised plate.
                    d.bg(bg)
                        .border_1()
                        .border_color(theme::mix(bg, text, 0.14))
                        .text_color(text)
                        .child(shown.clone())
                },
            );
        let el = div()
            .id(id.clone())
            .named(gpui_kit::Role::Button, label.clone())
            .unavailable(!enabled)
            .flex_shrink_0()
            .h(if small { px(24.) } else { control_h() })
            .when(full_width, |d| d.w_full())
            .rounded(theme::radius_small())
            .text_size(if small {
                theme::caption_size()
            } else {
                theme::secondary_size()
            })
            .when(enabled, |d| {
                d.shadow(vec![shadow(0.28, false, 1., 2., false)])
                    // Pressed, it sits flat: the shadow under it goes. Nothing moves.
                    .active(|s| s.shadow_none())
            })
            .child(face);
        let action = action.map(|f| act(cx, f));
        pressable(el, shell, &id, enabled, action, cx)
    }
}

/// A black or white shadow `y` px down: outside a raised control, or inside it (`inset`) for
/// the light line along its top edge.
fn shadow(alpha: f32, white: bool, y: f32, blur: f32, inset: bool) -> gpui_kit::BoxShadow {
    gpui_kit::BoxShadow {
        color: gpui_kit::hsla(0., 0., if white { 1. } else { 0. }, alpha),
        offset: gpui_kit::point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset,
    }
}

/// A button's fill and text at hover `t` (0 at rest, 1 under the pointer).
fn button_colors(kind: ButtonKind, t: f32) -> (gpui_kit::Rgba, gpui_kit::Rgba) {
    match kind {
        ButtonKind::Primary => (
            theme::mix(theme::button_primary(), theme::button_primary_hover(), t),
            theme::button_primary_text(),
        ),
        ButtonKind::Secondary => (
            theme::mix(
                theme::button_secondary(),
                theme::button_secondary_hover(),
                t,
            ),
            theme::button_secondary_text(),
        ),
        ButtonKind::Danger => (
            theme::mix(
                theme::alpha(theme::button_danger(), 0.12),
                theme::button_danger(),
                t,
            ),
            theme::mix(theme::danger(), theme::button_danger_text(), t),
        ),
    }
}
