//! Client configuration (PLAN.md section 17): `config.toml` in the config directory, or next to
//! the executable in portable mode. Unknown keys are warnings, not errors. Changes made by the
//! clients go through `toml_edit`, so comments in the file are kept.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::address::HostPort;
use hermes_proto::closest::closest;

pub const CONFIG_FILE: &str = "config.toml";
pub const KNOWN_HOSTS_FILE: &str = "known_hosts.toml";
pub const TOKENS_FILE: &str = "tokens.toml";

/// Where the client keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPaths {
    pub dir: PathBuf,
    /// `config.toml` was found next to the executable.
    pub portable: bool,
}

impl ConfigPaths {
    /// Portable mode if `config.toml` exists next to the executable, otherwise this build's
    /// profile folder ([`crate::profile`]): `%APPDATA%\Hermes`, `~/.config/hermes` or
    /// `~/Library/Application Support/Hermes` for the official build, "Hermes Dev" (or
    /// `hermes-dev`) for local ones. A local profile's first start copies the official one's
    /// settings.
    pub fn detect() -> Option<Self> {
        if let Some(exe_dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            && exe_dir.join(CONFIG_FILE).is_file()
        {
            return Some(ConfigPaths {
                dir: exe_dir,
                portable: true,
            });
        }
        let base = directories::BaseDirs::new()?;
        let profile = crate::profile::PROFILE;
        let dir = base.config_dir().join(profile.folder());
        if !profile.is_default() {
            let default = base.config_dir().join(crate::profile::DEFAULT.folder());
            crate::profile::seed(&default, &dir);
        }
        Some(ConfigPaths {
            dir,
            portable: false,
        })
    }

    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        ConfigPaths {
            dir: dir.into(),
            portable: false,
        }
    }

    pub fn config(&self) -> PathBuf {
        self.dir.join(CONFIG_FILE)
    }

    pub fn known_hosts(&self) -> PathBuf {
        self.dir.join(KNOWN_HOSTS_FILE)
    }

    pub fn tokens(&self) -> PathBuf {
        self.dir.join(TOKENS_FILE)
    }

    pub fn user_volumes(&self) -> PathBuf {
        self.dir.join(crate::volumes::USER_VOLUMES_FILE)
    }

    pub fn read_marks(&self) -> PathBuf {
        self.dir.join(crate::read_marks::READ_MARKS_FILE)
    }

    /// Logs, crash and freeze reports: `logs` in the config directory, except on Linux with the
    /// default directory, where they are state (`$XDG_STATE_HOME/hermes/logs`, usually
    /// `~/.local/state/hermes/logs`). A portable or custom directory keeps its own.
    pub fn logs(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        if let Some(state) = self.linux_state_logs() {
            return state;
        }
        self.dir.join("logs")
    }

    /// Where small pictures are kept ([`crate::picture_cache`]): `pictures` in the folder of the
    /// configuration, on Linux `~/.cache/hermes/pictures` for the default one.
    pub fn pictures(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        if let Some(base) = directories::BaseDirs::new() {
            let folder = crate::profile::PROFILE.folder();
            if !self.portable && self.dir == base.config_dir().join(folder) {
                return base.cache_dir().join(folder).join("pictures");
            }
        }
        self.dir.join("pictures")
    }

    #[cfg(target_os = "linux")]
    fn linux_state_logs(&self) -> Option<PathBuf> {
        let base = directories::BaseDirs::new()?;
        let folder = crate::profile::PROFILE.folder();
        if self.portable || self.dir != base.config_dir().join(folder) {
            return None;
        }
        Some(base.state_dir()?.join(folder).join("logs"))
    }

    /// Moves the logs of older versions (in the config directory) to `logs()` once.
    pub fn move_old_logs(&self) {
        let old = self.dir.join("logs");
        let new = self.logs();
        if old == new || !old.is_dir() || new.exists() {
            return;
        }
        if let Some(parent) = new.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // A rename fails across file systems; the old logs then simply stay where they were.
        let _ = std::fs::rename(&old, &new);
    }
}

/// A setting with a few named values, written as text in `config.toml` (`motion_speed =
/// "calm"`). Reading ignores case, and a value it does not know means the default (with a
/// warning in the log), as when these were plain strings.
macro_rules! choice {
    (
        $(#[$meta:meta])*
        $name:ident, default $default:ident {
            $($(#[$vmeta:meta])* $variant:ident = $text:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every value, in the order they are offered.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// How it is written in `config.toml`.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }

            /// The value written as `text`, ignoring case.
            pub fn parse(text: &str) -> Option<$name> {
                Self::ALL
                    .iter()
                    .copied()
                    .find(|v| v.as_str().eq_ignore_ascii_case(text.trim()))
            }
        }

        impl Default for $name {
            fn default() -> Self {
                $name::$default
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let text = String::deserialize(d)?;
                Ok($name::parse(&text).unwrap_or_else(|| {
                    tracing::warn!(
                        "config: {text:?} is not one of the values of {}; using {}",
                        stringify!($name),
                        $name::$default.as_str()
                    );
                    $name::$default
                }))
            }
        }
    };
}

choice! {
    /// `general.motion_speed`: how long things take to slide and fade.
    MotionSpeed, default Normal { Snappy = "snappy", Normal = "normal", Calm = "calm" }
}

choice! {
    /// `general.avatar_shape`: how people's pictures are cut, everywhere they show.
    AvatarShape, default Circle { Circle = "circle", Squircle = "squircle" }
}

choice! {
    /// `sidebar.position`.
    SidebarPosition, default Left { Left = "left", Right = "right" }
}

choice! {
    /// `voice.join_on`: what joins a voice channel in the sidebar.
    JoinOn, default DoubleClick { DoubleClick = "double_click", SingleClick = "single_click" }
}

choice! {
    /// `voice.overlay_corner`: the corner of its screen the voice overlay sits in.
    OverlayCorner, default TopLeft {
        TopLeft = "top_left",
        TopRight = "top_right",
        BottomLeft = "bottom_left",
        BottomRight = "bottom_right",
    }
}

choice! {
    /// `voice.mode`: when the microphone goes through.
    VoiceMode, default VoiceActivity {
        VoiceActivity = "voice_activity",
        PushToTalk = "push_to_talk",
    }
}

choice! {
    /// `voice.share_resolution`: the largest size a share is sent at.
    ShareResolution, default P1080 {
        P720 = "720p",
        P1080 = "1080p",
        P1440 = "1440p",
        P2160 = "2160p",
        Native = "native",
    }
}

choice! {
    /// `voice.share_preference`: what a share keeps when it cannot keep up.
    SharePreference, default Smoothness {
        /// The frame rate.
        Smoothness = "smoothness",
        Mixed = "mixed",
        /// Sharp, full-size pictures.
        Clarity = "clarity",
    }
}

choice! {
    /// `privacy.warn_unencrypted`: when opening a chat the server can read shows a warning.
    WarnUnencrypted, default First {
        /// Every time.
        Every = "every",
        /// The first time for each chat.
        First = "first",
        Never = "never",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    pub general: General,
    pub font: Font,
    pub sidebar: Sidebar,
    pub buffer: Buffer,
    pub voice: Voice,
    pub notifications: Notifications,
    pub privacy: Privacy,
    pub plugins: Plugins,
    /// GUI keybinds, action = "key combo".
    pub keys: BTreeMap<String, String>,
    pub tui: Tui,
    pub instances: Vec<InstanceEntry>,
    /// Servers Setup offers by name, beside the ones this build knows ([`crate::servers`]).
    pub servers: Vec<crate::servers::ServerEntry>,
    /// Saved pane layout (managed by the GUI).
    pub layout: Vec<toml::Table>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            general: General::default(),
            font: Font::default(),
            sidebar: Sidebar::default(),
            buffer: Buffer::default(),
            voice: Voice::default(),
            notifications: Notifications::default(),
            privacy: Privacy::default(),
            plugins: Plugins::default(),
            keys: [
                ("command_bar", "Ctrl+K"),
                ("toggle_mute", "Ctrl+Shift+M"),
                ("toggle_deafen", "Ctrl+Shift+D"),
            ]
            .into_iter()
            .map(|(a, k)| (a.to_owned(), k.to_owned()))
            .collect(),
            tui: Tui::default(),
            instances: Vec::new(),
            servers: Vec::new(),
            layout: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plugins {
    /// Plugins that are programs of their own, with every right the person has, can be turned
    /// on. Only here, not in the app.
    pub allow_unsafe: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub theme: String,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub check_for_updates: bool,
    /// A newer version found on start is installed right away (the app restarts).
    pub auto_update: bool,
    /// Hermes starts when I sign in to the computer.
    pub start_on_login: bool,
    /// How long a line in the status bar stays, in seconds.
    pub status_seconds: u32,
    /// Minutes without input before the status turns idle; 0 = never.
    pub auto_idle_minutes: u32,
    /// The status chosen last: `online`, `idle`, `dnd` or `invisible`.
    pub presence: String,
    /// No sliding or fading, whatever the system says.
    pub reduce_motion: bool,
    /// How long things take to slide and fade: `snappy`, `normal` or `calm`.
    pub motion_speed: MotionSpeed,
    /// How people's pictures are cut: `circle` or `squircle` (a rounded square).
    pub avatar_shape: AvatarShape,
    /// The mouse wheel glides instead of jumping.
    pub smooth_scroll: bool,
    /// How far a wheel notch goes, as a multiple of the plain distance.
    pub scroll_speed: f64,
    /// GIFs and other animated pictures move while the window has the focus.
    pub animate_pictures: bool,
    /// Animated pictures keep moving while another window has the focus (with
    /// `animate_pictures` on).
    pub animate_unfocused: bool,
    /// Where downloads go; empty = the Downloads folder.
    pub download_dir: String,
    /// Ask for a place each time something is downloaded.
    pub ask_where_to_save: bool,
    /// The settings' "More" parts that are open, as `more:<key>`; they start closed. (Until
    /// #64 it held whole groups shown folded, by key; such keys are ignored now.)
    pub folded_settings: Vec<String>,
    /// Shows what only developers and admins need, such as copying IDs from menus.
    pub developer_mode: bool,
    /// Experimental: a call and chats can open in windows of their own.
    pub experimental_windows: bool,
    /// The chats that had windows of their own when Hermes closed, as `account/channel`.
    pub chat_windows: Vec<String>,
    /// Portable mode only: sign-ins and encryption keys are kept in `tokens.toml` in this folder
    /// instead of the system's credential store, so the folder works on another computer. Read
    /// on start.
    pub sign_ins_in_folder: bool,
    /// Days old logs are kept in `logs/logs_old` (#36); clamped to 1-90. Read on start.
    pub log_days: u32,
    /// How long the pointer rests on a settings description too long for its line before it
    /// starts scrolling, in milliseconds; 0 starts it at once.
    pub hint_scroll_delay_ms: u32,
    /// The crash report offered last on start (its file name), so each is offered once (#37).
    pub crash_offered: String,
    /// With several accounts, rows and the composer show each account's colour (#100).
    pub account_colours: bool,
    /// With several accounts, server icons on the rail carry a dot in their account's colour.
    /// A child of `account_colours` (#83): read [`General::rail_account_dot`].
    pub account_dot: bool,
}

impl General {
    /// Whether animated pictures move while another window has the focus. "Animate in the
    /// background" is a child of "Animate pictures" (#83): it keeps its own value while the
    /// parent is off, but takes effect only with it on. Code reads this, never the raw field.
    pub fn animate_in_background(&self) -> bool {
        self.animate_pictures && self.animate_unfocused
    }

    /// Whether rail icons carry the account dot: a child of the account colours (#83).
    pub fn rail_account_dot(&self) -> bool {
        self.account_colours && self.account_dot
    }
}

impl Default for General {
    fn default() -> Self {
        General {
            theme: "dark".into(),
            start_minimized: false,
            close_to_tray: true,
            check_for_updates: true,
            auto_update: false,
            start_on_login: false,
            status_seconds: 5,
            auto_idle_minutes: 10,
            presence: "online".into(),
            reduce_motion: false,
            motion_speed: MotionSpeed::Normal,
            avatar_shape: AvatarShape::Circle,
            smooth_scroll: true,
            scroll_speed: 1.25,
            animate_pictures: true,
            animate_unfocused: false,
            download_dir: String::new(),
            ask_where_to_save: false,
            folded_settings: Vec::new(),
            developer_mode: false,
            experimental_windows: false,
            chat_windows: Vec::new(),
            sign_ins_in_folder: false,
            log_days: crate::logs::DEFAULT_LOG_DAYS,
            hint_scroll_delay_ms: 500,
            crash_offered: String::new(),
            account_colours: true,
            account_dot: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Font {
    pub family: String,
    pub mono_family: String,
    pub size: u16,
    pub ui_scale: f64,
    /// How much larger titles are than the text.
    pub heading_extra: i32,
}

impl Default for Font {
    fn default() -> Self {
        Font {
            family: "JetBrainsMono Nerd Font".into(),
            mono_family: "JetBrainsMono Nerd Font".into(),
            size: 11,
            ui_scale: 1.0,
            heading_extra: 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sidebar {
    pub position: SidebarPosition,
    pub width: u16,
    pub show_voice_users: bool,
    /// Width of the member list (desktop client).
    pub member_list_width: u16,
    /// Width of the pane a thread opens in (desktop client).
    pub thread_width: u16,
    /// The servers on the rail, as `instance/id`; those not listed follow.
    pub server_order: Vec<String>,
    /// The member list shows beside a chat.
    pub show_members: bool,
    /// The sidebar shows (Ctrl+B hides it).
    pub visible: bool,
    pub show_unread_dots: bool,
    pub show_mention_counts: bool,
    /// A server several of my accounts are in (one rail icon): the account used there last,
    /// by `address/server id` (#100).
    pub server_account: BTreeMap<String, String>,
}

impl Default for Sidebar {
    fn default() -> Self {
        Sidebar {
            position: SidebarPosition::Left,
            width: 240,
            show_voice_users: true,
            member_list_width: 232,
            thread_width: 380,
            server_order: Vec::new(),
            show_members: true,
            visible: true,
            show_unread_dots: true,
            show_mention_counts: true,
            server_account: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Buffer {
    pub show_avatars: bool,
    pub timestamp_format: String,
    /// The date on the dividers between days (same tokens as the time).
    pub date_format: String,
    pub group_minutes: u32,
    pub enter_sends: bool,
    pub image_previews: bool,
    pub show_typing: bool,
    /// Bold, code blocks and the like are drawn; off shows messages as they were typed.
    pub markdown: bool,
    /// Compact messages: time, a small picture, the name and the text on one line.
    pub compact: bool,
    /// What is being written shows formatted above the message box.
    pub composer_preview: bool,
    /// Linked pages are fetched by this device to show their title and picture (off: nothing is
    /// fetched).
    pub link_previews: bool,
    /// Pictures and videos in the chat, in percent of their normal size.
    pub media_scale: u32,
    /// The reactions offered first, separated by spaces.
    pub quick_reactions: String,
    /// The emoji picked last, newest first, separated by spaces.
    pub recent_emoji: String,
    /// Stand-ins for messages this device cannot read keep changing their characters (off: each
    /// is made up once when its channel opens; reduced motion keeps them still either way).
    pub animate_stand_ins: bool,
}

impl Default for Buffer {
    fn default() -> Self {
        Buffer {
            show_avatars: true,
            timestamp_format: "%H:%M".into(),
            date_format: "%B %e, %Y".into(),
            group_minutes: 7,
            enter_sends: true,
            image_previews: true,
            show_typing: true,
            markdown: true,
            compact: false,
            composer_preview: false,
            link_previews: false,
            media_scale: 100,
            quick_reactions: "👍 ❤️ 😂 😮 😢 🎉 👀 🔥".into(),
            recent_emoji: String::new(),
            animate_stand_ins: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Voice {
    pub join_on: JoinOn,
    pub input_device: String,
    pub output_device: String,
    pub input_volume: f64,
    pub output_volume: f64,
    pub mode: VoiceMode,
    pub ptt_key: String,
    pub ptt_release_delay_ms: u32,
    pub vad_sensitivity: i32,
    /// How long voice activity stays open after you stop, in ms.
    pub vad_hold_ms: u32,
    /// Only loudness opens voice activity (noise suppression's voice detection can't).
    pub vad_level_only: bool,
    pub noise_suppression: bool,
    pub auto_gain: bool,
    /// How loud automatic gain makes you, dBFS.
    pub agc_target_db: i32,
    /// Takes what the speakers play out of the microphone.
    pub echo_cancellation: bool,
    /// While someone speaks, screen share and media sound go down by `ducking_db`.
    pub ducking: bool,
    pub ducking_db: u32,
    /// While muted the microphone is really closed, so the system shows it as unused.
    pub close_mic_when_muted: bool,
    /// Sends extra data so that lost packets can be rebuilt.
    pub opus_fec: bool,
    /// Sends nothing at all during silence.
    pub opus_dtx: bool,
    pub sounds: bool,
    pub sounds_volume: f64,
    /// The volume of sound and video files in the chat, as a slider position (1.0 = 100 %).
    pub media_volume: f64,
    /// Sound and video files play silently.
    pub media_muted: bool,
    /// The screen to share (its system name); empty = the primary one.
    pub share_screen: String,
    /// Linux (Wayland): the desktop's token for what was shared last, so the next share skips
    /// its dialog. Empty asks again.
    pub share_restore_token: String,
    /// The largest size a share is sent at: `720p`, `1080p`, `1440p`, `2160p` or `native`.
    pub share_resolution: ShareResolution,
    /// Frames per second a share is sent at (at most 60).
    pub share_fps: u32,
    /// What a share keeps when it cannot keep up: `smoothness` (the frame rate), `mixed` or
    /// `clarity` (sharp, full-size pictures).
    pub share_preference: SharePreference,
    /// The most a share sends, in Mbit/s (0: automatic, following the size and frame rate, and
    /// lowered on a slow link). Everyone watching downloads that much, so a lower limit keeps
    /// room on both ends for games and calls.
    pub share_max_mbps: u32,
    /// The limit was looked at after the default became automatic (it was 8 Mbit/s, too little
    /// for 1440p or 4K): a config without this mark that still has 8 moves to automatic once.
    #[serde(default)]
    pub share_limit_automatic: bool,
    /// A share sends what the computer plays too (not Hermes itself; Windows 10 2004+).
    pub share_sound: bool,
    /// Screen share tiles show their numbers (frame rate, delay, bitrate, encoder) on top.
    pub share_stats: bool,
    /// The voice overlay (the people in the call, on top of other apps in a corner of a
    /// screen; clicks always go through it) opens with each call.
    pub overlay: bool,
    /// How opaque the overlay's avatars, names and icons are, 0 to 1. At 0 it is not drawn at all.
    pub overlay_opacity: f64,
    /// The corner the overlay sits in.
    pub overlay_corner: OverlayCorner,
    /// The screen the overlay is on (the display's id); empty = the main screen.
    pub overlay_screen: String,
    /// The overlay shows names beside the avatars; off, avatars only.
    pub overlay_names: bool,
    /// A dark shadow behind the overlay's names and icons, so they show on bright games.
    pub overlay_shadow: bool,
}

impl Default for Voice {
    fn default() -> Self {
        Voice {
            join_on: JoinOn::DoubleClick,
            input_device: "default".into(),
            output_device: "default".into(),
            input_volume: 1.0,
            output_volume: 1.0,
            mode: VoiceMode::VoiceActivity,
            ptt_key: String::new(),
            ptt_release_delay_ms: 150,
            vad_sensitivity: -50,
            vad_hold_ms: 300,
            vad_level_only: false,
            noise_suppression: true,
            auto_gain: false,
            agc_target_db: -18,
            echo_cancellation: false,
            ducking: false,
            ducking_db: 12,
            close_mic_when_muted: false,
            opus_fec: true,
            opus_dtx: true,
            sounds: true,
            sounds_volume: 0.6,
            media_volume: 1.0,
            media_muted: false,
            share_screen: String::new(),
            share_restore_token: String::new(),
            share_resolution: ShareResolution::P1080,
            share_fps: 60,
            share_preference: SharePreference::Smoothness,
            share_max_mbps: 0,
            share_limit_automatic: true,
            share_sound: true,
            share_stats: false,
            overlay: false,
            overlay_opacity: 0.85,
            overlay_corner: OverlayCorner::TopLeft,
            overlay_screen: String::new(),
            overlay_names: true,
            overlay_shadow: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notifications {
    pub enabled: bool,
    pub sound: bool,
    pub show_preview: bool,
    pub flash_taskbar: bool,
    pub toast_dms: bool,
    pub toast_mentions: bool,
    pub toast_other: bool,
    pub sound_dms: bool,
    pub sound_mentions: bool,
    pub sound_other: bool,
    /// No notifications between these times (`HH:MM`, local); empty = none.
    pub quiet_from: String,
    pub quiet_to: String,
    /// Words that notify like a mention, separated by spaces.
    pub keywords: String,
}

impl Default for Notifications {
    fn default() -> Self {
        Notifications {
            enabled: true,
            sound: true,
            show_preview: true,
            flash_taskbar: true,
            toast_dms: true,
            toast_mentions: true,
            toast_other: true,
            sound_dms: true,
            sound_mentions: true,
            sound_other: true,
            quiet_from: String::new(),
            quiet_to: String::new(),
            keywords: String::new(),
        }
    }
}

/// What this device tells the server. Who may reach me is kept on the server instead
/// (`/users/@me/privacy`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Privacy {
    /// Others see that I am typing.
    pub send_typing: bool,
    /// The server keeps what I have read, which also syncs it to my other devices.
    pub send_read_marks: bool,
    /// Searches never leave this device, so older unencrypted messages are not found.
    pub local_search_only: bool,
    /// When opening a chat that is not end-to-end encrypted shows a warning: `"every"` time,
    /// the `"first"` time for each chat, or `"never"`. Kept on this device only.
    pub warn_unencrypted: WarnUnencrypted,
    /// The chats that warning was shown for (`instance/channel`), for `"first"`.
    pub warned_unencrypted: Vec<String>,
    /// My server may see this computer's name in my list of signed-in devices.
    pub send_device_name: bool,
    /// The suggestion to set up a recovery key was shown and answered: it does not come again.
    pub recovery_suggested: bool,
}

impl Default for Privacy {
    fn default() -> Self {
        Privacy {
            send_typing: true,
            send_read_marks: true,
            local_search_only: false,
            warn_unencrypted: WarnUnencrypted::First,
            warned_unencrypted: Vec::new(),
            send_device_name: true,
            recovery_suggested: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tui {
    /// Normal-mode keys, action = "key". Missing actions use the TUI's defaults.
    pub keys: BTreeMap<String, String>,
}

/// One saved account (an "instance"). The token is not stored here (keyring).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceEntry {
    /// The account's key here. The first account on a server keeps the server's address
    /// (`host`, plus `:port` when not 7700); a further account on the same server is
    /// `username@address` (#100). Networking uses `url`, never this.
    pub id: String,
    pub url: HostPort,
    pub username: String,
    #[serde(default = "yes")]
    pub autoconnect: bool,
    /// The account's colour, an index into the GUI's account palette (#100). Missing in
    /// configs from before #100: [`ClientConfig::account_colour`] falls back to the position.
    #[serde(default)]
    pub colour: Option<u8>,
    /// Paused: the account stays saved and signed in, but is not connected, also after a
    /// restart, until it is resumed.
    #[serde(default)]
    pub paused: bool,
    /// No notifications or sounds from this account; unread marks still show.
    #[serde(default)]
    pub muted: bool,
    /// This device signed in with a secret made from the password (docs/e2ee.md, "Easy sign-in"),
    /// so it never sends the password itself again, whatever the server says.
    #[serde(default)]
    pub password_stays_here: bool,
    /// This account's own status (`online`, `idle`, `dnd`, `invisible`) instead of the shared
    /// one; empty = the shared status.
    #[serde(default)]
    pub presence: String,
}

/// How many colours the account palette has; `InstanceEntry::colour` is below this.
pub const ACCOUNT_COLOURS: u8 = 8;

impl InstanceEntry {
    /// A new entry with nothing set beyond what signing in gives.
    pub fn new(id: String, url: HostPort, username: String) -> Self {
        InstanceEntry {
            id,
            url,
            username,
            autoconnect: true,
            colour: None,
            paused: false,
            muted: false,
            password_stays_here: false,
            presence: String::new(),
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug)]
pub enum ConfigError {
    Io(PathBuf, std::io::Error),
    Parse(PathBuf, String),
    /// `set` was given an unknown key or a value of the wrong type.
    InvalidSetting(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(path, err) => write!(f, "{}: {err}", path.display()),
            ConfigError::Parse(path, err) => write!(f, "{}: {err}", path.display()),
            ConfigError::InvalidSetting(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConfigError {}

/// A loaded config and the warnings found while loading it.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub config: ClientConfig,
    pub warnings: Vec<String>,
}

impl ClientConfig {
    /// Parses config text; unknown keys become warnings.
    pub fn parse(text: &str) -> Result<Loaded, String> {
        let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let config: ClientConfig = toml::Value::Table(table.clone())
            .try_into()
            .map_err(|e: toml::de::Error| e.to_string())?;
        let mut config = config;
        if !config.voice.share_limit_automatic {
            if config.voice.share_max_mbps == 8 {
                config.voice.share_max_mbps = 0;
            }
            config.voice.share_limit_automatic = true;
        }
        let mut warnings = Vec::new();
        let defaults = toml::Value::try_from(ClientConfig::default()).expect("defaults serialize");
        unknown_keys(&toml::Value::Table(table), &defaults, "", &mut warnings);
        Ok(Loaded { config, warnings })
    }

    /// Loads `path`; a missing file gives the defaults.
    pub fn load(path: &Path) -> Result<Loaded, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|e| ConfigError::Parse(path.to_owned(), e)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Loaded {
                config: ClientConfig::default(),
                warnings: Vec::new(),
            }),
            Err(err) => Err(ConfigError::Io(path.to_owned(), err)),
        }
    }

    pub fn instance(&self, id: &str) -> Option<&InstanceEntry> {
        self.instances.iter().find(|i| i.id == id)
    }

    /// The account saved for `username` on the server at `host`, if any (#100).
    pub fn account_on(&self, host: &HostPort, username: &str) -> Option<&InstanceEntry> {
        self.instances
            .iter()
            .find(|i| i.url == *host && i.username.eq_ignore_ascii_case(username))
    }

    /// The id a sign-in as `username` on `host` saves its account under: the account it
    /// already has, else the server's address, else (an address taken by another account
    /// there) `username@address`.
    pub fn account_id_for(&self, host: &HostPort, username: &str) -> String {
        if let Some(found) = self.account_on(host, username) {
            return found.id.clone();
        }
        let address = host.display();
        if self.instance(&address).is_none() {
            return address;
        }
        let base = format!("{}@{address}", username.to_lowercase());
        let mut id = base.clone();
        let mut n = 2;
        while self.instance(&id).is_some() {
            id = format!("{base}~{n}");
            n += 1;
        }
        id
    }

    /// The colour index of account `id`: its own, or (configs from before #100) one by its
    /// place in the list. `None` for an unknown account.
    pub fn account_colour(&self, id: &str) -> Option<u8> {
        let at = self.instances.iter().position(|i| i.id == id)?;
        let entry = &self.instances[at];
        Some(
            entry
                .colour
                .unwrap_or((at % usize::from(ACCOUNT_COLOURS)) as u8)
                % ACCOUNT_COLOURS,
        )
    }

    /// The colour a new account gets: the first one no saved account has yet, else the next
    /// one round.
    pub fn next_account_colour(&self) -> u8 {
        let used: Vec<u8> = self
            .instances
            .iter()
            .filter_map(|i| self.account_colour(&i.id))
            .collect();
        (0..ACCOUNT_COLOURS)
            .find(|c| !used.contains(c))
            .unwrap_or((self.instances.len() % usize::from(ACCOUNT_COLOURS)) as u8)
    }

    /// The accounts on the same server as `id` (itself included), in config order.
    pub fn accounts_on_server_of(&self, id: &str) -> Vec<String> {
        let Some(entry) = self.instance(id) else {
            return Vec::new();
        };
        self.instances
            .iter()
            .filter(|i| i.url == entry.url)
            .map(|i| i.id.clone())
            .collect()
    }
}

/// Keys that were once read and are now left alone without a warning: the voice overlay's
/// click-through switch (clicks always go through it since 1.5.2).
const RETIRED_KEYS: [&str; 1] = ["voice.overlay_click_through"];

/// Tables whose keys are free-form.
const OPEN_TABLES: [&str; 3] = ["keys", "tui.keys", "sidebar.server_account"];

fn unknown_keys(value: &toml::Value, known: &toml::Value, path: &str, out: &mut Vec<String>) {
    if OPEN_TABLES.contains(&path) || path == "layout" {
        return;
    }
    match (value, known) {
        (toml::Value::Table(table), toml::Value::Table(known)) => {
            for (key, child) in table {
                let child_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match known.get(key) {
                    Some(known_child) => unknown_keys(child, known_child, &child_path, out),
                    None if RETIRED_KEYS.contains(&child_path.as_str()) => {}
                    None => {
                        let meant = closest(key, known.keys().map(String::as_str))
                            .map(|k| format!("; did you mean `{k}`?"))
                            .unwrap_or_default();
                        out.push(format!("unknown key `{child_path}` (ignored){meant}"));
                    }
                }
            }
        }
        (toml::Value::Array(items), _) if path == "instances" => {
            let mut entry = InstanceEntry::new(
                String::new(),
                HostPort {
                    host: "x".into(),
                    port: 1,
                },
                String::new(),
            );
            // `None` is left out when serialized: give it a value so the key counts as known.
            entry.colour = Some(0);
            let known = toml::Value::try_from(entry).expect("instance serializes");
            for item in items {
                unknown_keys(item, &known, "instances[]", out);
            }
        }
        (toml::Value::Array(items), _) if path == "servers" => {
            let known = toml::Value::try_from(crate::servers::ServerEntry::default())
                .expect("a server serializes");
            for item in items {
                unknown_keys(item, &known, "servers[]", out);
            }
        }
        _ => {}
    }
}

/// Every setting with its default and what it is for: a new `config.toml` starts as this, and
/// settings missing in an older one are added with their comment from here.
pub const DEFAULT_CONFIG: &str = include_str!("default-config.toml");

/// `text` without what makes it unreadable, and the lines that were taken out. The accounts in a
/// file with one mistyped line are kept this way.
pub fn without_errors(text: &str) -> (String, Vec<String>) {
    let mut lines: Vec<&str> = text.lines().collect();
    let mut removed = Vec::new();
    loop {
        let now = lines.join("\n");
        let Err(err) = toml::from_str::<ClientConfig>(&now) else {
            return (now + "\n", removed);
        };
        let at = err.span().map_or(0, |s| s.start.min(now.len()));
        let line = now.as_bytes()[..at].iter().filter(|b| **b == b'\n').count();
        if lines.is_empty() {
            return (String::new(), removed);
        }
        removed.push(lines.remove(line.min(lines.len() - 1)).to_owned());
    }
}

/// Puts a file that can't be read aside as `config.broken.toml` and writes one without the lines
/// at fault. The lines taken out.
pub fn repair(path: &Path) -> Result<Vec<String>, ConfigError> {
    let io = |err| ConfigError::Io(path.to_owned(), err);
    let bytes = std::fs::read(path).map_err(io)?;
    let (text, removed) = without_errors(&String::from_utf8_lossy(&bytes));
    write_atomic(&path.with_file_name("config.broken.toml"), &bytes).map_err(io)?;
    write_atomic(path, text.as_bytes()).map_err(io)?;
    Ok(removed)
}

/// Writes `config.toml`, changing only what differs, so comments and formatting stay.
pub fn save(path: &Path, config: &ClientConfig) -> Result<(), ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(ConfigError::Io(path.to_owned(), err)),
    };
    // An empty one, too: it is how a folder is made portable.
    let text = if text.trim().is_empty() {
        DEFAULT_CONFIG.to_owned()
    } else {
        text
    };
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| ConfigError::Parse(path.to_owned(), e.to_string()))?;
    // `toml` writes nested structs as `[section]` tables, like a hand-written file.
    let new: toml_edit::DocumentMut = toml::to_string_pretty(config)
        .map_err(|e| ConfigError::InvalidSetting(e.to_string()))?
        .parse()
        .map_err(|e: toml_edit::TomlError| ConfigError::InvalidSetting(e.to_string()))?;
    let template: toml_edit::DocumentMut = DEFAULT_CONFIG.parse().expect("the template is TOML");
    merge(
        doc.as_table_mut(),
        new.as_table(),
        Some(template.as_table()),
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ConfigError::Io(parent.to_owned(), e))?;
    }
    write_atomic(path, doc.to_string().as_bytes()).map_err(|e| ConfigError::Io(path.to_owned(), e))
}

/// Copies `new` into `doc`: changed values are replaced (keeping their decor), arrays of tables
/// are replaced whole. Keys missing from `new` are left alone (unknown keys stay in the file).
/// What `doc` lacks comes with its comment in `template`.
fn merge(doc: &mut toml_edit::Table, new: &toml_edit::Table, template: Option<&toml_edit::Table>) {
    use toml_edit::Item;
    for (key, item) in new.iter() {
        let model = template.and_then(|t| t.get_key_value(key));
        let section = model.and_then(|(_, m)| m.as_table());
        if doc.get(key).is_none() {
            match (model, item) {
                (Some((model_key, Item::Value(_))), Item::Value(value)) => {
                    doc.insert_formatted(model_key, Item::Value(value.clone()));
                    continue;
                }
                (Some((_, Item::Table(section))), Item::Table(_)) => {
                    // Without the place it has in the template: after what is there.
                    let mut empty = toml_edit::Table::new();
                    *empty.decor_mut() = section.decor().clone();
                    empty.set_implicit(section.is_implicit());
                    doc.insert(key, Item::Table(empty));
                }
                _ => {}
            }
        }
        match (doc.get_mut(key), item) {
            (Some(toml_edit::Item::Table(existing)), toml_edit::Item::Table(new_table)) => {
                merge(existing, new_table, section);
            }
            (Some(toml_edit::Item::Value(existing)), toml_edit::Item::Value(new_value)) => {
                if existing.to_string().trim() != new_value.to_string().trim() {
                    let decor = existing.decor().clone();
                    *existing = new_value.clone();
                    *existing.decor_mut() = decor;
                }
            }
            (Some(existing), _) => {
                if existing.to_string() != item.to_string() {
                    *existing = item.clone();
                }
            }
            (None, toml_edit::Item::ArrayOfTables(a)) if a.is_empty() => {}
            (None, toml_edit::Item::Value(toml_edit::Value::Array(a))) if a.is_empty() => {}
            (None, _) => {
                doc.insert(key, item.clone());
            }
        }
    }
}

/// Changes one setting given as a dotted key (`buffer.group_minutes`) and a TOML value
/// (`10`, `true`, `"text"`; anything that does not parse is taken as a string). Returns the new
/// config, or an error if the key is unknown or the value has the wrong type.
pub fn set_value(
    config: &ClientConfig,
    key: &str,
    value: &str,
) -> Result<ClientConfig, ConfigError> {
    let mut root = toml::Value::try_from(config).expect("config serializes");
    let parsed = toml::from_str::<toml::Table>(&format!("v = {value}"))
        .ok()
        .and_then(|mut t| t.remove("v"))
        .unwrap_or_else(|| toml::Value::String(value.to_owned()));
    let parts: Vec<&str> = key.split('.').collect();
    let open = OPEN_TABLES
        .iter()
        .any(|t| key.starts_with(t) && key.len() > t.len() && key.as_bytes()[t.len()] == b'.');
    let mut node = &mut root;
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        let table = node
            .as_table_mut()
            .ok_or_else(|| ConfigError::InvalidSetting(format!("`{key}` is not a setting")))?;
        if last {
            if !table.contains_key(*part) && !open {
                return Err(ConfigError::InvalidSetting(format!(
                    "unknown setting `{key}`"
                )));
            }
            if table.get(*part).is_some_and(toml::Value::is_table) {
                return Err(ConfigError::InvalidSetting(format!("`{key}` is a section")));
            }
            table.insert((*part).to_owned(), parsed.clone());
            break;
        }
        node = table
            .get_mut(*part)
            .ok_or_else(|| ConfigError::InvalidSetting(format!("unknown setting `{key}`")))?;
    }
    root.try_into()
        .map_err(|e: toml::de::Error| ConfigError::InvalidSetting(format!("`{key}`: {e}")))
}

/// How [`write_atomic_with`] writes a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WriteOptions {
    /// Flushed to the disk before it replaces the old file, so even a power cut leaves the old
    /// or the new contents. Costs a disk flush; [`write_atomic`] always pays it.
    pub durable: bool,
    /// Readable by this user only (Unix; on Windows the per-user config directory is private).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub private: bool,
}

/// Writes through a temporary file and a rename, so a crash never leaves half a file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // What is renamed has reached the disk.
    write_atomic_with(
        path,
        bytes,
        WriteOptions {
            durable: true,
            private: false,
        },
    )
}

/// [`write_atomic`] with options. The temporary file has a name of its own (process and
/// counter), so two writers of the same file, here or in the other client, never write into
/// each other's half-written copy, and one left over by a crash is never read.
pub(crate) fn write_atomic_with(
    path: &Path,
    bytes: &[u8],
    options: WriteOptions,
) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a file path"))?;
    let mut tmp_name = name.to_owned();
    tmp_name.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(tmp_name);
    let result = write_new(&tmp, bytes, options).and_then(|()| replace(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return result;
    }
    if options.durable {
        sync_dir(path);
    }
    remove_stale(path, name);
    result
}

/// Makes the rename itself survive a power cut (Unix; NTFS journals it).
fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent()
        && let Ok(dir) = std::fs::File::open(if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        })
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Temporary files of `path` left by a crash in the middle of a write (they may hold tokens), and
/// the ones older versions used (`<stem>.tmp` and `<stem>.<pid>.<n>.tmp`). Only old ones: a fresh
/// one may be another process's write in progress.
fn remove_stale(path: &Path, name: &std::ffi::OsStr) {
    const STALE: Duration = Duration::from_secs(60);
    let Some(dir) = path.parent() else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let (prefix, legacy) = (
        format!("{}.", name.to_string_lossy()),
        path.with_extension("tmp"),
    );
    let stem_prefix = path
        .file_stem()
        .map(|stem| format!("{}.", stem.to_string_lossy()));
    // `<stem>.<pid>.<n>.tmp`
    let numbered = |entry_name: &str| {
        stem_prefix
            .as_deref()
            .and_then(|p| entry_name.strip_prefix(p))
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .and_then(|rest| rest.split_once('.'))
            .is_some_and(|(pid, n)| {
                [pid, n]
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
    };
    for entry in entries.flatten() {
        let entry_name = entry.file_name();
        let entry_name = entry_name.to_string_lossy();
        let ours = (entry_name.starts_with(&prefix) && entry_name.ends_with(".tmp"))
            || numbered(&entry_name);
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STALE);
        if (ours || entry.path() == legacy) && old && entry.path() != path {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn write_new(tmp: &Path, bytes: &[u8], options: WriteOptions) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if options.private {
        use std::os::unix::fs::OpenOptionsExt as _;
        open.mode(0o600);
    }
    let mut file = open.open(tmp)?;
    // `mode` only applies to a new file; a stale one of the same name keeps its own.
    #[cfg(unix)]
    if options.private {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    if options.durable {
        file.sync_all()?;
    }
    Ok(())
}

/// Renames `from` over `to`. On Windows a virus scanner or indexer that has `to` open for a moment
/// makes the rename fail, so it is tried again a few times.
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::io::ErrorKind;
        let mut tries: u64 = 0;
        loop {
            match std::fs::rename(from, to) {
                // Errors that waiting does not mend are returned at once.
                Err(err)
                    if tries < 5
                        && !matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) =>
                {
                    tracing::debug!("{} not replaced yet ({err}), trying again", to.display());
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(25 * tries));
                }
                result => return result,
            }
        }
    }
    #[cfg(not(windows))]
    std::fs::rename(from, to)
}

/// Watches `config.toml` and sends the newly loaded config on every change (debounced by
/// 250 ms). Returns the watcher, which must be kept alive.
pub fn watch(
    path: PathBuf,
    tx: mpsc::UnboundedSender<Result<Loaded, ConfigError>>,
) -> notify::Result<notify::RecommendedWatcher> {
    use notify::Watcher;

    // One waiting signal is enough: a burst of events (an editor saving, every write of this
    // client) is one reload, and nothing piles up while a reload waits.
    let (raw_tx, mut raw_rx) = mpsc::channel(1);
    let file_name = path.file_name().map(|n| n.to_owned());
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res
            && (event.kind.is_modify() || event.kind.is_create())
            && event
                .paths
                .iter()
                .any(|p| p.file_name() == file_name.as_deref())
        {
            let _ = raw_tx.try_send(());
        }
    })?;
    let dir = path.parent().unwrap_or(Path::new(".")).to_owned();
    std::fs::create_dir_all(&dir).map_err(notify::Error::io)?;
    watcher.watch(&dir, notify::RecursiveMode::NonRecursive)?;
    tokio::spawn(async move {
        let mut last: Option<String> = tokio::fs::read_to_string(&path).await.ok();
        while raw_rx.recv().await.is_some() {
            tokio::time::sleep(Duration::from_millis(250)).await;
            while raw_rx.try_recv().is_ok() {}
            let mut tries = 0;
            let text = loop {
                match tokio::fs::read_to_string(&path).await {
                    Ok(text) => break Some(text),
                    // Gone for a moment (an editor that deletes and writes again): not a change
                    // to the defaults. Taken in once it is back.
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => break None,
                    // Held open by another program for a moment, say.
                    Err(err) if tries < 4 => {
                        tries += 1;
                        tracing::debug!("{} not read yet ({err}), trying again", path.display());
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    Err(err) => {
                        tracing::warn!("{} not reloaded: {err}", path.display());
                        break None;
                    }
                }
            };
            let Some(text) = text else {
                continue;
            };
            if last.as_ref() == Some(&text) {
                continue;
            }
            let loaded =
                ClientConfig::parse(&text).map_err(|e| ConfigError::Parse(path.clone(), e));
            last = Some(text);
            if tx.send(loaded).is_err() {
                break;
            }
        }
    });
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #83: the child takes effect only with its parent on, and keeps its value meanwhile.
    #[test]
    fn animate_in_background_needs_animate_pictures() {
        let mut g = General {
            animate_unfocused: true,
            ..General::default()
        };
        assert!(g.animate_in_background());
        g.animate_pictures = false;
        assert!(!g.animate_in_background());
        assert!(g.animate_unfocused, "the child keeps its own value");
        g.animate_pictures = true;
        assert!(g.animate_in_background());
        g.animate_unfocused = false;
        assert!(!g.animate_in_background());
    }

    #[test]
    fn log_days_default_to_a_week() {
        let config: ClientConfig = toml::from_str("[general]\ntheme = \"x\"\n").unwrap();
        assert_eq!(config.general.log_days, crate::logs::DEFAULT_LOG_DAYS);
    }

    #[test]
    fn stand_ins_animate_unless_turned_off() {
        let config: ClientConfig = toml::from_str("[buffer]\ncompact = true\n").unwrap();
        assert!(config.buffer.animate_stand_ins);
        let config: ClientConfig = toml::from_str("[buffer]\nanimate_stand_ins = false\n").unwrap();
        assert!(!config.buffer.animate_stand_ins);
    }

    /// A setting changed in code is written exactly like the same setting typed as text, so
    /// moving the GUI to typed changes left `config.toml` as it was.
    #[test]
    fn typed_and_text_changes_write_the_same_file() {
        let dir = std::env::temp_dir().join(format!("hermes-cc-typed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let start = "# mine
[buffer]
compact = false # keep this comment
[unknown]
x = 1
";
        let (by_text, by_code) = (dir.join("text.toml"), dir.join("code.toml"));
        std::fs::write(&by_text, start).unwrap();
        std::fs::write(&by_code, start).unwrap();
        let config: ClientConfig = toml::from_str(start).unwrap();

        let mut text = set_value(&config, "buffer.compact", "true").unwrap();
        text = set_value(&text, "sidebar.width", "300").unwrap();
        text = set_value(&text, "buffer.date_format", "%e %B").unwrap();
        save(&by_text, &text).unwrap();
        let mut code = config.clone();
        code.buffer.compact = true;
        code.sidebar.width = 300;
        code.buffer.date_format = "%e %B".into();
        save(&by_code, &code).unwrap();

        let written = std::fs::read_to_string(&by_code).unwrap();
        assert_eq!(std::fs::read_to_string(&by_text).unwrap(), written);
        assert!(written.contains("# keep this comment") && written.contains("[unknown]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The settings with a few named values read like the strings they were: any case, and
    /// an unknown value is the default instead of a broken file.
    #[test]
    fn choices_read_leniently_and_write_as_before() {
        let config: ClientConfig = toml::from_str(
            "[general]
motion_speed = \"CALM\"
[voice]
share_resolution = \"bogus\"
mode = \"push_to_talk\"
",
        )
        .unwrap();
        assert_eq!(config.general.motion_speed, MotionSpeed::Calm);
        assert_eq!(config.voice.share_resolution, ShareResolution::default());
        assert_eq!(config.voice.mode, VoiceMode::PushToTalk);
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("motion_speed = \"calm\""), "{text}");
        assert!(text.contains("share_resolution = \"1080p\""), "{text}");
        let set = set_value(&config, "sidebar.position", "\"right\"").unwrap();
        assert_eq!(set.sidebar.position, SidebarPosition::Right);
    }

    #[test]
    fn the_template_has_every_setting_and_says_what_it_is_for() {
        let loaded = ClientConfig::parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(loaded.config, ClientConfig::default());
        assert_eq!(loaded.warnings, [""; 0]);

        fn missing(path: &str, all: &toml::Table, there: &toml::Table, out: &mut Vec<String>) {
            for (key, value) in all {
                let path = format!("{path}{key}");
                match (value, there.get(key)) {
                    (toml::Value::Table(all), Some(toml::Value::Table(there))) => {
                        missing(&format!("{path}."), all, there, out);
                    }
                    (_, Some(_)) => {}
                    (toml::Value::Array(_), None) if !path.contains('.') => {} // accounts
                    (_, None) => out.push(path),
                }
            }
        }
        let all = toml::Table::try_from(ClientConfig::default()).unwrap();
        let mut out = Vec::new();
        missing("", &all, &toml::from_str(DEFAULT_CONFIG).unwrap(), &mut out);
        assert_eq!(out, [""; 0], "not in default-config.toml");

        // A new file is the template; one with a few settings gets the rest with comments.
        let dir = std::env::temp_dir().join(format!("hermes-cc-template-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(CONFIG_FILE);
        save(&path, &ClientConfig::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);
        std::fs::write(&path, "# mine\n[voice]\nsounds = false # quiet\n").unwrap();
        let config = ClientConfig::load(&path).unwrap().config;
        save(&path, &config).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("# mine\n[voice]\nsounds = false # quiet\n"),
            "{text}"
        );
        assert!(
            text.contains("# Text size, 8 to 32.\nsize = 11\n"),
            "{text}"
        );
        assert!(text.contains("\n\n[font]\n"), "{text}");
        assert_eq!(ClientConfig::load(&path).unwrap().config, config);
        save(&path, &config).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "saving again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `docs/settings-app.md` is made from the template: `UPDATE_DOCS=1 cargo test` writes it.
    #[test]
    fn the_documentation_lists_these_settings() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/settings-app.md");
        let page = format!(
            "# Settings of the app\n\n\
             <!-- Made from crates/hermes-client-core/src/default-config.toml by \
             `UPDATE_DOCS=1 cargo test -p hermes-client-core`; don't edit it here. -->\n\n\
             `config.toml` with every setting, its default and what it is for. *Settings → About → \
             Settings file* opens its folder.\n\n\
             ```toml\n{DEFAULT_CONFIG}```\n"
        );
        if std::env::var_os("UPDATE_DOCS").is_some() {
            std::fs::write(path, &page).unwrap();
        }
        let there = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        assert!(there == page, "run it once with UPDATE_DOCS=1");
    }

    #[test]
    fn a_mistyped_line_does_not_cost_the_accounts() {
        let text = "[general]\ntheme = \"light\nlog_days = \"many\"\nstatus_seconds = 9\n\n\
                    [[instances]]\nid = \"a.org\"\nurl = \"https://a.org:7700\"\nusername = \"ann\"\n";
        let (fixed, removed) = without_errors(text);
        assert_eq!(removed, ["theme = \"light", "log_days = \"many\""]);
        let config = ClientConfig::parse(&fixed).unwrap().config;
        assert_eq!(config.general.status_seconds, 9);
        assert_eq!(config.instances[0].username, "ann");
        // Whatever it is, it ends.
        for junk in ["\u{0}\u{1}", "[[[[", "=\n=\n[a", "[[instances]]\nid = 1"] {
            assert!(
                ClientConfig::parse(&without_errors(junk).0).is_ok(),
                "{junk}"
            );
        }
    }

    #[test]
    fn defaults_match_the_plan() {
        let c = ClientConfig::default();
        assert_eq!(c.general.theme, "dark");
        assert_eq!(c.buffer.group_minutes, 7);
        assert_eq!(c.voice.vad_sensitivity, -50);
        assert_eq!(c.keys["command_bar"], "Ctrl+K");
        // Round trip.
        let text = toml::to_string(&c).unwrap();
        assert_eq!(ClientConfig::parse(&text).unwrap().config, c);
    }

    #[test]
    fn unknown_keys_are_warnings() {
        let loaded = ClientConfig::parse(
            r#"
            colour = "red"
            [buffer]
            group_minutes = 3
            groop = 1
            [voice]
            overlay_click_through = true
            [keys]
            anything = "F1"
            [tui.keys]
            join_voice = "J"
            [[instances]]
            id = "example.com"
            url = "https://example.com:7700"
            username = "alice"
            token = "should not be here"
            "#,
        )
        .unwrap();
        assert_eq!(loaded.config.buffer.group_minutes, 3);
        assert_eq!(loaded.config.instances[0].url.host, "example.com");
        assert!(loaded.config.instances[0].autoconnect);
        assert_eq!(
            loaded.warnings,
            [
                "unknown key `buffer.groop` (ignored)",
                "unknown key `colour` (ignored)",
                "unknown key `instances[].token` (ignored)",
            ]
        );
    }

    /// #100: an account from before keeps its id; a second account on the same server gets one
    /// of its own; signing in again finds the saved one.
    #[test]
    fn accounts_on_one_server_get_their_own_ids() {
        let loaded = ClientConfig::parse(
            r#"
            [[instances]]
            id = "example.com"
            url = "https://example.com:7700"
            username = "alice"
            [[instances]]
            id = "other.org"
            url = "https://other.org:7700"
            username = "alice"
            "#,
        )
        .unwrap();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let mut c = loaded.config;
        let host = HostPort::parse("example.com").unwrap();
        assert_eq!(c.account_id_for(&host, "alice"), "example.com");
        assert_eq!(c.account_id_for(&host, "ALICE"), "example.com");
        let alt = c.account_id_for(&host, "Bob");
        assert_eq!(alt, "bob@example.com");
        let new = HostPort::parse("new.net:9000").unwrap();
        assert_eq!(c.account_id_for(&new, "bob"), "new.net:9000");
        c.instances
            .push(InstanceEntry::new(alt.clone(), host.clone(), "bob".into()));
        assert_eq!(c.account_id_for(&host, "bob"), alt);
        assert_eq!(c.accounts_on_server_of(&alt), ["example.com", alt.as_str()]);
        assert_eq!(c.accounts_on_server_of("other.org"), ["other.org"]);
        // Colours: old entries by place, a new one the first free.
        assert_eq!(c.account_colour("example.com"), Some(0));
        assert_eq!(c.account_colour("other.org"), Some(1));
        assert_eq!(c.next_account_colour(), 3);
        c.instances[2].colour = Some(9);
        assert_eq!(c.account_colour(&alt), Some(1), "kept inside the palette");
        // Round trip with the new fields.
        c.instances[0].paused = true;
        c.instances[0].presence = "dnd".into();
        let text = toml::to_string(&c).unwrap();
        let back = ClientConfig::parse(&text).unwrap();
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert_eq!(back.config, c);
    }

    #[test]
    fn rail_dot_is_a_child_of_account_colours() {
        let mut g = General::default();
        assert!(g.rail_account_dot());
        g.account_colours = false;
        assert!(!g.rail_account_dot() && g.account_dot);
    }

    #[test]
    fn hint_scroll_delay_defaults_for_older_files() {
        let config: ClientConfig = toml::from_str(
            "[general]
theme = \"dark\"",
        )
        .unwrap();
        assert_eq!(config.general.hint_scroll_delay_ms, 500);
    }

    #[test]
    fn wrong_types_are_errors() {
        assert!(ClientConfig::parse("[buffer]\ngroup_minutes = \"seven\"").is_err());
    }

    #[test]
    fn set_value_checks_keys_and_types() {
        let c = ClientConfig::default();
        let c = set_value(&c, "buffer.group_minutes", "10").unwrap();
        assert_eq!(c.buffer.group_minutes, 10);
        let c = set_value(&c, "general.theme", "light").unwrap();
        assert_eq!(c.general.theme, "light");
        let c = set_value(&c, "tui.keys.join_voice", "j").unwrap();
        assert_eq!(c.tui.keys["join_voice"], "j");
        assert!(set_value(&c, "buffer.nope", "1").is_err());
        assert!(set_value(&c, "buffer", "1").is_err());
        assert!(set_value(&c, "buffer.group_minutes", "many").is_err());
    }

    #[test]
    fn atomic_writes_replace_whole_files_only() {
        let dir = std::env::temp_dir().join(format!("hermes-cc-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CONFIG_FILE);
        write_atomic(&path, b"first").unwrap();
        // What a crash in the middle of a write leaves: a temporary file, and the old file whole.
        let stale = dir.join(format!("{CONFIG_FILE}.{}-0.tmp", std::process::id()));
        std::fs::write(&stale, b"half of a ne").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        // Writing again replaces the file over the existing one, whatever is lying around.
        let options = WriteOptions {
            durable: true,
            private: true,
        };
        write_atomic_with(&path, b"second", options).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names.len(),
            2,
            "a fresh leftover may be a write in progress: {names:?}"
        );
        assert!(names.contains(&CONFIG_FILE.to_owned()));
        // An old one goes, and so does the temporary file of older versions.
        let legacy = dir.join("config.tmp");
        std::fs::write(&legacy, b"old").unwrap();
        let numbered = dir.join("config.4242.7.tmp");
        std::fs::write(&numbered, b"old").unwrap();
        let an_hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        for old in [&stale, &legacy, &numbered] {
            std::fs::File::options()
                .write(true)
                .open(old)
                .unwrap()
                .set_modified(an_hour_ago)
                .unwrap();
        }
        write_atomic(&path, b"third").unwrap();
        assert!(!stale.exists() && !legacy.exists() && !numbered.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"third");
        // Not a file.
        assert!(write_atomic(Path::new("/"), b"x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_keeps_comments_and_unknown_keys() {
        let dir = std::env::temp_dir().join(format!("hermes-cc-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(CONFIG_FILE);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            "# my settings\n[buffer]\ngroup_minutes = 3 # short groups\nfuture_key = 1\n",
        )
        .unwrap();
        let mut c = ClientConfig::load(&path).unwrap().config;
        c.buffer.group_minutes = 5;
        c.instances.push(InstanceEntry::new(
            "example.com".into(),
            HostPort::parse("example.com").unwrap(),
            "alice".into(),
        ));
        save(&path, &c).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my settings"), "{text}");
        assert!(text.contains("group_minutes = 5 # short groups"), "{text}");
        assert!(text.contains("future_key = 1"), "{text}");
        assert!(text.contains("[[instances]]"), "{text}");
        assert_eq!(ClientConfig::load(&path).unwrap().config, c);

        c.instances.clear();
        save(&path, &c).unwrap();
        assert!(
            ClientConfig::load(&path)
                .unwrap()
                .config
                .instances
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_default_share_limit_becomes_automatic_once() {
        let old = "[voice]\nshare_max_mbps = 8\n";
        let config = ClientConfig::parse(old).unwrap().config;
        assert_eq!(config.voice.share_max_mbps, 0);
        assert!(config.voice.share_limit_automatic);
        // A limit picked by hand stays, also 8 picked after the change.
        let chosen = "[voice]\nshare_max_mbps = 16\n";
        assert_eq!(
            ClientConfig::parse(chosen)
                .unwrap()
                .config
                .voice
                .share_max_mbps,
            16
        );
        let again = "[voice]\nshare_max_mbps = 8\nshare_limit_automatic = true\n";
        assert_eq!(
            ClientConfig::parse(again)
                .unwrap()
                .config
                .voice
                .share_max_mbps,
            8
        );
        assert_eq!(ClientConfig::default().voice.share_max_mbps, 0);
    }
}
