//! Themes (PLAN.md section 15.5, extended in docs/DECISIONS.md): TOML files in
//! `<config dir>/themes/`, hot-reloaded, plus the built-ins. A user theme only needs the keys it
//! changes; the others come from `dark`, except the [`DERIVED`] sections, which a file that leaves
//! them out gets from its own older keys (so themes written before they existed look the same).

use hermes_client_core::config::MotionSpeed;
use std::path::{Path, PathBuf};

use std::cell::RefCell;

use gpui_kit::{Pixels, Rgba, SharedString};
use hermes_client_core::proto::models::Status;
use serde::Deserialize;

pub const DEFAULT: &str = "dark";
pub const THEMES_DIR: &str = "themes";

/// Built-in themes: name and TOML text.
pub const BUILTIN: [(&str, &str); 4] = [
    ("dark", include_str!("../assets/themes/dark.toml")),
    ("light", include_str!("../assets/themes/light.toml")),
    (
        "high-contrast",
        include_str!("../assets/themes/high-contrast.toml"),
    ),
    ("neko", include_str!("../assets/themes/neko.toml")),
];

/// A color written as `#rrggbb` or `#rrggbbaa`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(try_from = "String")]
pub struct Hex(pub Rgba);

impl TryFrom<String> for Hex {
    type Error = String;

    fn try_from(value: String) -> Result<Self, String> {
        parse_hex(&value)
            .map(Hex)
            .ok_or_else(|| format!("`{value}` is not a color (use #rrggbb or #rrggbbaa)"))
    }
}

pub fn parse_hex(text: &str) -> Option<Rgba> {
    let hex = text.trim().strip_prefix('#')?;
    if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| {
        u8::from_str_radix(&hex[i..i + 2], 16)
            .ok()
            .map(|b| f32::from(b) / 255.0)
    };
    Some(Rgba {
        r: byte(0)?,
        g: byte(2)?,
        b: byte(4)?,
        a: if hex.len() == 8 { byte(6)? } else { 1.0 },
    })
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    #[serde(skip)]
    pub name: String,
    pub general: General,
    pub text: Text,
    pub buttons: Buttons,
    pub sidebar: Sidebar,
    pub pane: Pane,
    pub voice: Voice,
    pub presence: Presence,
    pub roles: Roles,
    pub surface: Surface,
    pub accent: Accent,
    pub icons: Icons,
    pub channel: Channel,
    pub shape: Shape,
}

/// Sections added after the first theme format. Keys a file leaves out are derived from its
/// older keys instead of copied from `dark`, and are not reported as missing.
pub const DERIVED: [&str; 5] = ["surface", "accent", "icons", "channel", "shape"];

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct General {
    pub background: Hex,
    pub border: Hex,
    pub horizontal_rule: Hex,
    pub unread_indicator: Hex,
    pub scrollbar: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    pub primary: Hex,
    pub secondary: Hex,
    pub tertiary: Hex,
    pub success: Hex,
    pub error: Hex,
    pub warning: Hex,
    pub info: Hex,
    pub link: Hex,
    pub mention_bg: Hex,
    pub code_bg: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Buttons {
    pub primary: Button,
    pub secondary: Button,
    pub danger: Button,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Button {
    pub background: Hex,
    pub background_hover: Hex,
    pub text: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sidebar {
    pub background: Hex,
    pub selected: Hex,
    pub hover: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pane {
    pub header_bg: Hex,
    pub focused_border: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    pub speaking_ring: Hex,
    pub muted: Hex,
}

/// Status dots: online, idle, do not disturb, offline or invisible.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presence {
    pub online: Hex,
    pub idle: Hex,
    pub dnd: Hex,
    pub offline: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roles {
    pub default_color: Hex,
}

/// Background levels, darkest to lightest.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surface {
    /// The darkest level: the dimmed window behind dialogs.
    pub deep: Hex,
    /// The bottom of the sidebar (voice and user panels).
    pub footer: Hex,
    /// Chat and page content.
    pub main: Hex,
    /// Sidebar, member list, settings navigation.
    pub sidebar: Hex,
    /// Inputs, the composer, cards and code.
    pub raised: Hex,
    /// Menus, tooltips and other floating panels.
    pub overlay: Hex,
    /// A hovered row or button.
    pub hover: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accent {
    /// Switches, focus lines, selected icons.
    pub base: Hex,
    /// Brighter: hovered accent things, the space name.
    pub highlight: Hex,
    /// Quieter: secondary accents.
    pub muted: Hex,
    /// A see-through tint for selections.
    pub glow: Hex,
    /// The border of a focused input.
    pub focus: Hex,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Icons {
    pub default: Hex,
    /// Hovered.
    pub active: Hex,
}

/// The states of a sidebar row: the bar on its left edge, its background, and its background
/// while hovered.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub selected_border: Hex,
    pub selected_bg: Hex,
    pub selected_hover: Hex,
    pub unread_border: Hex,
    pub unread_bg: Hex,
    pub unread_hover: Hex,
    pub mention_border: Hex,
    pub mention_bg: Hex,
    pub mention_hover: Hex,
    /// The voice channel or call I am in.
    pub connected_border: Hex,
    pub connected_bg: Hex,
    pub connected_hover: Hex,
    /// A channel's name while nothing marks it.
    pub text: Hex,
    /// A category's name.
    pub category: Hex,
}

/// Corner radii and the width of the row state bar, in pixels.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shape {
    /// Things that stand on their own: buttons, inputs, menus, tooltips.
    pub radius: u8,
    /// Rows in lists (sidebar, menus, settings navigation), which sit right against each other.
    pub row_radius: u8,
    /// Cards, dialogs, the composer.
    pub radius_large: u8,
    pub indicator_width: u8,
}

impl Shape {
    pub const MAX_RADIUS: u8 = 16;
    pub const MAX_RADIUS_LARGE: u8 = 24;
    pub const MAX_INDICATOR: u8 = 6;
}

/// A theme and what was wrong with its file.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub theme: Theme,
    pub warnings: Vec<String>,
}

impl Theme {
    /// The built-in `dark` theme.
    pub fn dark() -> Theme {
        Self::builtin(DEFAULT).expect("dark is built in")
    }

    pub fn builtin(name: &str) -> Option<Theme> {
        let (_, text) = BUILTIN.iter().find(|(n, _)| *n == name)?;
        let mut theme: Theme = toml::from_str(text).expect("built-in themes are valid");
        theme.name = name.to_owned();
        Some(theme)
    }

    /// Parses a theme file. Missing keys use the `dark` values and unknown keys are ignored;
    /// both are reported as warnings.
    pub fn parse(name: &str, text: &str) -> Result<Loaded, String> {
        let user: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut merged: toml::Table = toml::from_str(BUILTIN[0].1).expect("dark is valid");
        let mut warnings = Vec::new();
        overlay_keys(&mut merged, &user, "", &mut warnings);
        let base: toml::Table = toml::from_str(BUILTIN[0].1).expect("dark is valid");
        missing(&base, &user, "", &mut warnings);
        let mut theme: Theme = toml::Value::Table(merged)
            .try_into()
            .map_err(|e: toml::de::Error| e.to_string())?;
        theme.name = name.to_owned();
        theme.derive_missing(&user);
        theme.clamp_shape(&mut warnings);
        Ok(Loaded { theme, warnings })
    }

    /// Fills the [`DERIVED`] keys `user` leaves out from the theme's older keys.
    fn derive_missing(&mut self, user: &toml::Table) {
        let d = self.derived();
        let has = |section: &str, key: &str| {
            user.get(section)
                .and_then(|s| s.as_table())
                .is_some_and(|s| s.contains_key(key))
        };
        macro_rules! fill {
            ($($section:ident . $key:ident),* $(,)?) => {
                $(if !has(stringify!($section), stringify!($key)) {
                    self.$section.$key = d.$section.$key.clone();
                })*
            };
        }
        fill!(
            surface.deep,
            surface.footer,
            surface.main,
            surface.sidebar,
            surface.raised,
            surface.overlay,
            surface.hover,
            accent.base,
            accent.highlight,
            accent.muted,
            accent.glow,
            accent.focus,
            icons.default,
            icons.active,
            channel.selected_border,
            channel.selected_bg,
            channel.selected_hover,
            channel.unread_border,
            channel.unread_bg,
            channel.unread_hover,
            channel.mention_border,
            channel.mention_bg,
            channel.mention_hover,
            channel.connected_border,
            channel.connected_bg,
            channel.connected_hover,
            channel.text,
            channel.category,
            shape.radius,
            shape.row_radius,
            shape.radius_large,
            shape.indicator_width,
        );
    }

    /// The [`DERIVED`] sections as the older keys imply them (how the app looked before they
    /// existed).
    fn derived(&self) -> Theme {
        let none = Hex(TRANSPARENT);
        let accent = self.buttons.primary.background.0;
        let mut d = self.clone();
        d.surface = Surface {
            deep: Hex(mix(self.sidebar.background.0, BLACK, 0.12)),
            footer: self.sidebar.background,
            main: self.general.background,
            sidebar: self.sidebar.background,
            raised: self.text.code_bg,
            overlay: self.sidebar.background,
            hover: self.sidebar.hover,
        };
        d.accent = Accent {
            base: Hex(accent),
            highlight: self.buttons.primary.background_hover,
            muted: Hex(mix(accent, self.general.background.0, 0.35)),
            glow: Hex(alpha(accent, 0.15)),
            focus: Hex(accent),
        };
        d.icons = Icons {
            default: self.text.secondary,
            active: self.text.primary,
        };
        d.channel = Channel {
            selected_border: none,
            selected_bg: self.sidebar.selected,
            selected_hover: self.sidebar.selected,
            unread_border: self.general.unread_indicator,
            unread_bg: none,
            unread_hover: self.sidebar.hover,
            mention_border: self.general.unread_indicator,
            mention_bg: none,
            mention_hover: self.sidebar.hover,
            connected_border: self.voice.speaking_ring,
            connected_bg: Hex(alpha(self.voice.speaking_ring.0, 0.12)),
            connected_hover: Hex(alpha(self.voice.speaking_ring.0, 0.2)),
            text: self.text.secondary,
            category: self.text.tertiary,
        };
        d.shape = Shape {
            radius: 6,
            row_radius: 6,
            radius_large: 10,
            indicator_width: 3,
        };
        d
    }

    fn clamp_shape(&mut self, warnings: &mut Vec<String>) {
        let mut clamp = |value: &mut u8, max: u8, key: &str| {
            if *value > max {
                warnings.push(format!("`shape.{key}` is at most {max} (using {max})"));
                *value = max;
            }
        };
        clamp(&mut self.shape.radius, Shape::MAX_RADIUS, "radius");
        clamp(&mut self.shape.row_radius, Shape::MAX_RADIUS, "row_radius");
        clamp(
            &mut self.shape.radius_large,
            Shape::MAX_RADIUS_LARGE,
            "radius_large",
        );
        clamp(
            &mut self.shape.indicator_width,
            Shape::MAX_INDICATOR,
            "indicator_width",
        );
    }

    /// Loads theme `name`: `<themes dir>/<name>.toml` first, then the built-ins. A theme that
    /// cannot be loaded falls back to the built-in of that name, else `dark`, with a warning.
    pub fn load(name: &str, themes_dir: Option<&Path>) -> Loaded {
        let mut warnings = Vec::new();
        if let Some(path) = themes_dir.and_then(|dir| theme_file(dir, name)) {
            match std::fs::read_to_string(&path) {
                Ok(text) => match Theme::parse(name, &text) {
                    Ok(mut loaded) => {
                        for w in &mut loaded.warnings {
                            *w = format!("theme `{name}`: {w}");
                        }
                        return loaded;
                    }
                    Err(err) => warnings.push(format!("theme `{name}` not loaded: {err}")),
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => warnings.push(format!("theme `{name}` not loaded: {err}")),
            }
        }
        let theme = match Theme::builtin(name) {
            Some(theme) => theme,
            None => {
                if warnings.is_empty() {
                    warnings.push(format!("theme `{name}` not found, using `{DEFAULT}`"));
                }
                Theme::dark()
            }
        };
        Loaded { theme, warnings }
    }
}

/// `<dir>/<name>.toml`, or `None` if `name` could leave the directory.
fn theme_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == ' ');
    valid.then(|| dir.join(format!("{name}.toml")))
}

/// Names of every theme: the built-ins, then the files in `themes_dir`, sorted.
pub fn available(themes_dir: Option<&Path>) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN.iter().map(|(n, _)| (*n).to_owned()).collect();
    let mut user: Vec<String> = themes_dir
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()? != "toml" {
                return None;
            }
            let stem = path.file_stem()?.to_str()?.to_owned();
            theme_file(Path::new(""), &stem).map(|_| stem)
        })
        .filter(|name| !names.contains(name))
        .collect();
    user.sort();
    user.dedup();
    names.append(&mut user);
    names
}

/// Copies the keys of `user` into `base`; keys `base` does not have become warnings.
fn overlay_keys(
    base: &mut toml::Table,
    user: &toml::Table,
    path: &str,
    warnings: &mut Vec<String>,
) {
    for (key, value) in user {
        let key_path = join(path, key);
        match (base.get_mut(key), value) {
            (Some(toml::Value::Table(b)), toml::Value::Table(u)) => {
                overlay_keys(b, u, &key_path, warnings);
            }
            (Some(toml::Value::Table(_)), _) => {
                warnings.push(format!("`{key_path}` must be a table (ignored)"));
            }
            (Some(slot), _) => *slot = value.clone(),
            (None, _) => warnings.push(format!("unknown key `{key_path}` (ignored)")),
        }
    }
}

/// Warns about every key of `base` that `user` leaves out ([`DERIVED`] sections excepted).
fn missing(base: &toml::Table, user: &toml::Table, path: &str, warnings: &mut Vec<String>) {
    for (key, value) in base {
        if path.is_empty() && DERIVED.contains(&key.as_str()) {
            continue;
        }
        let key_path = join(path, key);
        match (value, user.get(key)) {
            (toml::Value::Table(b), Some(toml::Value::Table(u))) => {
                missing(b, u, &key_path, warnings);
            }
            (_, None) => warnings.push(format!("`{key_path}` not set, using the `dark` value")),
            _ => {}
        }
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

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

/// Named springs, so the same kind of motion feels the same everywhere.
/// Soft: chevrons turning, panels opening, counts settling, shapes changing.
pub const SPRING_SOFT: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(420., 32., 1.);
/// Pop: something small appearing with a little bounce (a new reaction, a badge).
pub const SPRING_POP: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(520., 22., 1.);
/// Toggle: a button that swells a little as it turns on (mute, speaking).
pub const SPRING_TOGGLE: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(420., 24., 1.);
/// Slide: something travelling a long way without a bounce (the rail's pill, progress bars).
pub const SPRING_SLIDE: gpui_kit::SpringConfig = gpui_kit::SpringConfig::new(300., 32., 1.);

/// How long a page, tab or list takes to fade in, or out under the next one, at the snappy
/// speed. Use [`fade`], which follows the motion speed setting.
pub const FADE: std::time::Duration = std::time::Duration::from_millis(120);

/// The motion speed setting as a time scale (the bits of an `f32`).
static MOTION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3FB3_3333);

/// The motion speed settings, their names and how much longer than snappy each one takes.
pub const MOTION_SPEEDS: [(MotionSpeed, &str, f32); 3] = [
    (MotionSpeed::Snappy, "Snappy", 1.0),
    (MotionSpeed::Normal, "Normal", 1.4),
    (MotionSpeed::Calm, "Calm", 2.0),
];

/// Follows `general.motion_speed`.
pub fn set_motion_speed(speed: MotionSpeed) {
    let scale = MOTION_SPEEDS
        .iter()
        .find(|(s, ..)| *s == speed)
        .map_or(1.4, |(.., scale)| *scale);
    MOTION.store(scale.to_bits(), std::sync::atomic::Ordering::Relaxed);
}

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

/// How much longer than snappy things take now.
pub fn motion() -> f32 {
    f32::from_bits(MOTION.load(std::sync::atomic::Ordering::Relaxed))
}

/// [`FADE`] at the current motion speed.
pub fn fade() -> std::time::Duration {
    FADE.mul_f32(motion())
}

/// `spring` at the current motion speed: as bouncy, but slower or faster.
pub fn paced(spring: gpui_kit::SpringConfig) -> gpui_kit::SpringConfig {
    let m = motion();
    gpui_kit::SpringConfig::new(spring.stiffness / (m * m), spring.damping / m, spring.mass)
}

/// Fades `element` in where it is, once each time `id` first shows: a page or tab that just
/// opened. Nothing moves, so the eye stays on the content. It fills its parent.
/// How long a page takes to go when another one opens: the first part of the dip.
pub fn page_out() -> std::time::Duration {
    fade().mul_f32(0.5)
}

/// How long the new page then takes to come in.
pub fn page_in() -> std::time::Duration {
    fade().mul_f32(0.9)
}

/// A page coming in after the one before has gone ([`page_out`]): nothing shows of it until
/// then, then it fades in where it is (#4: the two pages never show at once, nothing moves).
pub fn enter_after_dip(
    id: impl Into<gpui_kit::ElementId>,
    element: impl gpui_kit::IntoElement,
) -> gpui_kit::AnyElement {
    use gpui_kit::prelude::*;
    use gpui_kit::{Animation, AnimationExt as _};
    let (out, into) = (page_out(), page_in());
    let total = out + into;
    let wait = out.as_secs_f32() / total.as_secs_f32().max(f32::EPSILON);
    gpui_kit::div()
        .relative()
        .size_full()
        .child(element)
        .with_animation(id, Animation::new(total), move |d, t| {
            let t = ((t - wait) / (1. - wait)).clamp(0., 1.);
            // Ease out: most of the way in quickly, the last bit gently.
            d.opacity(1. - (1. - t).powi(3))
        })
        .into_any_element()
}

pub fn enter(
    id: impl Into<gpui_kit::ElementId>,
    element: impl gpui_kit::IntoElement,
) -> gpui_kit::AnyElement {
    use gpui_kit::prelude::*;
    use gpui_kit::{Animation, AnimationExt as _, ease_out_quint};
    gpui_kit::div()
        .relative()
        .size_full()
        .child(element)
        .with_animation(
            id,
            Animation::new(fade()).with_easing(ease_out_quint()),
            |d, t| d.opacity(t),
        )
        .into_any_element()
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
    let installed = text.all_font_names();
    let family = |name: &str| -> SharedString {
        let name = name.trim();
        if name.is_empty() {
            FONT.into()
        } else if !installed.iter().any(|n| n == name) {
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
    theme.accent_foreground = text().into();
    theme.border = border().into();
    theme.input = border().into();
    theme.ring = with(|a| a.theme.accent.focus.0).into();
    theme.selection = accent_soft().into();
    theme.popover = overlay().into();
    theme.popover_foreground = text().into();
    theme.caret = text().into();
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

    /// WCAG contrast of `fg` over `bg` (a see-through `fg` is laid over `bg` first).
    fn contrast(fg: Rgba, bg: Rgba) -> f32 {
        let over = |f: f32, b: f32| f * fg.a + b * (1. - fg.a);
        let fg = Rgba {
            r: over(fg.r, bg.r),
            g: over(fg.g, bg.g),
            b: over(fg.b, bg.b),
            a: 1.,
        };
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
