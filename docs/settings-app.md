# Settings of the app

<!-- Made from crates/hermes-client-core/src/default-config.toml by `UPDATE_DOCS=1 cargo test -p hermes-client-core`; don't edit it here. -->

`config.toml` with every setting, its default and what it is for. *Settings → About → Settings file* opens its folder.

```toml
# Hermes settings. Everything here can also be changed in the app (Settings), which writes this
# file; your own comments stay. After editing it by hand, restart Hermes.
#
# Something wrong in here? Hermes says which line when it starts. A setting you delete is
# written again with its default. Your accounts are at the end ([[instances]]); passwords are never
# in this file.
#
# Your own servers to pick from when you add an account:
# [[servers]]
# name = "Friends"
# address = "chat.example.com"

[general]
# Which theme to use: "dark", "light", "high-contrast", "neko", or a file from the themes folder.
theme = "dark"
# Use the two themes below instead, whichever the system is in: light or dark.
theme_follows_system = false
theme_light = "light"
theme_dark = "dark"
# Start in the tray, without a window.
start_minimized = false
# Closing the window keeps Hermes running in the tray (not on Linux).
close_to_tray = true
# Look for new versions, on start and every six hours.
check_for_updates = true
# Install a new version on start without asking.
auto_update = false
# Start Hermes when you sign in to the computer.
start_on_login = false
# How many seconds a notice stays.
status_seconds = 5
# Minutes without input until you show as idle; 0 = never.
auto_idle_minutes = 10
# The status you chose last: "online", "idle", "dnd" or "invisible".
presence = "online"
# No sliding or fading, whatever the system says.
reduce_motion = false
# How fast things slide and fade: "snappy", "normal" or "calm".
motion_speed = "normal"
# How people's pictures are cut: "circle" or "squircle" (a rounded square).
avatar_shape = "circle"
# The mouse wheel glides instead of jumping.
smooth_scroll = true
# How far one notch of the wheel goes; 1.0 = the plain distance.
scroll_speed = 1.25
# GIFs and other moving pictures move.
animate_pictures = true
# They keep moving while another window has the focus.
animate_unfocused = false
# Where downloads go; empty = the Downloads folder.
download_dir = ""
# Ask for a place for each download.
ask_where_to_save = false
# Show what only developers need, such as copying IDs from menus.
developer_mode = false
# While a screen reader runs: read out new messages of the open chat as they come.
read_new_messages = true
# Experimental: a call and chats can open in windows of their own.
experimental_windows = false
# Portable mode only: keep sign-ins and encryption keys in tokens.toml in this folder instead of
# the system's credential store. Whoever has the folder is then signed in as you.
sign_ins_in_folder = false
# How many days of old logs to keep (1 to 90).
log_days = 7
# How long the pointer rests on a long description before it scrolls, in milliseconds.
hint_scroll_delay_ms = 500
# With several accounts: rows and the message box show each account's colour.
account_colours = true
# With several accounts: server icons carry a dot in their account's colour.
account_dot = true
# Kept by Hermes: the "More" parts open in the settings.
folded_settings = []
# Kept by Hermes: chats that had windows of their own.
chat_windows = []
# Kept by Hermes: the crash report offered last.
crash_offered = ""

[font]
# The font for everything, by name; one that is not installed falls back to the one Hermes brings.
family = "JetBrainsMono Nerd Font"
# The font for code.
mono_family = "JetBrainsMono Nerd Font"
# Text size, 8 to 32.
size = 11
# Makes everything larger or smaller; 1.0 = normal.
ui_scale = 1.0
# How much larger titles are than the text.
heading_extra = 4

[sidebar]
# The side the sidebar is on: "left" or "right".
position = "left"
# Its width.
width = 240
# Show who is in a voice channel below it.
show_voice_users = true
# Width of the member list.
member_list_width = 232
# Width of the pane a thread opens in.
thread_width = 380
# Show the member list beside a chat.
show_members = true
# Show the sidebar (Ctrl+B).
visible = true
# Mark channels with new messages.
show_unread_dots = true
# Show how often you were mentioned.
show_mention_counts = true
# Kept by Hermes: the order of the servers.
server_order = []

# Kept by Hermes: which of your accounts you used last on a server they share.
[sidebar.server_account]

[buffer]
# Show people's pictures beside messages.
show_avatars = true
# How times look: %H:%M = 14:05, %I:%M %p = 02:05 PM.
timestamp_format = "%H:%M"
# How the date between days looks.
date_format = "%B %e, %Y"
# Messages by one person this many minutes apart share one name and picture.
group_minutes = 7
# Enter sends and Shift+Enter makes a new line; false = the other way round.
enter_sends = true
# Show pictures in the chat.
image_previews = true
# Show who is typing.
show_typing = true
# Draw bold, code and the like; false shows messages as they were typed.
markdown = true
# One line per message: time, small picture, name and text.
compact = false
# Show what you write formatted above the message box.
composer_preview = false
# Fetch linked pages to show their title and picture. The site then sees your address.
link_previews = false
# Size of pictures and videos in the chat, in percent (25 to 300).
media_scale = 100
# The reactions offered first, separated by spaces.
quick_reactions = "👍 ❤️ 😂 😮 😢 🎉 👀 🔥"
# Kept by Hermes: the emoji you used last.
recent_emoji = ""
# The scrambled text of messages this device can't read keeps moving.
animate_stand_ins = true

[voice]
# What joins a voice channel: "double_click" or "single_click".
join_on = "double_click"
# Microphone and speakers by name; "default" = the system's.
input_device = "default"
output_device = "default"
# Volumes; 1.0 = 100 %.
input_volume = 1.0
output_volume = 1.0
# When the microphone is on: "voice_activity" or "push_to_talk".
mode = "voice_activity"
# The push-to-talk key.
ptt_key = ""
# Mutes you while you hold it, with voice activity. Written like the key above; empty = none.
push_to_mute_key = ""
# How long the microphone stays on after letting go of it, in milliseconds.
ptt_release_delay_ms = 150
# How loud you must be for voice activity, in dB: closer to 0 = louder.
vad_sensitivity = -50
# How long voice activity stays on after you stop, in milliseconds.
vad_hold_ms = 300
# Only loudness counts for voice activity, not whether it sounds like speech.
vad_level_only = false
# Remove background noise.
noise_suppression = true
# Bring your voice to the same loudness.
auto_gain = false
# How loud that is, in dB.
agc_target_db = -18
# Remove what your speakers play from the microphone.
echo_cancellation = false
# Turn down shares and media while someone speaks, by this many dB.
ducking = false
ducking_db = 12
# Really close the microphone while muted, so the system shows it as unused.
close_mic_when_muted = false
# Send extra data to make up for lost packets.
opus_fec = true
# Send nothing while it is silent.
opus_dtx = true
# Sounds when people join, leave and mute, and their volume.
sounds = true
sounds_volume = 0.6
# Volume of sound and video files in chats.
media_volume = 1.0
media_muted = false
# The camera to use; empty = the first one. It never turns on by itself.
camera = ""
# The screen to share; empty = the main one.
share_screen = ""
# The largest size a share is sent at: "720p", "1080p", "1440p", "2160p" or "native".
share_resolution = "1080p"
# Pictures per second of a share, at most 60.
share_fps = 60
# What a share keeps when it can't keep up: "smoothness", "mixed" or "clarity".
share_preference = "smoothness"
# The most a share sends, in Mbit/s; 0 = automatic.
share_max_mbps = 0
# Send what the computer plays too, but not Hermes itself.
share_sound = true
# When you share a window, others hear only its program (a browser with all its tabs); false:
# everything your computer plays.
share_only_window_sound = true
# Show numbers on shares (frame rate, delay, bitrate).
share_stats = false
# The voice overlay: who is in the call, on top of other apps.
overlay = false
# How visible it is, 0 to 1.
overlay_opacity = 0.85
# Its corner: "top_left", "top_right", "bottom_left" or "bottom_right".
overlay_corner = "top_left"
# The screen it is on; empty = the main one.
overlay_screen = ""
# Show names beside the pictures.
overlay_names = true
# A dark shadow, so it is readable on bright games.
overlay_shadow = true
# Kept by Hermes: what the desktop lets it share again (Wayland).
share_restore_token = ""
# Kept by Hermes: the share limit was moved to automatic.
share_limit_automatic = true

[notifications]
# Notifications at all, and their sound.
enabled = true
sound = true
# Show the text of the message in them.
show_preview = true
# Flash the taskbar button.
flash_taskbar = true
# Which messages pop up: direct messages, mentions, everything else.
toast_dms = true
toast_mentions = true
toast_other = true
# Which messages make a sound.
sound_dms = true
sound_mentions = true
sound_other = true
# No notifications between these times, such as "22:00" and "08:00"; empty = always.
quiet_from = ""
quiet_to = ""
# Calls ring between those times, too.
quiet_let_calls = false
# Words that notify you like a mention, separated by spaces.
keywords = ""

[privacy]
# Others see that you are typing.
send_typing = true
# The server keeps what you have read, so your other devices know too.
send_read_marks = true
# Searches never leave this device; older unencrypted messages are then not found.
local_search_only = false
# Warn when a chat is not encrypted: "every" time, the "first" time in each chat, or "never".
warn_unencrypted = "first"
# Your server may see this computer's name in your list of devices.
send_device_name = true
# Kept by Hermes: the chats that warning was shown for.
warned_unencrypted = []
# Kept by Hermes: you were asked about a recovery key.
recovery_suggested = false

[plugins]
# Also allows plugins that are programs of their own. They are not locked in: they can read and
# change everything you can, on this computer and in Hermes. Leave it off unless you made them.
allow_unsafe = false

# Shortcuts, as action = "keys". The names are listed in Settings, Keybinds, and in the user guide.
[keys]
command_bar = "Ctrl+K"
toggle_deafen = "Ctrl+Shift+D"
toggle_mute = "Ctrl+Shift+M"

# Shortcuts of the terminal client.
[tui.keys]
```
