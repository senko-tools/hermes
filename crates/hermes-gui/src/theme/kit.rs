//! Giving the kit's widgets (inputs, dropdowns, menus) the theme's colours.

use super::*;

/// How long the caret is shown, then hidden, while it blinks (the kit's default).
const CARET_BLINK: std::time::Duration = std::time::Duration::from_millis(500);
/// How long after the last key, click or focus the caret keeps blinking.
const CARET_BLINK_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// Colours the kit's own widgets (buttons, inputs, menus, sliders) from the active theme.
pub fn apply_to_kit(cx: &mut gpui_kit::App) {
    use gpui_kit::component::Theme as KitTheme;
    let (primary, primary_hover, primary_text) = with(|a| {
        (
            a.theme.buttons.primary.background.0,
            a.theme.buttons.primary.background_hover.0,
            a.theme.buttons.primary.text.0,
        )
    });
    let (secondary, secondary_hover, secondary_text) = with(|a| {
        (
            a.theme.buttons.secondary.background.0,
            a.theme.buttons.secondary.background_hover.0,
            a.theme.buttons.secondary.text.0,
        )
    });
    let (danger_bg, danger_hover, danger_text) = with(|a| {
        (
            a.theme.buttons.danger.background.0,
            a.theme.buttons.danger.background_hover.0,
            a.theme.buttons.danger.text.0,
        )
    });
    let theme = KitTheme::global_mut(cx);
    theme.font_family = font();
    theme.font_size = body_size();
    theme.mono_font_family = mono_font();
    theme.background = background().into();
    theme.foreground = text().into();
    theme.primary = primary.into();
    theme.primary_hover = primary_hover.into();
    theme.primary_active = primary_hover.into();
    theme.primary_foreground = primary_text.into();
    theme.secondary = secondary.into();
    theme.secondary_hover = secondary_hover.into();
    theme.secondary_active = secondary_hover.into();
    theme.secondary_foreground = secondary_text.into();
    // Buttons read these token copies, not the plain colours below.
    let token = |color: Rgba| gpui_kit::Hsla::from(color).into();
    theme.tokens.button = token(secondary);
    theme.tokens.button_hover = token(secondary_hover);
    theme.tokens.button_active = token(secondary_hover);
    theme.tokens.button_secondary = token(secondary);
    theme.tokens.button_secondary_hover = token(secondary_hover);
    theme.tokens.button_secondary_active = token(secondary_hover);
    theme.tokens.slider_bar = token(accent());
    theme.tokens.slider_thumb = token(text());
    theme.button_foreground = secondary_text.into();
    theme.button_secondary_foreground = secondary_text.into();
    theme.tokens.button_primary = token(primary);
    theme.tokens.button_primary_hover = token(primary_hover);
    theme.tokens.button_primary_active = token(primary_hover);
    theme.tokens.button_danger = token(danger_bg);
    theme.tokens.button_danger_hover = token(danger_hover);
    theme.tokens.button_danger_active = token(danger_hover);
    theme.button_primary = primary.into();
    theme.button_primary_hover = primary_hover.into();
    theme.button_primary_active = primary_hover.into();
    theme.button_primary_foreground = primary_text.into();
    theme.button_danger = danger_bg.into();
    theme.button_danger_hover = danger_hover.into();
    theme.button_danger_active = danger_hover.into();
    theme.button_danger_foreground = danger_text.into();
    theme.danger = danger_bg.into();
    theme.danger_hover = danger_hover.into();
    theme.danger_active = danger_hover.into();
    theme.danger_foreground = danger_text.into();
    theme.muted = raised().into();
    theme.muted_foreground = text_tertiary().into();
    theme.accent = selected().into();
    // The text of a menu's marked entry: the same to the eye, but not the same value, which is how
    // `menu.rs` knows which one to read out.
    theme.accent_foreground = marked_text();
    theme.border = border().into();
    theme.input = border().into();
    theme.ring = with(|a| a.theme.accent.focus.0).into();
    theme.selection = accent_soft().into();
    theme.popover = overlay().into();
    theme.popover_foreground = text().into();
    theme.caret = text().into();
    // The caret stops blinking (and stays shown) once the box has been left alone for a while,
    // as in GTK: every blink is a frame, and an idle window should draw none (#103).
    theme.cursor_blink = gpui_kit::component::input::CursorBlink::blinking(CARET_BLINK)
        .with_idle_timeout(CARET_BLINK_FOR);
    // Switches, checkboxes and radio buttons read `tokens.primary`, the dropdowns' rows the list
    // tokens. Left alone they keep the kit's own black and white.
    theme.switch = control_track().into();
    theme.switch_thumb = text().into();
    theme.list_hover = selected().into();
    theme.list_active = accent_soft().into();
    theme.list_active_border = accent().into();
    theme.list.active_highlight = true;
    theme.tokens.primary = token(accent());
    theme.tokens.primary_hover = token(with(|a| a.theme.accent.highlight.0));
    theme.tokens.primary_active = token(with(|a| a.theme.accent.highlight.0));
    theme.tokens.switch = token(control_track());
    theme.tokens.switch_thumb = token(text());
    // The dropdowns' panels are `overlay`, the same as `hover` in some themes: `selected` shows.
    theme.tokens.list_hover = token(selected());
    theme.tokens.list_active = token(accent_soft());
    theme.tokens.background = token(background());
    theme.tokens.popover = token(overlay());
    theme.tokens.muted = token(raised());
    theme.tokens.accent = token(selected());
    KitTheme::sync_base(cx);
}

/// See `accent_foreground` above.
pub fn marked_text() -> gpui_kit::Hsla {
    let mut color: gpui_kit::Hsla = text().into();
    color.a = 0.999;
    color
}
