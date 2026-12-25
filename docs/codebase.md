# Where things are, and the rules that keep them in one place

A one-page map. The desktop client's own guide is `desktop-client.md`; encryption is `e2ee.md`.

## Crates
- `hermes-proto`: the wire types and the logic both sides need (permissions, markup, sealed-reaction prefix).
- `hermes-server`: the server. `api/` handlers, `db/` SQL (checked `query!`, offline data in `.sqlx/`),
  `state/` the cache, `voice/` QUIC voice. Feature `testing`: `hermes_server::testing::spawn`, a real
  server for the clients' tests.
- `hermes-client-core`: everything a client does without drawing it: `Core`, the store, REST, gateway,
  voice, encryption, config. Also what both clients show the same way:
  - `menus`: which menu entries a target offers (the GUI draws them; the TUI asks `allowed_actions`).
  - `view`: member lists (per channel), mention names, role colours, typing lines, sizes.
  - `os_open`: handing links, folders and files to the system.
  - `net`: name lookups, and Happy Eyeballs for the gateway and voice (the family that won goes first next time).
  - `bots`: using bots and owning them; private answers.
  - Feature `app` (on unless a crate turns it off): everything only an app for people needs.
  - Feature `testing`: `testing::fixtures`, a store for tests without a server.
- `hermes-plugins`: plugins of the desktop client ([guide](plugins.md)): `manifest` and `folder` read one,
  `grants` keeps what was allowed, `run` starts its process and watches it, `host` is that process
  (Luau, `prelude.luau` makes the `hermes` table), `lock` takes its rights away. `hermes-gui/src/plugins/`
  checks and does what a plugin asks for: every new message in `protocol.rs` needs its permission in `needs()`.
- `hermes-bot`: runs a bot ([guide](bots.md)): `folder` reads one, `link` has its key and does the encryption and REST,
  `run` keeps it connected and answers what the script asks for. The script runs in `hermes-plugins`' locked process
  (`bot.luau` makes the `bot` table) and never gets the key. It uses `hermes-client-core` without its `app` feature.
- `hermes-gui`: the desktop client; `hermes-tui`: the terminal client; `hermes-audio`; `hermes-voicebot`.
  In `hermes-gui`, big parts are folders with one file per part (`shell/`, `sidebar/`, `voice/`,
  `form/`, ...): `mod.rs` holds the state and its first lines say what each file does.

## Rules
- **Settings are changed in code:** `Shell::set_config(|c| ..., cx)` / `Core::update_config`. A switch
  is `flag!(self, cx, "Name", "Hint", section.field)`, which names the field once. Settings with a few
  named values are enums (`config::choice!`), read leniently, written as before.
- **Controls come from `hermes-gui/src/ui/`, one file each:** `Button` (builder; `button` is its
  short form), `chip`, `nav_item`, `list_row`, `icon_button`/`tip_button`, `switch`, `segmented`,
  `radio_list`, `dropdown`, `error_text`, `chevron`. They follow the pointer through
  `Shell::track_hover` and one spring, so hover fades in and out. Any other element that lights up
  under the pointer uses `ui::HoverFill` (`.hover_fill(shell, colour, cx)`, before its children),
  never `.hover(|d| d.bg(..))`; text and icons that change colour use `ui::tint` with
  `track_hover` (`ui::fill_key` names a fill's hover), and what only shows under the pointer (a
  pencil, a shade) uses `ui::fade_on`; never a colour or opacity `.hover`/`group_hover`. Two tests
  refuse them. The keyboard focus ring is a layer that fades too (`Shell::focus_shown`, set each
  frame). Text boxes are `ui::TextField` (label, hint, a focus ring that fades); a test refuses a
  bare kit `Input`. `ui::back_link` is the "‹ Back" line. Popups draw their card with
  `modal::popup_card`.
- **What appears in place plays out too:** `Shell::outgoing(key, now)` keeps the last value a moment
  after it goes, and `ui::in_out` plays its animation backwards while it is leaving (badges, typing
  line, jump buttons, palette, suggestions, reply bar, call bar). A dialog or popup uses
  `close_later`.
- **Overlays are listed once** in `hermes-gui/src/overlay.rs`: what Escape closes first, what takes
  the keys, how each closes.
- **Menu actions:** offered by `menus::entries_with`, done by `run_action` and the `run_*_action`
  functions; one nothing handles fails a debug build.
- **Errors:** `CoreError` says what kind (`Encryption`, `NotSignedIn`, `Refused`, `Voice`, `Io`, ...);
  front ends turn it into text with `?`. Server: `Error::bad_request`, `Error::forbidden`.
- **Locks** in client-core never panic on a poisoned lock (`unwrap_or_else(PoisonError::into_inner)`).
- **Big parts are folders:** `hermes-gui/src/channel/` and `settings/` split one `impl Shell` into a
  file per job; a method used by a sibling file is `pub(super)`. A `macro_rules!` in a `mod.rs` must
  come before the `mod` lines that use it.
- **Tests:** server integration tests are one binary (`tests/it/`), helpers in `tests/it/common`.
