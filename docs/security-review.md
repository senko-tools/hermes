# Security review (Phase 8, 2026-11-01)

A pass over the checklist of PLAN.md section 13 before v1.0. "Checked in" names where the
property lives and what tests it.

| Item | Status | Checked in |
|---|---|---|
| Passwords are argon2id, hashed off the async threads | ok | `auth::hash_password` (`spawn_blocking`); a dummy hash runs for unknown users so login timing does not reveal accounts |
| Tokens: 32 random bytes, `hms_` prefix, only SHA-256 stored, never logged | ok | `auth::new_token`, `auth::token_hash`; no `tracing` call logs a token (grep) |
| Every REST request checks its session in the database | ok | `Auth` extractor: a deleted session (logout, password change, admin disable, `user reset-password`) stops working at once; gateway connections are closed (directly, or within 10 s for CLI changes) |
| Client tokens in the OS credential store | ok | `client-core::tokens` (keyring, file fallback with user-only permissions) |
| TLS pinning for self-signed servers, refusal on a changed fingerprint, voice pinned to `cert_sha256` | ok | `client-core::tls`, `known_hosts`; voice uses `tls::voice_config` |
| Rate limits: logins per IP, REST per session/IP, messages per channel, gateway ops | ok | `ratelimit.rs`; gateway closes with 4008 above the op budget |
| Input validation: lengths, usernames, control characters | ok | `api::validate`; new in this pass: status text must be one line, search queries are at most 256 characters and every word is quoted for FTS5 (no syntax errors from user input) |
| Uploads: generated names on disk, `nosniff`, non-images downloaded | ok | `files/` (sharded `files/ab/cd/<id>`), `api::attachments` |
| Authorization through one place, every permission tested | ok | `api::perms::require_space` / `require_channel`; new endpoints: search and mentions only cover channels with `VIEW_CHANNEL` + `READ_HISTORY` (DMs: recipients), notification settings only for spaces/channels you can see, `GET /users/{id}` only for people you share a space or DM with, admin endpoints only for instance admins, who cannot disable or demote themselves |
| No telemetry | ok | the server asks nobody anything, except the mail server a host sets up. The app asks the update stores and GitHub for new versions (`general.check_for_updates`), and websites for link previews and for plugins that were allowed to |
| Audit log for moderation | ok | `api::audit`, shown in Space settings → Audit log |
| Parsers survive hostile input | ok | `hermes-proto/tests/fuzz.rs` (20 000 random/mutated inputs per parser per test run: voice datagrams, gateway frames, markup); `fuzz/` for coverage-guided runs; deep JSON nesting is rejected by `serde_json`'s recursion limit |

## Notes for later

- The installer and binaries are not code-signed (section 21: post-v1).
- Run `cargo +nightly fuzz run datagram` / `gateway` / `markup` for a few hours before big
  releases; add any crash input to the test above.

# Security review (after 1.0.0, 2026-11-02)

A second pass, aimed at code execution on the server and the clients and at users acting on
other people's things. Every REST handler, the gateway ops, the voice control stream and
datagram forwarding, and every place a client hands data from the network to the operating
system were read again.

## Fixed in this pass

| Problem | Impact | Fix |
|---|---|---|
| An invite link's `#fp=` replaced the pinned fingerprint of a host, and a pin replaces CA validation | A crafted `hermes://<real server>/invite/x#fp=<attacker>` link let an attacker on the network impersonate a server the user already uses, also a Let's Encrypt one (credentials, messages) | `Core::trust_invite_fingerprint`: an invite pins only a host this client has never trusted; existing pins and already added instances are never changed by a link (`client-core/tests/live.rs` `invite_links_never_replace_a_pin`) |
| The GUI started `rundll32` and `explorer` by name on Windows | Windows looks for a program in the application's folder first: a portable `hermes.exe` run from Downloads would start a downloaded `rundll32.exe` (attachments are saved to Downloads) on the next link click | `ShellExecuteW` instead (`gui::open::launch`); URLs must be plain `http(s)` without quotes, backslashes, whitespace or control characters (`is_web_link`) |
| The TUI opened downloads unless the extension was on a list of program types | The list missed types that run code when opened (`.chm`, `.iso`, `.py`, `.xll`, `.library-ms`, …) | Only viewer types open (pictures, sound, video, PDF, plain text: `files::opens_in_viewer`); everything else is only saved |
| Downloads carried no Mark of the Web | Opening a saved file by hand skipped SmartScreen and Office Protected View | `files::mark_downloaded` writes `Zone.Identifier` (ZoneId=3) on Windows, in the GUI and the TUI |
| Bidirectional overrides in filenames and names | `invoice<U+202E>fdp.exe` displays as a PDF; display names could imitate someone else's | The server refuses U+202A–202E and U+2066–2069 in filenames and all names; clients replace them (and zero-width marks) when saving |
| More Windows device names | `CON .txt`, `CONOUT$`, `COM¹` were not caught | `files::safe_filename` |
| A `hermes://` command line was parsed for flags | If a launcher ever passed a crafted link unescaped, it could add `--config-dir \\host\share` | Started with a `hermes:` argument, the GUI ignores every other argument |
| Voice moderation ignored the role hierarchy | A member with `MUTE_MEMBERS`/`DEAFEN_MEMBERS`/`MOVE_MEMBERS` could mute, deafen, move or disconnect the owner and higher roles | Only members below the moderator's highest role (`server/tests/voice.rs` `moderators_cannot_act_on_higher_members`) |
| Channel overrides ignored the role hierarchy | A channel manager could deny a higher role access to a channel | Only `@everyone`, lower roles and the caller's own roles (`server/tests/channels.rs` `overrides_only_for_lower_roles`) |

## Checked and fine

- **Deleting and editing other people's things:** messages: edit author only, delete author or
  `MANAGE_MESSAGES` in that space (audited); DMs never grant `MANAGE_MESSAGES`. Reactions:
  others' only with `MANAGE_MESSAGES`. Pins: `MANAGE_MESSAGES` (DMs: recipients). Invites:
  creator, `MANAGE_INVITES`, or instance admins for instance invites. Members, bans, roles and
  nicknames: permission bit plus hierarchy. Spaces: delete and transfer owner only. Group DMs:
  the owner removes others, anyone removes themselves. Sessions: only your own.
  Attachments: attach only your own unattached uploads; avatars and icons only your own images.
- **Server code execution:** no shell or child processes; files are stored under generated
  names (`files/ab/cd/<id>`), never the user's filename; SQL is parameterised (`sqlx::query!`);
  images are decoded with a 256 MiB limit, at most two at a time, and only probed raster images
  are served inline (everything else as a download with `nosniff`); `Content-Disposition` and
  `Content-Type` are built from cleaned values; the HTML pages escape everything.
- **Client code execution:** toasts are built with `SetInnerText` (no XML injection); the TUI
  never writes server text to the terminal outside ratatui, which drops control characters;
  links open only as `http(s)`; nothing goes through a shell; downloads never overwrite.
- **Native decoders fed by other users:** images (Rust `image` crate, limits), Opus (libopus,
  packets ≤ 1000 bytes, sender overwritten by the server), H.264 screen shares (OpenH264 2.7.0
  from source, frames ≤ 512 KiB and ≤ 3840×3840, decoded on their own thread, only from people
  in your call you watch). Keep all three up to date: OpenH264 had a decoder heap overflow fixed
  in 2.6.0 (CVE-2025-27091). On Windows, H.264 goes to Windows' own decoder (Windows Update) and
  HEVC to Microsoft's HEVC Video Extensions (the Store keeps it up to date), only on the GPU and
  only to clients that said they decode it; the server never sends a codec a client did not
  list, so a sharer cannot force one on others. AV1 is not offered yet.

# Client plugins (2026-12-25)

Written and reviewed by the same hands; another pair of eyes is still worth having.

| What could go wrong | What stops it | Tested in |
|---|---|---|
| Code runs before it was allowed, or other code than was allowed | only `metadata.json` is read; a fingerprint of all files; the code is sent from memory, not read again | `grants.rs`, `tests/run.rs` |
| Files, programs, network through the script language | none of it exists in the Luau state; no compiled code, `require` only among the files that were read | `host.rs`, `tests/run.rs` |
| A hole in Luau | restricted token, job and process mitigations on Windows, seccomp allow-list on Linux: no files, programs or (Linux) sockets | `a_locked_in_process_can_do_nothing` |
| Hanging, eating memory, flooding | time and memory limits inside, a watch and message limits outside; three failures turn it off | `hostile_plugins_are_stopped` |
| Asking for what it may not | `FromPlugin::needs` in one place, `Shell::plugin_said`; an unknown message ends it | `protocol.rs` |
| The home network, or websites nobody saw | full names only, https, addresses checked after the lookup, redirects checked too | `plugin_net.rs` |
| Messages carried out in a link | an added link is shown before sending; opening links only after the plugin was used | `does.rs` |
| Reading and internet together | allowed, with a red warning that names the website (the developer's decision) | |

Known limits: on Windows the locked process can still open network connections if Luau itself has a
hole (tried: the system lets it), and `allow_unsafe` programs are not held back by anything.

# Bots (2026-12-25)

Written and reviewed by the same hands. Looked through again after buttons, own posts and moderation, before bots could
read channels. Found and closed then: a long label could push where a link leads out of sight, invisible characters could
turn it around, and a program that posts and ends forgot which channel keys it had seen.

| What could go wrong | What stops it | Tested in |
|---|---|---|
| A bot learns what it should not | the server's `Auth` refuses bots everywhere, `BotAuth` is only on `/bot/*`; an allow-list of events, not a block-list | `a_bots_token_opens_no_route_made_for_people`, `it/bots.rs` |
| The server reads commands, or answers in a bot's name | sealed and signed both ways; the owner's device has to vouch for the bot's key | `a_key_the_owner_does_not_stand_for_gets_nothing` |
| The server hands a bot, or an app, a false letterbox | the bot takes it from the sealed command, and for its own posts one a member signed; an app opens a letter only with the channel's own key | `e2ee.rs` |
| A command is sent again | time and ID inside the seal, noted by the bot; the server refuses the same ID | `it/bots.rs`, `link.rs` |
| A bot does more than whoever added it | rights are worked out each time from both; gone when that person is | `it/bots.rs` |
| Someone gets a bot to do what they may not | the server says with each call what the person may do there; `needs` and `can` check it. A script that asks for neither lets everyone | `the_helper_greets_and_moderates_for_those_who_may` |
| A bot moderates further than its adder, or its adder themself | the same checks as for people, made as whoever added it, with only the ticked rights | `a_bot_moderates_only_as_far_as_whoever_added_it` |
| A bot hears more than was ticked | one place decides who hears what; moderation only while the adder sees the audit log | `a_bot_hears_only_what_was_ticked` |
| A button misleads | inside the envelope, only on messages of bots; links are http(s), show where they lead | `check_controls`, `controls.rs` |
| A message goes to a bot unnoticed | the note above the box; only the message that names it, from its author's app | `buttons_mentions_and_own_posts` |
| A false "only for you" answer | only from the bot that was asked, for a call that is open, in the same channel | `Core::bot_replied` |
| The bot's own script steals its key or files | it runs locked in, without the key; `bot.json` names what it may reach | `a_bot_reaches_only_what_its_folder_names` |
| A server lets a bot read a channel | whoever makes a key wants proof, made with the key before, that somebody let it in; a bot's requests for keys are ignored | `a_server_can_not_let_a_bot_read` |
| A bot reads what was written before | it only gets the key made when it was let in; the server drops older ones, and leaves out what a message answers | `a_bot_reads_only_what_it_was_let_read_and_nothing_from_before` |
| A bot goes on reading | it ends with whoever let it, with the bot's key, and with one click; a new key starts without it | `reading_ends_with_whoever_allowed_it_and_with_the_bots_key`, `a_bot_reads_a_channel_from_when_it_was_let_in` |
| Nobody knows that a bot reads | said above the message box, on its profile and in the audit log | by eye |
| A bot floods | the limits for people, and lower ones for its own routes; scripts end when they loop or eat memory | `a_bot_gone_wild_is_held_back`, `endless_work_and_too_much_memory_end` |
| Bots talking to each other forever | they get nothing of each other | `it/bots.rs` |

Known limits: a hostile server that makes up a member can read what a bot writes by itself (not its answers), see
[e2ee.md](e2ee.md#bots). A bot's owner reads what is sent to the bot. The list of commands is in clear, so a hostile server can offer
commands that a bot does not have; the bot ignores them. A bot that reads has the channel's key, so its program could pass
that on, like any member's. A hostile server can keep from an app that an account is a bot; it then shows as a member, and gets keys
where they are shared automatically. Apps from 1.5.1 and older believe the server on who reads. The server sees who uses which bot and when.

# Cameras in calls (2026-12-27)

Written and reviewed by the same hands.

| What could go wrong | What stops it | Where |
|---|---|---|
| A camera turns on by itself, or a server turns it on | only the button in the preview does; no message from a server can. Leaving or moving ends it | `voice/` in the app |
| Another camera opens than the one chosen | a chosen camera that is missing is an error, on Windows and Linux. Found and fixed: PipeWire would have taken any other | `screen/camera/` |
| Someone without the right shows a camera | the *Share screen* right, checked at the start and while frames are passed on | `server/src/voice/share.rs` |
| The server or others look at it | encrypted like a share, with a key of its own. What kind of picture it is, is part of what is sealed, so a camera can't be passed off as a screen | `e2ee.md` |
| Pictures too big for other apps | 512 KiB and 1280 pixels at most, checked by the server and again by each app; the same rate limits as shares | `VideoHeader::fits` |
| A picture nobody wants to see | *Hide camera* in the person's menu | `Shell::hidden_cameras` |

Known limit: the server sees who has a camera on, when, and how much it sends.
