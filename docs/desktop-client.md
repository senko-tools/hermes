# The desktop client

Start here in a new session. Where things are and the rules that keep them in one place: `docs/codebase.md`.
Reasons and history are in `docs/DECISIONS.md` (2026-11-07 entries), encryption in
`docs/e2ee.md`.

## The crate
`crates/hermes-gui`, binary `hermes`, on gpui through `gpui-kit =0.10.0`. It replaced the iced client in 1.2.0.

Testing on the developer's PC needs a scratch server and its own config dir; see "How the window was tested".

## How it is built
- **One root view**, `Shell` in `src/shell/` (state in `mod.rs`, drawing in `render.rs`), owns the state. Each feature's module adds `impl Shell` blocks.
- **Async:** `main` owns a tokio runtime and keeps it entered on the UI thread, because `Core` calls
  `tokio::spawn`. `Shell::run(cx, work, then)` runs `work` on tokio and `then` on the UI thread, with the window.
- **Plain logic without UI:** `tree`, `rows`, `markup`, `menu_entries`, `collapsed`,
  `single_instance`, `watchdog`, `open`, `desktop/`, `screen/` (capture and codecs), `keybinds`, `ptt`.
- **Sizes:** use `theme::px`, never gpui's `px`: it applies the UI scale. Text sizes are the roles
  `theme::heading_size()`, `body_size()`, `secondary_size()` and `caption_size()`. `font.size` draws 3 px larger than
  its value (the default 11 means 14 px).
- **Colours:** `theme::*()` functions read the active theme, a thread-local, so they work anywhere.
  `theme::apply_to_kit` colours the kit's widgets; kit buttons read `button_primary` etc., not `primary`.
- **Dialogs** are the shell's own (`modal::dialog`), since the kit's rebuild from a closure without our state.

## Decided by the developer
- **Clicks:** every click, left or right, acts on mouse up, never mouse down. Do not use the kit's
  `context_menu` (it opens on press); use `Shell::with_menu` in `src/menu.rs`. Left clicks: `on_click`.
  Exceptions: drags and placing the text cursor start on press, and the kit's menus close on press
  when clicking outside them.
- **Look:** sizes like Discord's (34 px rows, 40 px avatars, 240 px sidebar, 72 px rail).
  JetBrainsMono Nerd Font and Material icons.
- **Title bar (changed 2026-11-07):** the native Windows one, showing the page and space (`general | Space - Hermes`).
  The bar over the main panel only holds the page's buttons and fields.
- **Left column:** rail and sidebar share one background with a border between them; the voice and user panels span
  both at the bottom. A highlighted voice channel's block includes the people in it (from the developer's screenshot).
- **Rail, like Discord's:** a column of icons on the far left. The top icon is the app icon (feather,
  maybe custom later) and opens Friends. The others are spaces; selecting one shows its channels in the
  sidebar and opens the channel last open in it, else its first text channel. Spaces are not a dropdown.
- **Friends:** the sidebar lists DMs and group DMs; the main panel has Online, All, Pending and People tabs.
  Opening someone opens the DM.
- **Instances:** hidden from the sidebar unless none is saved or one needs attention. Their actions are in the menu
  of the rail's plus, the empty rail space, Friends' empty sidebar space, and the user panel.
- **Network graph:** the voice panel's connection line opens live graphs of latency, loss and bandwidth, over 1, 5 or 15 minutes.
- **Responsibility:** the developer left share video and the tray to Claude's judgement.
- **Words (2026-11-08):** spaces are called "servers" in everything the user reads (code, config keys and
  the protocol keep `space`). Instances stay "instances".
- **Hover (2026-11-08):** most things turn the accent colour under the pointer (`icon_button`, chips, nav
  items, channel rows, people under voice channels, who also get a background since 2026-11-10). Inside a
  highlighted voice block the rows are inset pills that leave its bar alone (2026-11-11); since 2026-11-18 the
  pill is the block's own hover tint (`RowState::block_hover`, a wash of its bar colour where a theme's hover
  equals its fill), inset 2 px top and bottom, fading on the hover spring, and the text brightens instead of
  turning accent. The open channel and the voice channel I am in keep their text and icon under the pointer.
  Rail icons tint a little towards the accent under the pointer on the same spring as their shape. People in member lists, messages, search results and
  emoji keep a background hover. `group_hover` only recolours icons (svg): gpui ignores it for text in
  plain divs, so text takes a direct `.hover` on its row.
- **Voice buttons:** `voice::voice_button` with a `Look`: mute and deafen grey while off and red while
  on, leave the muted-mic red, share accent while sharing; toggles animate with a gpui spring. Share sits
  next to leave in the voice panel, and the room I am in has a floating call bar (share, mute|deafen,
  leave). The header has no Leave button.
- **One client per config directory:** a lock file (`hermes.lock`) plus the link pipe; a second launch
  hands over and exits, also while the first is still starting.
- **Voice while alone:** no audio is sent while nobody else is in the room (`voice_has_listeners`).
- **Mentions:** typed and completed as `@name`, `@name#1234`, `@role`, `#channel`;
  `view::resolve_mentions` turns them into markup on send, `readable_mentions` back for editing.
- **Menus:** the rail's empty space and plus list only the instances; the empty space under a server's
  channels offers Create Channel, Create Category and Invite to Server. A person's menu (member lists,
  voice rows, tiles) has Profile, Volume…, Mute for me, and for moderators server mute/deafen,
  Move to and Disconnect, checked like the server checks them. Negative entries are red
  (`Action::is_negative`); only `is_destructive` ones are confirmed.
- **Motion (2026-11-10):** one rail pill springs between servers. Pages, settings tabs and the sidebar's
  list fade in where they are, without sliding (`theme::enter`, `theme::FADE` = 120 ms). The main page
  dips: the page that left is drawn while it fades out (`Shell::leaving`), then the new one fades in
  (`theme::enter_after_dip`), so the two never show at once; except
  voice pages (they hold share video) and one result page to another (they share a search field).
  Popups opened by a click (network, volume, profile) go through `modal::popup`. Right-click menus
  keep their own placement.
- **Motion, round 18 (2026-11-11):** things that change under the pointer note it in `Shell::hovered`
  (`hover.rs`: `track_hover`, `is_hovered`, `HOVER_SPRING`) and spring towards it, since gpui's `.hover`
  switches at once. Springs start at their target when they mount, so a row scrolled back into the
  virtual chat list never replays one; fades keyed by an id do replay, so in the chat they only play for
  what is new (a message less than 1.5 s old, a thumbnail that just arrived, a chip new on a message
  already drawn). Dialogs, popups, menus, the status line and the voice panel also play their way out:
  close them with `Shell::close_later(id, clear, cx)` (`modal.rs`), never by setting the field to `None`,
  and call `cancel_closing(id)` where they open. Durations: `theme::FADE` (120 ms) for fades,
  `modal::POP` (150 ms) for dialogs and popups. Voice buttons (`Shell::voice_button`, `OnHover`):
  sharing turns into a red stop button under the pointer, muted and deafened stay red and crossed out (the pointer only deepens the red; changed 2026-11-18),
  Leave grows into a red "Leave" pill in the call bar; the sidebar's voice panel is narrow, so its Leave
  keeps its square and only fills red (`OnHover::Fill { grow }`, 2026-11-18).
  Speaking rings are not paced by the motion speed: they light up in about 50 ms and fade in about 120 ms
  (`ring_spring`), since a slower spring from rest read as a delay. Divs cannot be scaled in gpui: grow their size instead (tiles, the
  rail's pills, badges), and draw rings as an overlay (`theme::border_width`) so the content never moves.
  Hard-coded corner radii are only for circles and pills; cards and popups use the theme's shape.
- **People (2026-11-10):** a left click on someone (voice rows, member lists, a name or picture in the chat)
  opens their profile beside it (`Shell::open_profile`); the right click opens their menu. Voice rows turn
  the accent colour with a hover background; names in the chat underline under the pointer.
- **Popups hug what was clicked (2026-11-10):** elements with a menu (`with_menu`) and the buttons that open
  popups (`hug_target`, the network line) note their painted bounds (`popup_trigger`). A popup sits beside the
  smallest of them under the click, 12 px away, on the side towards the window's middle (above or below
  when there is no room beside it), and follows the click only within that element (`modal::hug`).
- **Connection icon (2026-11-10):** a fixed 20 px slot between my name and the voice buttons: grey-green when
  connected, amber and pulsing after 3 s of reconnecting, red when the connection gave up or the session
  ended. Its tooltip lists each instance; a click reconnects. The sidebar only shows instances that need the
  person (sign in, failed), and the chat's "reconnecting" banner waits 15 s.
- **Voice on the rail (2026-11-10):** a server's icon gets a round chip with a speaker inside its top-right
  corner (so the rail's edge never cuts it) while people I can see are in its voice channels; the
  tooltip says how many. It is accent when I am there too (on the selected, accent icon only the speaker
  is), and pops in on a spring.
- **Scrolling:** `smooth_scroll.rs` catches wheel notches at the root and replays them as eased pixel
  scrolls, 1.25x the old distance. Touchpad pixel scrolls and Ctrl+wheel pass through.
- **Pictures:** server icons and avatars fill their shape (`ObjectFit::Cover`). Picking one opens the
  crop view (`crop.rs`), which uploads a square PNG of at most 512 px. Avatars, banners and server
  icons may be at most 10 MB (`PICTURE_MAX_BYTES`): the picked file, what is uploaded after
  cropping, and on the server. Other images keep `max_upload_mb`. The crop view opens on the first
  frame; an animation joins it once decoded.
- **A deleted channel** reopens the most recent remaining channel of its server (a voice channel only
  shows its room); Friends opens only when the server is gone.
- **Media (2026-11-08):** sound files get a waveform card and videos (mp4, mkv, mov, webm and more)
  an inline player with full view; nothing loads before play is clicked, and videos keep playing
  while the window is unfocused. `src/media/` runs `ffmpeg`/`ffprobe` as child processes (beside
  `hermes.exe` first, then the PATH) and hands them the file over a loopback-only HTTP
  address with range requests, so decrypted DM media never touches disk. Since 2026-11-11 a file that
  can be read in parts (plain, or sealed in pieces, see `docs/e2ee.md`) streams: each request FFmpeg
  makes is read from the server as it goes (`serve::Source::Remote`, parts of 256 KiB doubling to
  4 MiB, the next fetched while the last is written; up to 64 MB of parts kept per file). Others are
  still fetched whole first. The log says how long opening, the first sound and the first picture
  took. The sender's client
  measures a sound's waveform and a file's length (`Attachment.waveform`, `duration_ms`); without
  them the waveform grows in while the file plays. The release bundles BtbN's LGPL FFmpeg build;
  on Linux FFmpeg must be installed (`apt install ffmpeg`). Installers built by hand need it in
  `target/ffmpeg` (see `release.yml`).
  A paused file runs no FFmpeg process (they start again where it was), all files share one sound
  output, and a paused file is let go after 15 s off screen or when paused files pass 64 MB; it
  plays on from where it was. The whole waveform, and a video's bar, is a seek bar: a press starts
  scrubbing, followed by window-level mouse listeners (`media_scrub_catcher`, also over the full
  view), and the seek happens on release; moving the bar never starts a file. Ctrl+wheel over a
  file, the slider that opens from its speaker, or the plain wheel in the full view set one volume
  for all media (`voice.media_volume`, `voice.media_muted`); the plain wheel over a card scrolls the
  chat. The speaker and slider are one hover area, so moving between them cannot close it; they share
  a pill, the slider has a round knob, opens and closes on a spring, and its fill follows the volume on a
  quick spring. Downloading and
  the like are in each file's right-click menu. Video controls sit over the picture and fade
  2 s after the mouse rests while playing. Uploads larger than the server's `max_upload_mb` are
  refused before sending (the server checks too).
- **Selecting text (2026-11-10):** chat text (names, times, messages, code, file names) is selected by dragging, across
  messages too, in `selection.rs`. Like a browser: a double click selects a word (`word_at`: letters, digits and `_`,
  with `'` and `.` inside a word; a run of spaces; or one other character), a triple click the message's whole
  text, and a drag after either grows by words or whole messages. The line cursor shows over the whole message
  row; a press in its empty space starts from the message's nearest text. Names, links and files keep their
  own cursor. A drag or a multi-click never counts as a click. Ctrl+C or the message's menu copies it.
- **Message spacing (2026-11-10):** inside a group, the space between two messages is split evenly between
  them (`rows::padding`), so a hovered message's highlight has as much room under it as over it while what is
  shown keeps its spacing: a file that starts a message is as far from the file above as from text. While the
  pointer is over a file its message is not highlighted (`Shell::hovered_file`, set in `with_file_menu`).
  Do not use `block_mouse_except_scroll` for this: it makes the root's `on_mouse_up_out` fire and breaks menus.
- **Compact messages (2026-11-10):** `buffer.compact` lays a message out like Vencord's compact mode: the time
  in a column of its own, an 18 px picture, the name and the text on one line, wrapped lines under the text,
  files and reactions under the picture. Follow-ups show only their text, their time on hover.
- **Files:** every file has its own right-click menu (`Target::File`, `Shell::with_file_menu`). gpui calls an element's
  listeners last added first, so what stops an event is added before the menu (`with_own_menu`).
- **Encryption settings:** a server's settings have an Encryption tab (`key_settings.rs`) with its rules, each
  channel's, and who is waiting to be approved. See `docs/e2ee.md`.
- **Last online:** on the profile card, from `GET /users/{id}`; "Online now" while they look Online or DND.
- **Animated pictures:** GIFs, animated WebP and APNG move in the chat, as avatars, server icons and
  profile banners, only while the window has the focus. An `img` needs an `.id(...)` for gpui to
  step through its frames.
- **Level meter:** up to 60 fps, only while the bar moves; it holds `FineTimers` (1 ms Windows timers)
  while the Voice tab shows, since 15.6 ms timer ticks made it stutter.

- **Share picker (2026-11-18):** `share_picker.rs`, a panel over most of the window (40 px margin, at most
  1080 wide): screens on top, a labelled rule, windows below in a scrolling grid. Every card is the same
  size and rows are centred; the panel is at most 1400 wide and cards are 230 to 320 px, as many per row
  as fit at 230 and stretched to fill it (`card_layout`), pictures 16:9 (`flex_wrap` + `justify_center`, like the voice
  tiles). Pictures come from `capture::sources(true)` on a blocking thread every 2.5 s while it is open
  (about 1 s for ten windows in release; the first listing comes without pictures so the cards show at
  once). Minimized windows and windows without a picture get a card with its own lighter face and a border. A click selects, Share (or a double click) saves
  `voice.share_screen` and starts; the footer holds resolution, frame rate, preference and a Share sound switch (as in Settings).
- **Unencrypted chats (2026-11-18):** encrypted is the normal case and shows no mark (messages lost
  their grey lock). Unusual ones carry a muted word after the time, like "edited" (2026-12-10:
  `encryption::lock_label`: "not encrypted", "no key", "unverified"; the reason for "no key" is its tooltip), and a
  change of mark starts a new group (`view::is_grouped`). A chat the server can read has an amber note above its composer, always, and
  opening one shows a popup (`unencrypted.rs`) as `privacy.warn_unencrypted` says: `every`, `first`
  (default; the chats seen are in `privacy.warned_unencrypted`) or `never`. The popup's "Show this:"
  choices and the Privacy setting write the same value in `config.toml`; it never goes to the server.
- **Soft sounds (2026-11-09):** every sound stays at or under 660 Hz with a slow attack; a test holds them to it. Toasts
  are silent and the app plays its own ping.
- **Sizes:** `assets::icon` and the shell go through `theme::px`, so icons follow the UI scale.
- **Local data:** drafts, unsent messages (with their nonces, so one that did arrive is not sent twice),
  notes and names given to people live sealed in the key ring file.
- **Several accounts as one (#100, 2026-12-05):** nothing of this shows with one account.
  - Ids: an account keeps `host[:port]` as its `InstanceId`; a further account on the same server gets
    `username@host[:port]` (`ClientConfig::account_id_for`), so nothing was migrated. Networking uses
    `InstanceEntry.url`; text uses `Core::account_label` ("Name · host"); message links use
    `Core::server_address`, never the id.
  - Colours: `InstanceEntry.colour` indexes an 8-colour palette (`accounts.rs`, tinted towards the text
    colour); rows get a 2 px bar (`account_bar`) and, on hover, a 14 px picture of me there
    (`account_hover_mark`, group `ACCOUNT_ROW`). Appearance › Accounts turns colours off, and the rail dot is
    their child setting.
  - Home: one DM list for every account, newest first by last message id (`tree::merged_dm_rows`), one
    "New message" on the heading. The user panel there is all of me (picture stack, shared status); its
    card lists the accounts, the right click sets the shared status.
  - Rail: a server several accounts are in (same address and space id) is one icon with a split dot (up
    to 4 colours, then neutral). The user panel there picks the account; `sidebar.server_account`
    remembers it per server.
  - Status: the shared one goes to every account without its own (`InstanceEntry.presence`); "Only for
    this account" sets one. Pause (kept across restarts) starts the account offline; Mute stops its
    toasts, sounds and ringing. A message two accounts see notifies once.
  - Search from Home covers all accounts (`Key::SearchAll`, newest first, totals added up); chips move
    a search between this server, this account and all accounts.

## Updates

The app updates itself (`hermes-client-core/src/updater.rs`, `hermes-gui/src/updater_window.rs`).
Small updates come from update stores ([update-hosting.md](update-hosting.md)): a signed manifest lists
every file of the app (path, size, SHA-256), with each file compressed and patches from the last six
releases' files. A patch is made as bsdiff and as zstd (the old file as the reference), and the smaller
one is kept. The app hashes its own files and downloads nothing for unchanged ones (FFmpeg, usually), a
patch where it has a file a patch starts from, and the whole file otherwise. All downloads come first,
then everything is unpacked. When no store can help, the app downloads the portable zip (Linux: the
tarball) from the release page (`update_full.rs`): `SHA256SUMS.sig` has to be signed by the release key,
and the archive has to be the one `SHA256SUMS` names. It is unpacked with the system's `tar`, only files
that differ are taken, and never its `config.toml`. Installing renames files in use to `*.old`.
A watcher (the old program, `--update-watch`) starts the new version (`--after-update`) and moves
the old files back if it does not come up within a minute. The terminal client is not part of updates.

What people see: the update notice ("Hermes X is available") opens "what's new"
(`hermes-gui/src/update_notes.rs`) when clicked. It lists the notes of every release between this
version and X, newest first, and has the Update button. The update check reads those notes from the
GitHub releases. Their text comes from `CHANGELOG.md` (`## <version>` sections; headings and `-`
lists, nested by two-space indent), which `.github/release-notes.sh` pulls out at release time.
Update hides the main window and opens a small borderless updater window, styled after Steam's
updater. Its × cancels until it installs, and the main window comes back when it is cancelled or
fails. Hermes looks for updates on start and every six hours; closing the notice hides it until the
next start. With `general.auto_update`, Hermes opens straight into the updater, on start only.

One-time setup:
1. `cargo run -p hermes-client-core --bin make-update -- keygen` prints a key pair.
2. On GitHub, set the repository secret `UPDATE_SIGNING_KEY` to the first value and the repository
   variable `HERMES_UPDATE_PUBLIC_KEY` to the second. Keep the secret nowhere else.
3. The next release builds the key into the app and signs the update files with it. Builds without
   the variable only link to the release page.
4. Small updates need an update store and two more variables: [update-hosting.md](update-hosting.md).

Testing on one PC: debug builds, and release builds made with `HERMES_UPDATE_TESTING=1` in the
environment at build time (`updater::TESTING`; official releases never set it), read
`HERMES_UPDATE_SOURCES` (stores), `HERMES_UPDATE_DOWNLOADS` (a folder with `v<version>/` in it, served
over HTTP) and `HERMES_UPDATE_KEY` (a test key's public half) from the environment. Steps:
1. `make-update keygen` for a throwaway test key.
2. Build the old app with `HERMES_UPDATE_TESTING=1`, copy `hermes.exe` to an `old` folder; set the
   workspace version to e.g. `1.9.0`, build again, copy to `new`, and put the version back.
3. `make-update build --dir new --version 1.9.0 --out update --previous old`. Start
   `hermes-server updates --dir store --public-key <key>`, and with the test key in
   `UPDATE_SIGNING_KEY`: `make-update publish --dir update --version 1.9.0 --url https://example.org
   --to http://127.0.0.1:7710/updates`.
4. For the full download: zip `new` as `served/v1.9.0/Hermes-1.9.0-portable.zip`, write its
   `SHA256SUMS` beside it, sign that with `make-update sign --file`, and serve `served` over HTTP.
5. Copy `old\hermes.exe` to its own folder and start it there with `--config-dir <scratch>` and the
   variables set. "Hermes 1.9.0 is available" appears; Update there patches, installs and restarts
   into the new version (Settings > About shows it). The log says `update installed`. With the
   store stopped before Update is pressed, the whole app is downloaded instead.

Linux: `make-update build --platform linux` makes `update-manifest-linux.json` from the program
alone (assets `linux-*`). `updater::available` allows it only
where the folder is the app's own: `install.sh`'s or a portable one, not under `/usr`, `/opt`,
`/nix` or `/snap`, not in a Flatpak, Snap or AppImage, and not with `HERMES_NO_UPDATE` set.

## Linux
Built on Ubuntu 22.04 (glibc 2.35), like the release. What differs from Windows, and where:
- **Push-to-talk and the mute key** (`ptt/`):
  - X11: XInput2 raw events (2.2, so releases arrive during other apps' grabs).
  - Wayland: the GlobalShortcuts portal, which binds the keys through the desktop's shortcut
    settings. A PTT key is only bound while push-to-talk is the input mode, since the desktop
    takes it from other apps.
  - Elsewhere, and for mouse buttons on Wayland: only while a Hermes window is focused (the root
    keeps focus, `Shell::root_focus`). Settings and Diagnostics say which.
- **Screen sharing** (`screen/capture/linux.rs`, `screen/x11.rs`, `screen/capture/portal.rs`):
  - X11: our picker. Screens are RandR monitors and windows are the EWMH client list. Pictures
    come through MIT-SHM, windows through Composite where a compositor runs, and the pointer
    through XFixes.
  - Wayland: the ScreenCast portal's dialog, then PipeWire. The restore token is kept in
    `voice.share_restore_token`, so the next share skips the dialog until "Choose something else".
- **Cameras** (`screen/camera/`, `camera_dialog.rs`; Windows too): Media Foundation's source reader
  or PipeWire, then OpenH264 on the CPU: 720p at 30 fps for a large view, 360p at 15 for tiles and my
  own mirrored preview. `Shell::sync_cameras` turns the camera off when it is neither on for the room
  nor in the open dialog. A camera waits before a share does. `HERMES_FAKE_CAMERA=1` gives debug
  builds a moving test picture. On PipeWire the chosen camera must be there: the session manager
  would open any other one instead.
- **A share's sound** (`screen/sound/linux.rs`): a PipeWire capture stream that Hermes links to
  every app's playback, except its own (matched by its client's process id and cpal's
  `cpal-pulseaudio-<pid>` name).
- **Voice** goes through cpal's pure-Rust PulseAudio host (PipeWire's pulse server or PulseAudio),
  with 10 ms periods, else ALSA. Hermes writes `~/.config/pulse/cookie` when it is missing, as
  libpulse would; without one the server refuses the connection.
- **PipeWire headers:** the pipewire crate (0.10, the version xcap pins, and `links` allows only
  one) needs PipeWire 1.0's headers. On 22.04 `linux/pipewire-headers.sh` provides Ubuntu 24.04's,
  and its `check` proves that the binary calls nothing 0.3.48 lacks.
- **Desktop:**
  - Taskbar count: the Unity LauncherEntry signal.
  - Attention: X11 urgency.
  - Idle time: XScreenSaver, else XInput2 raw events; ext-idle-notify-v1 on Wayland, else
    Mutter's IdleMonitor.
  - Tray: its own GTK thread.
  - Close to the tray: X11 unmaps the window; Wayland takes the toplevel away and back
    through the patched gpui-pre-linux (`vendor/README.md`).
- **Title bar:** where the desktop draws none (GNOME on Wayland, Weston), `csd.rs` draws Hermes'
  own: the page title, window buttons, resize edges and a shadow.
- **CI smoke test:** X11 only (Xvfb). Headless Weston has no input seat, and gpui panics without
  a `wl_seat` ("Wayland compositor does not provide wl_seat"), so Wayland is checked by hand.
- **Logs:** `$XDG_STATE_HOME/hermes/logs` for the default config dir. Freeze reports list every
  thread's state and kernel wait in place of a minidump.

## Keyboard and screen readers

gpui hands what the window shows to Windows (UI Automation) and Linux (AT-SPI), but only elements with an id **and** a
role. A control without them does not exist for a screen reader.

- `ui/names.rs` has the words for it: `.named(role, name)`, `.tip(text)` (a tooltip that is also the name), `said` (plain
  text), `headline`, `announcer` (read out when it changes). The shared controls in `ui/` name themselves, except
  `switch` and `list_row`: their callers add `.aria_label(..)`.
- What can be clicked can be reached with Tab: `ui::quiet_tab_stop` for what is clicked while writing (a click leaves the
  keyboard in the message box), the controls in `ui/` do it by themselves.
- Messages are walked with one focus for the list and a framed row in it (`channel/walk.rs`).
- Dialogs and popups made with `modal::dialog` and `modal::popup_card` get the keyboard when they open, keep Tab inside,
  and give it back when they close (`modal::end_layers`).
- To see what a reader is told on Linux: run the app in a session with `at-spi-bus-launcher`, set `ScreenReaderEnabled` on
  `org.a11y.Status`, and list the tree with `gi.repository.Atspi`. On Windows: Accessibility Insights.

## More windows (#105)
Every extra window shows only its content, as the share pop-out does (`screen/popout.rs`): a
`WeakEntity<Shell>`, drawn again through `cx.observe(&shell)` (never per vsync), its place kept by
`window_place` under its own name.
- **Voice overlay** (`voice/overlay.rs`, normal opt-in feature): a gpui `WindowKind::PopUp` (borderless,
  topmost, no taskbar entry), transparent, opened without focus while in a call with `[voice] overlay`
  on and `overlay_opacity` above 0 (`Shell::sync_overlay`, run each frame of the main window; at 0 %
  there is no window). Only the list of people, no background, buttons or title; opacity fades the
  list itself. The window has a fixed size (room for the longest list) and sits in `overlay_corner` of
  the part of the screen `overlay_screen` (a display uuid, "" = main) the taskbar leaves, with the list
  in that corner of it, so it never moves; a change of corner, screen or `overlay_names` opens it
  again (`OverlayPlace`). Avatars are always left of the names; whoever speaks is lifted halfway from
  the opacity to opaque. On Windows its system frame is taken off (`desktop::window::remove_frame`:
  gpui makes pop-ups with an empty style, which keeps a thin frame). The optional shadow (`overlay_shadow`) is a black copy of each name and icon 1 px down and right (gpui
  has no text shadow). Clicks always go through: `WS_EX_LAYERED | WS_EX_TRANSPARENT` on Windows and an
  empty XFixes input shape on X11 (`desktop::window::set_click_through`); Wayland can do neither
  always-on-top nor click-through. The old `[keys] overlay_click_through_global` is ignored.
- **One window owns the transient UI** (`shell/surface.rs`): menus, dialogs, popups, the viewer and the
  selection draw in the window last pressed or typed in (`Shell.surface`); a press in another window
  closes what was open and moves them there. Presses are heard through `window.on_mouse_event` (a
  root's own listener misses presses on what blocks the pointer). What a window measures while it
  paints (popup triggers and bars, hover keys, laid text) is kept per `WindowId` (`PerWindow`), and
  each window's frame starts with `begin_window_frame`; `end_window` forgets a closed one.
- **Call window** (`voice/call_window.rs`, behind `[general] experimental_windows`): the voice page
  of the call I am in. The main window's page for it says so instead (share pictures are drawn in
  one window only, and the shares stay watched while it is open), and it closes when the call ends
  or the setting goes off (`Shell::sync_call_window`). It frees the share pictures it drew from
  its own GPU memory.
- **Threads** (`channel/thread.rs`): a thread is a chat with a `ChatView` of its own, drawn a second time in one
  window. `Shell.thread` holds the one beside the chat; `thread_has_box` says whose message box had the keyboard last
  (`main_chat`), and `hover_scope` keeps the hover of the two sets of buttons apart.
- **Chat windows** (`channel/popout_chat.rs`, same setting): `Shell.chat_windows` lists them by
  channel; the main window's page for one says so, so there is one `ChatView` and one draft. A
  chat window that has the focus counts as watched (`chat_watched`: read marks, and with
  `any_window_focused` no toasts or flashes; `shown_chats` are the core's visible channels). Keys
  act on `active_chat()`, the chat of the window that owns the keys. Pictures the main window
  frees are freed in each chat window too (`Images::free_unused_in`). `[general] chat_windows`
  keeps them for the next start. Animated pictures only play in the main window for now.

## Not done yet, on purpose
1. **Split panes:** after everything else. Their keybinds stay valid config but do nothing.
2. **Full-colour shares (4:4:4):** H.264 sends colour at half size (one sample per 2x2 pixels), so ClearType
   text's colour fringes come out as small colour artifacts at any bitrate. Measured 2026-11-26 on a Hermes UI
   screenshot through GPU convert + NVIDIA encoder: 38.25 dB at 8 Mbit/s, 38.28 dB at 40 Mbit/s, the same as
   halving the colour alone. The viewer blends the colour between samples, which hides the blockiness. The real
   fix is 4:4:4, which neither the Windows hardware H.264 decoders nor OpenH264 decode, so it needs another
   codec or profile on both ends (e.g. HEVC 4:4:4 through NVENC/NVDEC, or VP9 profile 1 in software).

## Known risks
- **Share smearing:** a frame lost after the server (full decoder queue, timed-out stream) holds that share
  back until a keyframe; `read_screen` asks for one. Never hand the decoder frames after a gap.
- **Share video:** gpui's Windows `draw_surfaces` is an empty stub, so pictures are per-frame BGRA images freed
  with `drop_image`. See DECISIONS for the numbers. A debug build converts far too slowly to judge: measure release.
  Only a mostly still screen between two clients on one PC has been measured.
- **No software fallback:** gpui needs a D3D11 adapter. Test on the developer's laptop and over remote desktop.
- **Unstable API:** GPUI is pre-1.0, so keep exact pins.

## Building
Full workspace builds can run Windows out of memory (os error 1455): use `-j 4`.

Linux, two ways:
- **`build-linux.sh`** (repo root) builds in podman or docker from `linux/Containerfile`: Ubuntu
  22.04 like the release, build packages only, PipeWire 1.0 headers, rustup at `rust-version`.
  The image tag is a hash of the Containerfile, `pipewire-headers.sh` and `rust-version`, so it
  is rebuilt only when one changes, and older tags are removed. Crates go into the `hermes-cargo`
  volume and output into `target/container` (apart from host builds: different glibc). Files are
  owned by the caller (podman `--userns=keep-id`, docker `--user`). `-- <cmd>` runs any command
  in it; `--clean-image` removes image and volume.
- **`linux/build-deps.sh`** installs on the host, on Debian, Ubuntu, Fedora and Arch (apt, dnf,
  pacman). It looks first (pkg-config modules, programs, libclang, installed packages) and installs
  only what is missing, without recommends or weak deps. NASM is asked (default yes); ffmpeg and
  the tray runtime only for running, so default no. `--check`, `--minimal`, `--yes`. Where PipeWire
  is older than 1.0 it fetches newer headers and writes `PKG_CONFIG_PATH` into the checkout's
  gitignored `.cargo/config.toml` (`[env]`, `force = false`), so no export is needed.

`build.rs` fails early with one list of what is missing (CMake, pkg-config modules) and points at
both, and warns when NASM is missing, since OpenH264 then quietly builds without its assembly.
Keep the script's lists, the Containerfile, the check's modules and the CI package lists in step.

## Not yet checked by ear or by a person
Real mic and speaker quality in a call, push-to-talk and the global mute key, the tray's menu, toasts and the taskbar
flash, real keyboard modifiers (Ctrl+K, Shift+Enter; the test helper can only send plain keys), file dialogs,
drag and drop, and how the sizes compare to Discord. Linux CI packages in `.github/workflows/ci.yml` and
`.forgejo/workflows/ci.yml` are untested.

## How the window was tested
Run a scratch `hermes-server` copied elsewhere (port 7799, `registration.mode = "open"`, and
`privacy.require_channel_encryption = false` so plain REST messages are accepted), seed it over REST, start the
debug binary with `--config-dir <scratch>`, send mouse messages to its window with `PostMessage` (the real cursor does
not move), and screenshot with `PrintWindow` flag 2. Check both a large and a small window. A release client of the developer's may be running: select
windows by the path `target\\debug\\hermes.exe` only. Use `Start-Process`, and
never run a command that can wait on stdin (a stray `python -` hung a session for 20 minutes). gpui counts
clicks itself from plain `WM_LBUTTONDOWN`s and ignores `WM_LBUTTONDBLCLK`, so post plain downs for a double
click. Never screenshot a share
of the real screen: judge it from the logs and from pixel statistics of the tile.

## Setup and its server list

`src/setup/` is Setup and "Add an account": `mod.rs` holds the pages' state and flow, `connect.rs`
the steps that talk to a server, `render.rs` the drawing. Nothing is contacted before *Continue*.

The servers offered by name are built in: set `HERMES_SERVERS` when building, for example
`HERMES_SERVERS="Home=hermes.example.com;Work=10.0.0.2:7800"`. Without it the build offers
hermes.senko.tools, and with an empty value none. `[[servers]]` in the user's config adds more. The
list is never read from a file beside the program, so a file planted there can't send people to a
false server; that is why a portable copy ignores `[[servers]]`.
