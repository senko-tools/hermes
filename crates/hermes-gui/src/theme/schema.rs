//! What a theme file holds: its sections and keys.

use super::*;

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
