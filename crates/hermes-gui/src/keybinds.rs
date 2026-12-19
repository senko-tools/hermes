//! Keybinds (PLAN.md section 15.6): every action has a default, and `[keys]` in `config.toml`
//! overrides it (`command_bar = "Ctrl+K"`). Combos are written `Ctrl+Shift+M`, `Alt+Down`,
//! `Ctrl+\`, `Ctrl+,`, `Escape`, `F5`. A combo matches the key as gpui reports it: what the key
//! types on the current layout without Shift.

use std::collections::BTreeMap;

use gpui_kit::Keystroke;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyAction {
    CommandBar,
    NextUnread,
    PrevUnread,
    NextChannel,
    PrevChannel,
    FocusNextPane,
    FocusPrevPane,
    SplitRight,
    SplitDown,
    ClosePane,
    MaximizePane,
    ToggleMemberList,
    ToggleSidebar,
    Search,
    MarkRead,
    ToggleMute,
    ToggleDeafen,
    Settings,
    ZoomIn,
    ZoomOut,
    ZoomReset,
}

/// Every action: config name, default combo and the name shown in the command bar.
pub const ACTIONS: [(KeyAction, &str, &str, &str); 21] = [
    (
        KeyAction::CommandBar,
        "command_bar",
        "Ctrl+K",
        "Command bar",
    ),
    (
        KeyAction::NextUnread,
        "next_unread",
        "Alt+Shift+Down",
        "Next unread channel",
    ),
    (
        KeyAction::PrevUnread,
        "prev_unread",
        "Alt+Shift+Up",
        "Previous unread channel",
    ),
    (
        KeyAction::NextChannel,
        "next_channel",
        "Alt+Down",
        "Next channel",
    ),
    (
        KeyAction::PrevChannel,
        "prev_channel",
        "Alt+Up",
        "Previous channel",
    ),
    (
        KeyAction::FocusNextPane,
        "focus_next_pane",
        "Ctrl+Tab",
        "Focus next pane",
    ),
    (
        KeyAction::FocusPrevPane,
        "focus_prev_pane",
        "Ctrl+Shift+Tab",
        "Focus previous pane",
    ),
    (
        KeyAction::SplitRight,
        "split_right",
        "Ctrl+\\",
        "Split pane right",
    ),
    (
        KeyAction::SplitDown,
        "split_down",
        "Ctrl+Shift+\\",
        "Split pane down",
    ),
    (KeyAction::ClosePane, "close_pane", "Ctrl+W", "Close pane"),
    (
        KeyAction::MaximizePane,
        "maximize_pane",
        "Ctrl+Shift+F",
        "Maximize or restore pane",
    ),
    (
        KeyAction::ToggleMemberList,
        "toggle_member_list",
        "Ctrl+U",
        "Toggle member list",
    ),
    (
        KeyAction::ToggleSidebar,
        "toggle_sidebar",
        "Ctrl+B",
        "Toggle sidebar",
    ),
    (KeyAction::Search, "search", "Ctrl+F", "Search"),
    (
        KeyAction::MarkRead,
        "mark_read",
        "Escape",
        "Mark channel read",
    ),
    (
        KeyAction::ToggleMute,
        "toggle_mute",
        "Ctrl+Shift+M",
        "Toggle mute",
    ),
    (
        KeyAction::ToggleDeafen,
        "toggle_deafen",
        "Ctrl+Shift+D",
        "Toggle deafen",
    ),
    (KeyAction::Settings, "settings", "Ctrl+,", "Open settings"),
    (KeyAction::ZoomIn, "zoom_in", "Ctrl+=", "Zoom in"),
    (KeyAction::ZoomOut, "zoom_out", "Ctrl+-", "Zoom out"),
    (KeyAction::ZoomReset, "zoom_reset", "Ctrl+0", "Reset zoom"),
];

/// Extra combos an action also answers to while `[keys]` leaves it at its default. On Nordic and
/// German layouts `+` is a key of its own and `=` needs Shift, so `Ctrl+=` could not be pressed
/// there; `Ctrl+Shift+=` is the same key press as `Ctrl++` on a US keyboard.
const ALIASES: [(KeyAction, &str); 2] = [
    (KeyAction::ZoomIn, "Ctrl++"),
    (KeyAction::ZoomIn, "Ctrl+Shift+="),
];

/// `[keys]` entry of the global mute key (unbound by default). It is registered system-wide with
/// `global-hotkey` instead of being a window keybind (see `crate::ptt`).
pub const GLOBAL_MUTE: &str = "toggle_mute_global";

/// `[keys]` entry of the global key that turns the voice overlay's click-through on and off
/// (unbound by default): a window that lets clicks through cannot be clicked to stop it.
pub const GLOBAL_OVERLAY: &str = "overlay_click_through_global";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub logo: bool,
    /// The key as gpui names it: a lowercase character, `up`, `escape`, `f5`…
    pub key: String,
}

impl Combo {
    /// Parses `Ctrl+Shift+M`; `None` if it does not parse.
    pub fn parse(text: &str) -> Option<Combo> {
        let text = text.trim();
        // The last part is the key; it may itself be `+`.
        let (mods, key) = match text.strip_suffix("++") {
            Some(rest) => (rest, "+"),
            None => match text.rsplit_once('+') {
                Some((mods, key)) => (mods, key),
                None => ("", text),
            },
        };
        let mut combo = Combo {
            ctrl: false,
            shift: false,
            alt: false,
            logo: false,
            key: key_name(key)?,
        };
        for part in mods.split('+').filter(|p| !p.is_empty()) {
            match part.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" => combo.ctrl = true,
                "shift" => combo.shift = true,
                "alt" => combo.alt = true,
                "super" | "logo" | "win" | "cmd" => combo.logo = true,
                _ => return None,
            }
        }
        Some(combo)
    }

    /// Whether a key press matches.
    pub fn matches(&self, keystroke: &Keystroke) -> bool {
        let m = keystroke.modifiers;
        m.control == self.ctrl
            && m.shift == self.shift
            && m.alt == self.alt
            && m.platform == self.logo
            && keystroke.key == self.key
    }
}

fn key_name(text: &str) -> Option<String> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    let named = match lower.as_str() {
        "tab" => "tab",
        "enter" | "return" => "enter",
        "escape" | "esc" => "escape",
        "space" => "space",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "pageup" => "pageup",
        "pagedown" => "pagedown",
        "home" => "home",
        "end" => "end",
        "delete" => "delete",
        "backspace" => "backspace",
        f if f.len() >= 2 && f.starts_with('f') && f[1..].parse::<u8>().is_ok_and(|n| n <= 12) => {
            return Some(lower);
        }
        _ => {
            let mut chars = text.chars();
            return match (chars.next(), chars.next()) {
                (Some(c), None) if !c.is_whitespace() => Some(c.to_lowercase().collect()),
                _ => None,
            };
        }
    };
    Some(named.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keybinds {
    binds: Vec<(Combo, KeyAction)>,
}

impl Keybinds {
    /// The defaults, overridden by `[keys]`. An empty value unbinds an action.
    pub fn from_config(keys: &BTreeMap<String, String>) -> (Keybinds, Vec<String>) {
        let mut warnings = Vec::new();
        for name in keys.keys() {
            if name != GLOBAL_MUTE
                && name != GLOBAL_OVERLAY
                && !ACTIONS.iter().any(|(_, n, ..)| n == name)
            {
                warnings.push(format!("[keys] unknown action `{name}` (ignored)"));
            }
        }
        let mut binds = Vec::new();
        for (action, name, default, _) in ACTIONS {
            let text = keys.get(name).map_or(default, String::as_str);
            if text.trim().is_empty() {
                continue;
            }
            match Combo::parse(text) {
                Some(combo) => binds.push((combo, action)),
                None => {
                    warnings.push(format!(
                        "[keys] `{name} = \"{text}\"` is not a key combo; using {default}"
                    ));
                    binds.extend(Combo::parse(default).map(|c| (c, action)));
                }
            }
        }
        // Last, and only where no bind of the config or the defaults has the combo already.
        for (action, alias) in ALIASES {
            let (_, name, ..) = ACTIONS.iter().find(|(a, ..)| *a == action).expect("listed");
            if keys.contains_key(*name) {
                continue;
            }
            if let Some(combo) = Combo::parse(alias)
                && !binds.iter().any(|(c, _)| *c == combo)
            {
                binds.push((combo, action));
            }
        }
        (Keybinds { binds }, warnings)
    }

    pub fn action(&self, keystroke: &Keystroke) -> Option<KeyAction> {
        self.binds
            .iter()
            .find(|(combo, _)| combo.matches(keystroke))
            .map(|(_, action)| *action)
    }

    /// The combo bound to `action`, for display.
    pub fn combo_text(keys: &BTreeMap<String, String>, action: KeyAction) -> Option<String> {
        let (_, name, default, _) = ACTIONS.iter().find(|(a, ..)| *a == action)?;
        let text = keys.get(*name).map_or(*default, String::as_str);
        (!text.trim().is_empty()).then(|| text.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &'static str) -> Keystroke {
        Keystroke::parse(text).expect("a keystroke")
    }

    #[test]
    fn combos_parse() {
        let c = Combo::parse("Ctrl+Shift+M").unwrap();
        assert!(c.ctrl && c.shift && !c.alt);
        assert_eq!(c.key, "m");
        assert_eq!(Combo::parse("Ctrl+\\").unwrap().key, "\\");
        assert_eq!(Combo::parse("ctrl+,").unwrap().key, ",");
        assert_eq!(Combo::parse("Ctrl++").unwrap().key, "+");
        assert_eq!(Combo::parse("Alt+Shift+Down").unwrap().key, "down");
        assert_eq!(Combo::parse("F5").unwrap().key, "f5");
        assert_eq!(Combo::parse("Ctrl+Nonsense"), None);
    }

    #[test]
    fn actions_come_from_defaults_and_config() {
        let (binds, warnings) = Keybinds::from_config(&BTreeMap::new());
        assert!(warnings.is_empty());
        assert_eq!(binds.action(&key("ctrl-k")), Some(KeyAction::CommandBar));
        assert_eq!(binds.action(&key("alt-down")), Some(KeyAction::NextChannel));
        assert_eq!(binds.action(&key("k")), None);

        let mut keys = BTreeMap::new();
        keys.insert("command_bar".to_owned(), "Ctrl+P".to_owned());
        keys.insert("search".to_owned(), String::new());
        keys.insert("nope".to_owned(), "Ctrl+Q".to_owned());
        let (binds, warnings) = Keybinds::from_config(&keys);
        assert_eq!(warnings.len(), 1, "the unknown action");
        assert_eq!(binds.action(&key("ctrl-p")), Some(KeyAction::CommandBar));
        assert_eq!(binds.action(&key("ctrl-k")), None);
        assert_eq!(binds.action(&key("ctrl-f")), None, "an empty value unbinds");
    }

    #[test]
    fn zoom_in_also_answers_to_the_plus_key() {
        let (binds, _) = Keybinds::from_config(&BTreeMap::new());
        assert_eq!(binds.action(&key("ctrl-=")), Some(KeyAction::ZoomIn));
        // Nordic and German layouts: `+` has a key of its own.
        assert_eq!(binds.action(&key("ctrl-+")), Some(KeyAction::ZoomIn));
        // US: Ctrl+Shift+= is "Ctrl++".
        assert_eq!(binds.action(&key("ctrl-shift-=")), Some(KeyAction::ZoomIn));
        assert_eq!(binds.action(&key("ctrl--")), Some(KeyAction::ZoomOut));

        let mut keys = BTreeMap::new();
        keys.insert("zoom_in".to_owned(), "Ctrl+I".to_owned());
        let (binds, _) = Keybinds::from_config(&keys);
        assert_eq!(binds.action(&key("ctrl-i")), Some(KeyAction::ZoomIn));
        assert_eq!(
            binds.action(&key("ctrl-+")),
            None,
            "a rebound action drops its extra combos"
        );

        let mut keys = BTreeMap::new();
        keys.insert("zoom_reset".to_owned(), "Ctrl++".to_owned());
        let (binds, _) = Keybinds::from_config(&keys);
        assert_eq!(
            binds.action(&key("ctrl-+")),
            Some(KeyAction::ZoomReset),
            "a combo of the config wins over an extra one"
        );
        assert_eq!(binds.action(&key("ctrl-=")), Some(KeyAction::ZoomIn));
    }
}
