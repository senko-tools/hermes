//! Themes (PLAN.md section 15.5, extended in docs/DECISIONS.md): TOML files in
//! `<config dir>/themes/`, hot-reloaded, plus the built-ins. A user theme only needs the keys it
//! changes; the others come from `dark`, except the [`DERIVED`] sections, which a file that leaves
//! them out gets from its own older keys (so themes written before they existed look the same).
//!
//! Parts: `schema` (what a file holds), `load`, `motion`, `kit`; the sizes, fonts and colour
//! getters stay here.

use hermes_client_core::config::MotionSpeed;
use std::path::{Path, PathBuf};

use std::cell::RefCell;

use gpui_kit::{Pixels, Rgba, SharedString};
use hermes_client_core::proto::models::Status;
use serde::Deserialize;

mod kit;
pub use kit::marked_text;
mod load;
mod motion;
mod schema;
pub use kit::*;
pub use load::*;
pub use motion::*;
pub use schema::*;

pub const DEFAULT: &str = "dark";
pub const THEMES_DIR: &str = "themes";

/// Built-in themes: name and TOML text.
pub const BUILTIN: [(&str, &str); 4] = [
    ("dark", include_str!("../../assets/themes/dark.toml")),
    ("light", include_str!("../../assets/themes/light.toml")),
    (
        "high-contrast",
        include_str!("../../assets/themes/high-contrast.toml"),
    ),
    ("neko", include_str!("../../assets/themes/neko.toml")),
];

const TRANSPARENT: Rgba = Rgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};
const BLACK: Rgba = Rgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

/// `general.avatar_shape` is a squircle (a rounded square), not a circle.
static SQUIRCLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Follows `general.avatar_shape`.
pub fn set_avatar_shape(shape: hermes_client_core::config::AvatarShape) {
    SQUIRCLE.store(
        shape == hermes_client_core::config::AvatarShape::Squircle,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// The corner radius of a person's picture `size` across, in the chosen avatar shape. Anything
/// drawn around a picture (a ring, a frame) takes the radius for its own size, so it follows.
pub fn avatar_radius(size: f32) -> f32 {
    if SQUIRCLE.load(std::sync::atomic::Ordering::Relaxed) {
        size * 0.3
    } else {
        size / 2.
    }
}

/// What an empty list says: an icon in a soft circle, a title and a hint, fading in. `id`
/// names the list, so another list's empty state fades in again.
pub fn empty_state(
    id: impl Into<SharedString>,
    glyph: &str,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
) -> gpui_kit::AnyElement {
    use gpui_kit::prelude::*;
    use gpui_kit::{Animation, AnimationExt as _, ease_out_quint};
    gpui_kit::div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .w_full()
        .py(px(32.))
        .child(
            gpui_kit::div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(56.))
                .rounded(px(28.))
                .bg(alpha(accent(), 0.12))
                .child(crate::assets::icon(glyph, 28., accent())),
        )
        .child(
            gpui_kit::div()
                .mt(px(4.))
                .text_size(body_size())
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(text())
                .child(title.into()),
        )
        .child(
            gpui_kit::div()
                .max_w(px(360.))
                .text_center()
                .text_size(secondary_size())
                .text_color(text_tertiary())
                .child(hint.into()),
        )
        .relative()
        .with_animation(
            SharedString::from(format!("empty-{}", id.into())),
            Animation::new(fade() * 2).with_easing(ease_out_quint()),
            |d, t| d.opacity(t).top(px(6. * (1. - t))),
        )
        .into_any_element()
}

/// Grey bars where a list will be while it loads, breathing softly. `id` names the list.
pub fn skeleton(id: &str, rows: usize) -> gpui_kit::AnyElement {
    use gpui_kit::prelude::*;
    use gpui_kit::{Animation, AnimationExt as _, pulsating_between, relative};
    // Uneven widths read as lines of text rather than a table.
    const WIDTHS: [f32; 5] = [0.9, 0.62, 0.78, 0.5, 0.7];
    gpui_kit::div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .children((0..rows).map(|n| {
            gpui_kit::div()
                .h(px(14.))
                .w(relative(WIDTHS[n % WIDTHS.len()]))
                .rounded(px(4.))
                .bg(hover())
        }))
        .with_animation(
            SharedString::from(format!("skeleton-{id}")),
            Animation::new(std::time::Duration::from_millis(1400))
                .repeat()
                .with_easing(pulsating_between(0.45, 1.)),
            |d, t| d.opacity(t),
        )
        .into_any_element()
}

/// Sets every border of `element` to `width`, which may be fractional (a ring that thickens on a
/// spring); gpui's own setters only come in whole steps.
pub fn border_width<E: gpui_kit::Styled>(mut element: E, width: Pixels) -> E {
    let width: gpui_kit::AbsoluteLength = width.into();
    let edges = &mut element.style().border_widths;
    edges.top = Some(width);
    edges.right = Some(width);
    edges.bottom = Some(width);
    edges.left = Some(width);
    element
}

/// `a` blended towards `b` by `t` (0–1).
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

/// `color` with its opacity scaled.
pub fn alpha(color: Rgba, scale: f32) -> Rgba {
    Rgba {
        a: color.a * scale,
        ..color
    }
}

// ---- what the views use -------------------------------------------------------------------------

/// The family everything is drawn with unless `font.family` says otherwise.
pub const FONT: &str = "JetBrainsMono Nerd Font";
/// `font.size` and the body text size drawn differ by this: the default of 11 draws at 14 px.
const FONT_SIZE_OFFSET: f32 = 3.0;
pub const MIN_SCALE: f64 = 0.75;
pub const MAX_SCALE: f64 = 2.0;

/// The smallest window that still fits the rail, a narrow sidebar and a usable chat with its
/// header buttons.
pub const WINDOW_MIN_W: f32 = 720.0;
pub const WINDOW_MIN_H: f32 = 480.0;
/// The icon rail on the far left.
pub const RAIL_WIDTH: f32 = 72.0;
pub const RAIL_ICON: f32 = 48.0;
pub const ROW_HEIGHT: f32 = 34.0;
pub const ROW_ICON: f32 = 20.0;
/// The space name over its channels, and the header over the main panel next to it.
pub const SIDEBAR_HEADER: f32 = 48.0;
/// The user panel, and the chat input next to it.
pub const FOOTER_HEIGHT: f32 = 52.0;
pub const AVATAR: f32 = 40.0;
pub const AVATAR_SMALL: f32 = 32.0;

/// The look in use: there is one window, drawn on one thread.
struct Active {
    theme: Theme,
    scale: f32,
    text: f32,
    family: SharedString,
    mono: SharedString,
    /// What stand-ins for unreadable messages are drawn in: always monospace (#99).
    stand_in: SharedString,
}

thread_local! {
    static ACTIVE: RefCell<Active> = RefCell::new(Active {
        theme: Theme::dark(),
        scale: 1.0,
        text: 16.0,
        family: FONT.into(),
        mono: FONT.into(),
        stand_in: FONT.into(),
    });
}

/// Makes `theme`, the fonts and the UI scale the ones everything draws with. A family that is
/// not installed falls back to the bundled [`FONT`] (the system would pick a proportional one).
pub fn set_active(
    theme: Theme,
    font: &hermes_client_core::config::Font,
    text: &gpui_kit::TextSystem,
) {
    // Listing the system's fonts takes a while: only for a font that did not come with Hermes.
    let installed = std::cell::OnceCell::new();
    let family = |name: &str| -> SharedString {
        let name = name.trim();
        if name.is_empty() || name == FONT {
            FONT.into()
        } else if !installed
            .get_or_init(|| text.all_font_names())
            .iter()
            .any(|n| n == name)
        {
            tracing::info!("font {name:?} is not installed; using {FONT:?}");
            FONT.into()
        } else {
            name.to_owned().into()
        }
    };
    let (family, mono) = (family(&font.family), family(&font.mono_family));
    let stand_in = if is_monospace(text, &mono) {
        mono.clone()
    } else {
        FONT.into()
    };
    ACTIVE.with(|active| {
        *active.borrow_mut() = Active {
            theme,
            scale: font.ui_scale.clamp(MIN_SCALE, MAX_SCALE) as f32,
            text: f32::from(font.size.clamp(8, 32)) + FONT_SIZE_OFFSET,
            family,
            mono,
            stand_in,
        };
    });
}

/// Whether every character of `family` is as wide as the next: a narrow and a wide letter have
/// the same advance.
fn is_monospace(text: &gpui_kit::TextSystem, family: &SharedString) -> bool {
    let id = text.resolve_font(&gpui_kit::font(family.clone()));
    let size = gpui_kit::px(16.);
    match (text.advance(id, size, 'i'), text.advance(id, size, 'W')) {
        (Ok(narrow), Ok(wide)) => (narrow.width - wide.width).abs() < gpui_kit::px(0.01),
        _ => false,
    }
}

fn with<T>(f: impl FnOnce(&Active) -> T) -> T {
    ACTIVE.with(|active| f(&active.borrow()))
}

/// A length, following the UI scale. Everything in this crate uses this instead of gpui's `px`.
pub fn px(value: f32) -> Pixels {
    gpui_kit::px(value * with(|a| a.scale))
}

/// The UI scale.
pub fn scale() -> f32 {
    with(|a| a.scale)
}

/// Text in `window` follows the UI scale: every window has a size of its own for it.
pub fn scale_text(window: &mut gpui_kit::Window) {
    window.set_rem_size(gpui_kit::px(16. * scale()));
}

pub fn font() -> SharedString {
    with(|a| a.family.clone())
}

pub fn mono_font() -> SharedString {
    with(|a| a.mono.clone())
}

/// The monospace font stand-ins for unreadable messages are drawn in, so a changing character
/// never moves the ones after it (#99).
pub fn stand_in_font() -> SharedString {
    with(|a| a.stand_in.clone())
}

/// `font.heading_extra`.
pub static HEADING_EXTRA: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(4);

/// Small corners: buttons, chips, boxes inside rows. Follows the theme's shape.
pub fn radius_small() -> Pixels {
    with(|a| gpui_kit::px(f32::from(a.theme.shape.row_radius) * (2. / 3.) * a.scale))
}

/// Page and dialog titles.
pub fn heading_size() -> Pixels {
    let extra = HEADING_EXTRA.load(std::sync::atomic::Ordering::Relaxed) as f32;
    with(|a| gpui_kit::px((a.text + extra) * a.scale))
}
/// What is read: messages, row labels, setting names, inputs and buttons.
pub fn body_size() -> Pixels {
    with(|a| gpui_kit::px(a.text * a.scale))
}
/// What explains the body: hints, descriptions, notes.
pub fn secondary_size() -> Pixels {
    with(|a| gpui_kit::px((a.text - 1.0).max(8.0) * a.scale))
}
/// The smallest: section headings, timestamps, badges.
pub fn caption_size() -> Pixels {
    with(|a| gpui_kit::px((a.text - 2.0).max(8.0) * a.scale))
}

macro_rules! colors {
    ($($name:ident = |$t:ident| $value:expr;)*) => {
        $(pub fn $name() -> Rgba {
            with(|a| {
                let $t = &a.theme;
                $value
            })
        })*
    };
}

colors! {
    background = |t| t.surface.main.0;
    sidebar = |t| t.surface.sidebar.0;
    footer = |t| t.surface.footer.0;
    raised = |t| t.surface.raised.0;
    overlay = |t| t.surface.overlay.0;
    hover = |t| t.surface.hover.0;
    hover_soft = |t| alpha(t.surface.hover.0, 0.5);
    selected = |t| t.sidebar.selected.0;
    border = |t| t.general.border.0;
    text = |t| t.text.primary.0;
    text_secondary = |t| t.text.secondary.0;
    text_tertiary = |t| t.text.tertiary.0;
    accent = |t| t.accent.base.0;
    accent_soft = |t| t.accent.glow.0;
    on_accent = |t| t.buttons.primary.text.0;
    speaking = |t| t.voice.speaking_ring.0;
    muted_voice = |t| t.voice.muted.0;
    danger = |t| t.text.error.0;
    warning = |t| t.text.warning.0;
    link = |t| t.text.link.0;
    code_background = |t| t.text.code_bg.0;
    mention_soft = |t| t.text.mention_bg.0;
    role_default = |t| t.roles.default_color.0;
    row_selected_bar = |t| t.channel.selected_border.0;
    row_selected_bg = |t| t.channel.selected_bg.0;
    row_selected_hover = |t| t.channel.selected_hover.0;
    row_unread_bar = |t| t.channel.unread_border.0;
    row_unread_bg = |t| t.channel.unread_bg.0;
    row_unread_hover = |t| t.channel.unread_hover.0;
    row_mention_bar = |t| t.channel.mention_border.0;
    row_mention_bg = |t| t.channel.mention_bg.0;
    row_mention_hover = |t| t.channel.mention_hover.0;
    row_connected_bar = |t| t.channel.connected_border.0;
    row_connected_bg = |t| t.channel.connected_bg.0;
    row_connected_hover = |t| t.channel.connected_hover.0;
    channel_text = |t| t.channel.text.0;
    category_text = |t| t.channel.category.0;
    icon_color = |t| t.icons.default.0;
    accent_highlight = |t| t.accent.highlight.0;
    success = |t| t.text.success.0;
    scrim = |t| alpha(t.surface.deep.0, 0.7);
    scrim_strong = |t| alpha(t.surface.deep.0, 0.9);
    focus_ring = |t| t.accent.focus.0;
    button_primary = |t| t.buttons.primary.background.0;
    button_primary_hover = |t| t.buttons.primary.background_hover.0;
    button_primary_text = |t| t.buttons.primary.text.0;
    button_secondary = |t| t.buttons.secondary.background.0;
    button_secondary_hover = |t| t.buttons.secondary.background_hover.0;
    button_secondary_text = |t| t.buttons.secondary.text.0;
    button_danger = |t| t.buttons.danger.background.0;
    button_danger_text = |t| t.buttons.danger.text.0;
}

/// The track a switch's knob or a segmented choice's thumb moves in: a raised surface between
/// the sidebar and a selected row, so it does not look like a hole in its card (#62).
pub fn control_track() -> Rgba {
    mix(sidebar(), selected(), 0.5)
}

/// The corner radii and the width of a row's state bar.
pub fn row_radius() -> Pixels {
    with(|a| gpui_kit::px(f32::from(a.theme.shape.row_radius) * a.scale))
}
pub fn indicator_width() -> Pixels {
    with(|a| gpui_kit::px(f32::from(a.theme.shape.indicator_width) * a.scale))
}
pub fn radius_large() -> Pixels {
    with(|a| gpui_kit::px(f32::from(a.theme.shape.radius_large) * a.scale))
}

/// A colour given as `0xRRGGBB` (role colours).
pub fn rgb_u32(color: u32) -> Rgba {
    gpui_kit::rgb(color)
}

/// A presence dot.
pub fn status(status: Status) -> Rgba {
    with(|a| match status {
        Status::Online => a.theme.presence.online.0,
        Status::Idle => a.theme.presence.idle.0,
        Status::Dnd => a.theme.presence.dnd.0,
        Status::Offline => a.theme.presence.offline.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hermes-gui-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn builtins_parse_with_every_key() {
        for (name, text) in BUILTIN {
            let loaded = Theme::parse(name, text).unwrap();
            assert!(loaded.warnings.is_empty(), "{name}: {:?}", loaded.warnings);
            assert_eq!(loaded.theme, Theme::builtin(name).unwrap());
        }
    }

    /// A see-through `fg` laid over `bg`.
    fn over(fg: Rgba, bg: Rgba) -> Rgba {
        let mix = |f: f32, b: f32| f * fg.a + b * (1. - fg.a);
        Rgba {
            r: mix(fg.r, bg.r),
            g: mix(fg.g, bg.g),
            b: mix(fg.b, bg.b),
            a: 1.,
        }
    }

    /// WCAG contrast of `fg` over `bg` (a see-through `fg` is laid over `bg` first).
    fn contrast(fg: Rgba, bg: Rgba) -> f32 {
        let fg = over(fg, bg);
        let luminance = |c: Rgba| {
            let lin = |v: f32| {
                if v <= 0.039_28 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        };
        let (a, b) = (luminance(fg), luminance(bg));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Every built-in theme meets WCAG AA (#32): 4.5:1 for text, 3:1 for hints, the accent and
    /// other parts of the interface.
    #[test]
    fn builtins_are_readable() {
        const TEXT: f32 = 4.5;
        const UI: f32 = 3.0;
        let mut failed = Vec::new();
        for (name, _) in BUILTIN {
            let t = Theme::builtin(name).unwrap();
            let (bg, sidebar) = (t.general.background.0, t.sidebar.background.0);
            let mut pairs = vec![(
                "accent on background",
                t.buttons.primary.background.0,
                bg,
                UI,
            )];
            // On the content area and on the sidebar.
            for on in [bg, sidebar] {
                pairs.extend([
                    ("primary text", t.text.primary.0, on, TEXT),
                    ("secondary text", t.text.secondary.0, on, TEXT),
                    ("tertiary text", t.text.tertiary.0, on, UI),
                ]);
            }
            for (what, color) in [
                ("link", &t.text.link),
                ("error", &t.text.error),
                ("success", &t.text.success),
                ("warning", &t.text.warning),
                ("info", &t.text.info),
            ] {
                pairs.push((what, color.0, bg, TEXT));
            }
            for (what, button) in [
                ("primary button", &t.buttons.primary),
                ("secondary button", &t.buttons.secondary),
                ("danger button", &t.buttons.danger),
            ] {
                pairs.push((what, button.text.0, button.background.0, TEXT));
                pairs.push((what, button.text.0, button.background_hover.0, TEXT));
            }
            // On everything that floats, is raised, or marks a row.
            let (raised, overlay) = (t.surface.raised.0, t.surface.overlay.0);
            let over_sidebar = |c: Rgba| over(c, sidebar);
            let rows = [
                t.channel.selected_bg.0,
                t.channel.selected_hover.0,
                t.channel.unread_hover.0,
                t.channel.mention_bg.0,
                t.channel.mention_hover.0,
                t.channel.connected_bg.0,
                t.channel.connected_hover.0,
                t.sidebar.selected.0,
                t.surface.hover.0,
            ]
            .map(over_sidebar);
            for on in rows {
                pairs.push(("primary text on a row", t.text.primary.0, on, TEXT));
            }
            for (what, on) in [
                ("raised", raised),
                ("overlay", overlay),
                ("footer", t.surface.footer.0),
                ("code", t.text.code_bg.0),
                ("mention", over(t.text.mention_bg.0, bg)),
                ("hover", t.surface.hover.0),
            ] {
                pairs.extend([
                    (what, t.text.primary.0, on, TEXT),
                    (what, t.text.secondary.0, on, TEXT),
                    (what, t.text.tertiary.0, on, UI),
                    (what, t.icons.default.0, on, UI),
                    (what, t.text.error.0, on, UI),
                ]);
            }
            for (what, color) in [
                ("link on a card", &t.text.link),
                ("error on a card", &t.text.error),
                ("success on a card", &t.text.success),
                ("warning on a card", &t.text.warning),
            ] {
                pairs.push((what, color.0, raised, TEXT));
            }
            let hover = t.surface.hover.0;
            for (what, color, on, need) in [
                ("channel name", &t.channel.text, sidebar, TEXT),
                ("hovered channel name", &t.channel.text, hover, TEXT),
                ("category", &t.channel.category, sidebar, UI),
                ("role colour", &t.roles.default_color, bg, TEXT),
                ("icon", &t.icons.default, sidebar, UI),
                ("speaking ring", &t.voice.speaking_ring, sidebar, UI),
                ("muted", &t.voice.muted, sidebar, UI),
                ("focus", &t.accent.focus, raised, UI),
                ("switch", &t.accent.base, raised, UI),
                ("unread bar", &t.channel.unread_border, sidebar, UI),
                ("mention bar", &t.channel.mention_border, sidebar, UI),
                ("connected bar", &t.channel.connected_border, sidebar, UI),
            ] {
                pairs.push((what, color.0, on, need));
            }
            for (what, color) in [
                ("online dot", &t.presence.online),
                ("idle dot", &t.presence.idle),
                ("do not disturb dot", &t.presence.dnd),
                ("offline dot", &t.presence.offline),
            ] {
                pairs.push((what, color.0, sidebar, UI));
                pairs.push((what, color.0, t.surface.footer.0, UI));
            }
            for (what, fg, on, need) in pairs {
                let got = contrast(fg, on);
                if got < need {
                    failed.push(format!("{name}: {what} {got:.2} < {need}"));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    #[test]
    fn hex_colors() {
        assert_eq!(parse_hex("#ff8000"), Some(gpui_kit::rgb(0xff8000)));
        let c = parse_hex("#00000080").unwrap();
        assert!((c.a - 128.0 / 255.0).abs() < 1e-6);
        for bad in ["ff8000", "#ff80", "#gg0000", "#ff800000ff", ""] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
    }

    #[test]
    fn partial_theme_uses_dark_values_and_warns() {
        let loaded =
            Theme::parse("mine", "[text]\nprimary = \"#ff0000\"\n[extra]\nx = 1\n").unwrap();
        let dark = Theme::dark();
        assert_eq!(loaded.theme.name, "mine");
        assert_eq!(loaded.theme.text.primary.0, gpui_kit::rgb(0xff0000));
        assert_eq!(loaded.theme.text.secondary, dark.text.secondary);
        assert_eq!(loaded.theme.sidebar, dark.sidebar);
        assert!(loaded.warnings.iter().any(|w| w.contains("`extra`")));
        assert!(
            loaded
                .warnings
                .iter()
                .any(|w| w.contains("`text.secondary`"))
        );
        assert!(loaded.warnings.iter().any(|w| w.contains("`sidebar`")));
    }

    /// `text` without the [`DERIVED`] sections: a theme file from before they existed.
    fn old_format(text: &str) -> String {
        let mut table: toml::Table = toml::from_str(text).unwrap();
        for section in DERIVED {
            table.remove(section);
        }
        toml::to_string(&table).unwrap()
    }

    #[test]
    fn old_theme_files_derive_the_new_sections_from_their_own_keys() {
        // The themes from before these sections write out exactly what derivation gives.
        for (name, text) in BUILTIN.iter().filter(|(name, _)| *name != "neko") {
            let loaded = Theme::parse(name, &old_format(text)).unwrap();
            assert!(loaded.warnings.is_empty(), "{name}: {:?}", loaded.warnings);
            let (old, new) = (loaded.theme, Theme::builtin(name).unwrap());
            // Compared as 8-bit values: the files round what derivation computes.
            assert_eq!(
                format!("{:?}", rgba8(&old)),
                format!("{:?}", rgba8(&new)),
                "{name}"
            );
        }

        let loaded = Theme::parse("mine", "[sidebar]\nbackground = \"#ff0000\"\n").unwrap();
        assert_eq!(loaded.theme.surface.sidebar.0, gpui_kit::rgb(0xff0000));
        assert_eq!(loaded.theme.surface.overlay.0, gpui_kit::rgb(0xff0000));
        let loaded = Theme::parse(
            "mine",
            "[sidebar]\nbackground = \"#ff0000\"\n[surface]\nsidebar = \"#00ff00\"\n",
        )
        .unwrap();
        assert_eq!(loaded.theme.surface.sidebar.0, gpui_kit::rgb(0x00ff00));
    }

    /// Every color of the new sections as 8-bit RGBA, for comparing derived values.
    fn rgba8(theme: &Theme) -> Vec<[u8; 4]> {
        let s = &theme.surface;
        let a = &theme.accent;
        let c = &theme.channel;
        [
            s.deep,
            s.footer,
            s.main,
            s.sidebar,
            s.raised,
            s.overlay,
            s.hover,
            a.base,
            a.highlight,
            a.muted,
            a.glow,
            a.focus,
            theme.icons.default,
            theme.icons.active,
            c.selected_border,
            c.selected_bg,
            c.selected_hover,
            c.unread_border,
            c.unread_bg,
            c.unread_hover,
            c.mention_border,
            c.mention_bg,
            c.mention_hover,
            c.connected_border,
            c.connected_bg,
            c.connected_hover,
            c.text,
            c.category,
        ]
        .iter()
        .map(|h| [h.0.r, h.0.g, h.0.b, h.0.a].map(|v| (v * 255.0).round() as u8))
        .chain(std::iter::once([
            theme.shape.radius,
            theme.shape.radius_large,
            theme.shape.indicator_width,
            theme.shape.row_radius,
        ]))
        .collect()
    }

    #[test]
    fn shape_values_are_clamped() {
        let loaded = Theme::parse("x", "[shape]\nradius = 99\nindicator_width = 2\n").unwrap();
        assert_eq!(loaded.theme.shape.radius, Shape::MAX_RADIUS);
        assert_eq!(loaded.theme.shape.indicator_width, 2);
        assert!(
            loaded.warnings.iter().any(|w| w.contains("shape.radius")),
            "{:?}",
            loaded.warnings
        );
        assert!(Theme::parse("x", "[shape]\nradius = -1\n").is_err());
    }

    #[test]
    fn bad_color_is_an_error() {
        let err = Theme::parse("x", "[text]\nprimary = \"red\"\n").unwrap_err();
        assert!(err.contains("not a color"), "{err}");
    }

    #[test]
    fn user_theme_overrides_builtin_and_falls_back() {
        let dir = temp_dir("themes");
        std::fs::write(
            dir.join("light.toml"),
            "[general]\nbackground = \"#123456\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("broken.toml"), "not toml [").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();

        let light = Theme::load("light", Some(&dir));
        assert_eq!(light.theme.general.background.0, gpui_kit::rgb(0x123456));

        let broken = Theme::load("broken", Some(&dir));
        assert_eq!(broken.theme, Theme::dark());
        assert!(
            broken.warnings[0].contains("not loaded"),
            "{:?}",
            broken.warnings
        );

        let unknown = Theme::load("nope", Some(&dir));
        assert_eq!(unknown.theme, Theme::dark());
        assert!(unknown.warnings[0].contains("not found"));

        let escape = Theme::load("../light", Some(&dir));
        assert_eq!(escape.theme, Theme::dark());

        assert_eq!(
            available(Some(&dir)),
            ["dark", "light", "high-contrast", "neko", "broken"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
