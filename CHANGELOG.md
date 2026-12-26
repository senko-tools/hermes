# Changelog

What changed in each version of Hermes, written for the people who use it. Each release takes its
notes from the section with its version number, and the desktop app shows them before it updates.

How to write it:
- Add lines under `## Unreleased` as things are made. Say what people will notice, not how it was
  done, and leave out anything that was added and taken back before the release.
- Use `### New`, `### Changed` and `### Fixed` headings, `-` lists, and indent by two spaces to
  nest a list. Keep each item on one line, however long; the app wraps it.
- Before a release, rename `## Unreleased` to `## <version>` (e.g. `## 1.4.2`). The release
  workflow stops if that section is missing.

## Unreleased

**Updating from 1.5.0 or older: if Hermes says that the update failed, download the installer once from the release page.** Update files have moved off GitHub, and only 1.5.1 still finds what it needs there. Your settings and sign-ins stay

### New
- Voice messages: the microphone button in the message box records, up to 10 minutes. Enter sends, Escape cancels, and the paperclip adds the recording to the message you are writing. A call you are in does not hear it
- A file that failed to upload can be tried again
- Polls: the bars button beside the paperclip. The question and options are encrypted like any message
- Threads: *Reply in thread* in a message's menu opens the replies beside the chat, encrypted like the channel. A *Threads* button lists them, and only threads you take part in notify you
- Feed channels and webhooks: let other programs post into a channel of its own. Feeds are always marked as not encrypted, and your other channels stay as they are
- Admins can change their server's name, limits, storage and clean-up in Settings, *Administration*, without the config file or a restart. Only the owner can change what gets deleted
- Servers can use email, if their owner sets it up: with an address on your account you can set a new password when you forgot yours, and you hear of new sign-ins. It is off unless your server turns it on. A new password signs you in, but older messages still need your recovery key or a device that has them
- Updates come from Hermes' own update server and are smaller. If it can't be reached, Hermes downloads the whole app from GitHub instead. Every update is still checked against Hermes' own key, wherever it comes from
- Servers can have emoji of their own: add pictures in the server's settings under *Emoji*, then use them with `:name:` or the emoji picker, in messages and as reactions. They also work in your other chats on the same instance
- Setup: on the first start Hermes walks you through picking a server, making an account, choosing how you open your messages on a new device, and a few first choices. Run it again from Settings, Account
- Messages this device can't read now say why, with a button where something helps: bring your keys, get them from another device, or ask again
- Now and then Hermes asks whether you still have your recovery key, by its last 4 characters, while a new one can still be made
- Removing an account or signing out your devices warns you when that would lose messages for good, and offers a backup first
- Requests to read encrypted channels are listed once per device, with its channels and when it asked. Turning one down now tells the person, who can ask again
- Servers can be picked by name when you add an account. Add your own in Settings, *Account*
- Plugins: small additions in a `plugins` folder, managed in Settings, *Plugins*. Before one runs, Hermes shows what it could do, and asks again when its files change. Each runs locked away from your files, keys and sign-ins
- Making a plugin takes two text files: *New plugin* creates one that works, and the plugin guide, opened from the same page, has recipes
- `hermes --safe-mode` starts without plugins
- Bots: they answer commands like `/roll 20` in your servers, and what you write to them directly. They always have a BOT tag, and their profile says whose they are
  - A bot sees only what is sent to it. Commands and answers are encrypted
  - Some answers are only for you, shown above the message box
  - Add them in the server's settings under *Bots*. A bot can never do more there than whoever added it
  - Bots can put buttons and lists under their messages. Mention a bot (`@name`) and it gets that message, which Hermes says before you send it
  - If you allow it, a bot can write by itself, remove, time out and ban people, and hear who joins and leaves
  - You can let a bot read a channel, for example to filter words. It gets only what is written from then on, everyone there sees that it reads, and you can take it back at any time
- Making a bot takes a text file: create it in Settings, *Bots*, and run it with `hermes-bot`. The bot guide has examples. `hermes-bot send` posts one message from a script, and bots can be written in any language
- For hosts: `[bots]` in `hermes.toml` says who can make bots, and how many
- For hosts: `hermes-server setup` asks a few questions and writes the config, and `hermes-server doctor` finds what is wrong and says how to fix it. Admins see the same in Settings, *Administration*, under *Health*
- For hosts: `hermes-server config update` adds new settings to your `hermes.toml` and keeps the rest, a misspelled setting says what was probably meant, and `check-config` shows what was changed in the app
- A call can be declined, which the caller sees, or silenced: then it stops ringing on all your devices, and for the caller it goes on as if you weren't there
- People can be added to a group message, and *New message* has a list to pick from
- An AFK channel for servers: people in voice who are away from their computer are taken there (server settings, *Overview*)
- Files you add show a small picture and how far they are. Press Enter while they upload and the message goes out by itself once they are there
- Downloads show how far they are, then offer *Open* and *Show in folder*
- *Forward* takes the files along, to several chats at once and with a comment. In encrypted chats they are encrypted again for each one
- In encrypted chats, pictures and videos can be covered as a spoiler and described for people who can't see them: the eye and the pencil on the file you are adding
- *Copy picture* in a picture's menu, to paste it into another program
- Rest the pointer on a reaction to see who reacted
- Search with `has:video`, `has:sound`, `has:poll` and `has:pinned`, and with `from:` and the name someone shows, like `from:"Bob Smith"`
- *Jump to date* has a calendar
- The theme can follow the system: one for light, one for dark (Settings, *Appearance*)
- Cameras in calls: the camera button shows you a preview first, and others see you once you press *Turn on camera*. It works beside a screen share, is encrypted like everything else in the call, and never turns on by itself. Your server needs this version too
- Sharing a window shares only the sound of its program. *Everything* is still there beside the sound switch. A browser counts as one program, with all its tabs
- *Your messages as text* in Settings, *Account*: everything you wrote, opened on your device. The file is not encrypted
- More keys that work in every app: deafen, mute, unmute, and a push-to-mute key you hold to be silent
- Moderators see in the channel list when reports are waiting
- Hermes can be used without a mouse: `Tab` reaches everything that can be pressed, and stays inside open menus and dialogs. `Shift+Tab` from the message box goes into the messages, where the arrows move a frame, `R` replies, `E` edits, `A` reacts and `Enter` opens the menu
- Screen readers: buttons, settings, channels, people and messages have names, and new messages in the open chat are read out. This is new and has not been tried by someone who relies on it yet, so please say what is missing
- New guides: a server at home, email, moving a server, and troubleshooting, which *About* opens too

### Changed
- Timing someone out takes a length and a reason, and shows until when: to them in the message box, to others on their profile. *End timeout* is only offered when there is one
- The ban list shows who banned someone and when it ends
- In slow mode, a countdown above the message box says when you can write again
- *Mute for me* is remembered
- Quiet hours count for calls and message requests, too. A switch in Settings, *Notifications* lets calls through
- Creating a channel shows the roles only when it is private
- When a server can't be reached, Hermes says why in plain words and what to try. The first start asks for your invite link first
- The updater window downloads everything first and then unpacks it, so its text and bar no longer jump back and forth. It shows how much is done and how fast
- Hermes opens faster on Windows
- Avatars, server icons and picture previews are kept on your disk, so they show at once the next time instead of downloading again. Previews from encrypted chats stay encrypted there, unused ones go after a month, and signing out removes them all
- Less work while other channels are busy, and long member lists scroll smoothly
- `config.toml` holds every setting with its default and what it is for. Yours gets what it lacks the next time a setting is saved; your values and comments stay
- Hermes also looks for updates every six hours while it runs. Closing the notice hides it until Hermes starts again
- The installer asks what to install: the terminal client and a desktop shortcut are your choice. The terminal client no longer comes with updates or the portable zip
- Some colours in the dark, light and neko themes are a little stronger, so hints, channel names, errors and status dots are easier to read
- The voice overlay is now just the list of people in a corner of a screen you pick (Settings, Voice), with no background: its opacity slider (0 to 100 %) fades the avatars and names, and 0 % turns it off
  - Names can be hidden to show avatars only, and a dark shadow (on by default) keeps names and icons readable over bright games
  - Whoever is speaking is drawn a little less faded than the rest, and in the bottom corners it stays above the taskbar
  - Clicks always go through it, so its click-through switch and key are gone
  - It is turned on and set up only in Settings, Voice: the overlay button in the voice panel is gone

- Easy sign-in: your name and password are now enough to read your older messages on a new device. The server keeps your keys sealed, can't open them, and is no longer sent your password. On for new accounts; turn it on for yours in Settings, Privacy. "Recovery key only" stays possible
- Messages sent while all your devices are signed out can be read once you sign in again
- Changing your password has "Someone may know my old password", which also replaces the keys it opened
- New accounts need a password that isn't easy to guess
- A new device asks for the keys of all your channels when you sign in, so they are readable even if nobody is online when you first open them
- Settings, Privacy says when your account has a recovery key made on another device, and when a backup has not worked

### Fixed
- Someone who restarted Hermes and joined a call again could stay silent to the others for minutes
- A call keeps trying for 5 minutes after losing the connection, instead of giving up after 15 seconds
- Screen shares go on after a lost connection, for the one who shares and for those who watch. A share that ends by itself (its window was closed, its screen unplugged, you were moved to another channel) now says so
- Admin prompts and the lock screen no longer make a screen share slow for good, and an unplugged screen no longer shares a still picture
- 60 fps shares no longer stutter when some people watch them large and others small
- Messages still waiting to be sent could be sent twice after closing Hermes to the tray, and were lost when it quit, updated or signed in again. All are kept now, also ones with files and ones that failed
- A message waiting for slow mode no longer holds up your messages in other channels, and it says when it goes out
- Editing a message no longer throws away what you were writing, its files and what it answers. If the edit can't be saved, its text comes back
- Drafts are kept within a few seconds, so a crash loses little
- After the computer slept for long, the cursor no longer jumps from a thread to the main chat, and open threads and chat windows load again
- A file with your keys or sign-ins that can't be read for a moment is no longer replaced by an empty one, and a damaged one is set aside
- A private channel is private from its first moment. Before, it was open to everyone until its rights were set, and stayed so if that failed
- People no longer see who sits in voice channels that are hidden from them, and moderators no longer see reports from channels they can't read
- A moderator's mute or deafen lasts until it is taken back, instead of ending when the person joins again
- "About me" goes with a deleted account, also for accounts deleted before, and group chats of theirs get a new owner
- After someone is removed from a channel, nothing more is written with the key they had, not even in the first seconds
- In channels where new devices need approval, a device nobody approved can no longer start the next key
- Hermes asks before it sends something to a bot whose owner signed with a new device, and a bot no longer answers an old command again after a restart
- The Bots page says when a bot can't read a channel because it has no key
- A wrong clock on your computer no longer makes messages unreadable to others. Hermes says when it is off
- Search finds messages whose key arrived late
- Encryption switches go back when saving failed
- Videos and voice messages go on when a headset is unplugged
- Loud sound in calls and shares is no longer distorted, and echo cancelling keeps working in long calls
- Plugging in or switching to a slow microphone no longer interrupts what you hear
- Screens standing upright are shared upright
- Shares that the processor encodes (all on Linux) use less when your upload is slow, instead of freezing
- Pictures of people that failed to load are tried again, and they no longer fill the memory over time
- Text in chat, call and share windows follows the size chosen in the settings
- Escape closes *Server info*, and quiet hours understand "10pm" and say when a time can't be read
- An answer that comes after you closed a dialog no longer lands in the next one
- Servers: the hourly clean-up could hold up every message for seconds, on big servers for minutes
- Servers: before an upgrade changes the database, a copy of it is kept for 14 days, and the install script keeps the program from before. The guide says how to go back
- Servers: `restore` first checks that the file is a whole Hermes database, and no longer loses the newest changes of the database it replaces
- Servers: a database can move between Windows and Linux. The nightly backup can run twice on one day
- One mistyped line in `config.toml` no longer keeps Hermes from starting without a word: a window shows the line, and Hermes can start without it. Your accounts and other settings stay
- Servers behind nginx or Caddy: voice works when set up as the guide says. The app was sent to the web server's port, which can't carry voice
- Link previews are never fetched from your home network, also not when a public name points there
- A webhook stops working when whoever made it is disabled or may not manage the channel any more
- Servers: the setup link is shown only once the port is really open, and a port that is taken says so. The Docker example no longer points at someone else's server, and the nightly backup includes the settings and certificates
- Linux: after an update the new version starts, not the old one once more
- A new version that can't start is no longer tried over and over with automatic updates on. Hermes goes back to the old version, says so, and waits for the next start
- Setting up a recovery key on a second device could replace the good backup of your keys with a nearly empty one. Hermes now asks for the recovery key you already have, and only replaces it if you say you lost it
- Your devices no longer overwrite each other's keys in the backup, and a device with an old recovery key can't put it back: the key you saved last always opens your backup
- A key backup that fails is tried again until it works
- The first message of a new account could show as "could not be verified" to the one who wrote it
- A new device that got only some of a channel's keys now gets the rest too, and a wrong key handed over by someone is turned down and replaced
- In channels where new devices need approval, a new key no longer goes to devices nobody approved, and approving someone now works where earlier messages are hidden
- The overlay's settings in Settings, Voice (show the overlay and its opacity) now save; before, they flipped straight back
- Signing out while a channel of that account was open left an empty channel and an error behind
- The choices in the "This chat isn't end-to-end encrypted" popup no longer run over its edge

## 1.5.1

### New
- A voice overlay: a small window on top of your other apps that shows who is in the call and who is speaking, with mute, deafen and leave. Turn it on with the new button in the voice panel or in Settings, Voice; it opens with each call, works over games in borderless or windowed mode, and you drag it by the call's name
  - Clicks can go through it to the game under it (Settings, Voice), with a key of your choice to turn that on and off from any app (Keybinds)
- Keybinds has a "From any app" group, where the global mute key can now be set too
- Experimental: more windows (Settings, Window). While it is on, the call you are in can open in a window of its own (the new button in the call's header), to put it on another screen; "Bring it back here" or closing that window puts it back
  - A chat can open in a window of its own too: "Open in new window" in a channel's or DM's menu, or a middle click on it. It keeps its draft and read state, and opens again with Hermes
  - Animated pictures and GIFs move only in the main window for now; in the other windows they show still

## 1.5.0

### New
- Several accounts as one: sign in to as many servers as you like, and to one server more than once, and use them all side by side
  - Home lists the direct messages of every account together, newest first, with one New message button that asks which account to use
  - Each account has a colour: a thin line in it marks its rows, and hovering a row shows which of your accounts it belongs to
  - A server several of your accounts are in is one icon; the user panel there switches which account you use, and the server remembers it
  - At Home the user panel shows all of you; a click lists your accounts, a right click sets the status for all of them
  - A status can also be set for one account only, and an account can be paused (it stays offline, even after a restart) or muted
  - Search from Home looks through every account; chips switch between this server, this account and all accounts
  - The message box says which account writes, and a message two of your accounts see notifies only once
  - Settings > Account shows each account with its picture, name and status, and Appearance can turn the colours off
- Hermes for Linux (beta): unpack Hermes-<version>-x86_64-linux.tar.gz and run ./install.sh
  - It gets a menu entry with its icon, opens hermes:// links, and can start when you sign in
  - The tray icon has Show Hermes, Mute, Deafen and Quit, and clicking a notification opens its channel
  - Sharing your screen: on X11 the share picker lists your screens and windows; on Wayland your desktop's own dialog asks what to share, and the next share reuses that choice until you pick "Choose something else"
  - Push-to-talk and the global mute key work in every app on X11; on Wayland they go through the desktop's shortcut settings (KDE, Hyprland, GNOME 47 and later), elsewhere they work while Hermes is focused, and Settings says which
  - Building it yourself takes one command, ./build-linux.sh, which builds in podman or docker and installs nothing else on your system; crates/hermes-gui/linux/build-deps.sh, for building without a container, now installs only what is missing and asks before adding anything that is only for running Hermes
  - The taskbar icon shows the unread count (KDE, Dash to Dock), the window asks for attention on new DMs and mentions, and "Go idle after" works
  - Sharing sends what your apps play too (through PipeWire), never the call itself, and the pointer shows in shares on X11
  - Voice goes straight to your sound server (PipeWire or PulseAudio), so pipewire-alsa is no longer needed
  - On desktops that leave the title bar to the app (GNOME on Wayland and others), Hermes draws its own, with minimize, maximize and close, and the window can be moved and resized
  - Close to the tray and Start minimized work as on Windows, on X11 and Wayland
  - Installs made with install.sh update themselves like on Windows (from the first Linux release on)
  - Logs are kept in ~/.local/state/hermes/logs
- Signed-in devices (Settings, Account) say which app, version and system each one is, the computer's name, when it was last used ("Today at 14:02") and which ones are on the same network as you; this device comes first, and each can be given a name
  - A Privacy switch decides whether your server sees this computer's name
- When the microphone or speakers cannot be opened, one notice says why (blocked by Windows privacy settings, in use by another app, unplugged), and the mute or deafen button turns grey and crossed out with the reason on hover; Hermes keeps trying quietly and says when it works again
- Owners and people with Manage Server can start a new key for an encrypted channel when nobody online holds its keys (channel menu, the server's Encryption tab, or the failed message)
- A deleted account can be restored by signing in again within 14 days (servers can change how long); until then it shows as a deactivated account
- Instance owners: made only on the server's command line, they cannot be disabled, demoted or deleted from the app, and they can delete accounts in Settings, Administration
- View server as a role or member: people with Manage roles can check what someone sees (a role's or member's menu, or Server settings, Roles for several roles); a notice with Stop stays while it is on, and nothing can be changed meanwhile
- Your keys can move to a new device, so it reads your older encrypted messages too (Settings, Privacy)
  - From another device you are signed in on: it asks you, both show a six-digit number, and once they match the keys are sent
  - Or with a recovery key: set one up once, keep it safe, and it brings everything back even if all your devices are gone
  - A gentle card in an encrypted DM suggests setting one up, once
- Server health for instance admins (Settings, Administration): connections, waiting events, voice rooms and shares, how long voice waits for its lock, and storage, with a Refresh button; the server console's new health command shows the same
- Screen share stats: a button on a share (or S in its own window, or Settings) shows its frame rate, delay, bitrate, encoder and how the connection keeps up, on both the sharer's and the watcher's side
- Screen shares go out in HEVC when everyone watching the full picture can decode it on their GPU (Windows with Microsoft's HEVC Video Extensions): a sharper picture for the same bandwidth; anyone else gets H.264 as before
- Small share tiles get a lighter stream (720p at 30 fps), and someone whose connection cannot keep up with the full share is moved to it for a while; the sharer makes it only while someone watches it

### Changed
- A device that comes back with the keys it had before no longer raises a "New device" warning
- Signed-in devices that are not used for 60 days (was 180) are signed out by the server, and the "too many devices" error says where to sign some out
- After a server is restored from a backup, "Start a new key" gets an encrypted channel going again instead of staying stuck
- Tab also reaches the settings' page list and links like "Check for updates", with a focus ring; Enter or Space opens them
- After a crash, the next start offers the crash report once (Open report, Copy), and the report ends with the last 200 lines of the log
- A screen share's tile takes the share's own shape (4:3, 21:9, a tall window) instead of always 16:9, and follows when the sharer resizes what they share
- Hermes opens where you left it: the same screen, size and maximized or not, and so does a popped-out share; if that screen is gone, it opens on one that is there
- Server settings show only for members who can change something there, with only the tabs they can use; everyone else gets Server info (owner, members, your roles)
- Test builds of Hermes keep their own settings and sign-ins ("Hermes Dev"), so they run beside the installed app without taking over its window; their first start copies your settings
- Voice channels have no chat: no Mark as read, Pins, history or message notifications
- Two-factor codes work only once, and setting up two-factor login on two devices at once activates only the code you checked
- Messages this device cannot read yet keep their width while their made-up characters change, and Settings, Chat, "Animate unreadable messages" can stop the changes (they are made up once each time the channel opens)
- Connecting tries IPv6 and IPv4 side by side (Happy Eyeballs), for chat and voice alike: a network where one of them does not get through costs a quarter of a second instead of several, and the one that worked goes first next time; the connection icon's hover says which one is in use
- Servers listen on IPv4 and IPv6 by default (`network.bind = "::"`, falling back to IPv4 where IPv6 is off), and `network.bind` also takes a list of addresses
- Your name at the bottom left: when you are signed out, a click opens sign-in; its menu has Add an account and, last, Sign out, and only offers what works (no statuses or Copy username while signed out)
- Signing out asks first in a small card beside what you clicked (your name's menu, a server's menu, Settings)
- Signing in to an address as someone else says it replaces the account signed in there, and that account's session is ended properly instead of left behind
- Messages that are not encrypted, or that this device can't read, say so in a word or two beside their time ("not encrypted", "no key", "unverified") instead of a small lock, and start their own group so the word always shows
- Buttons in dialogs, cards and pages are all the same button now, and pressing one no longer nudges its text
- Rows and buttons that light up under the pointer (search results, friends, accounts, emoji, suggestions, quick reactions, the user panel) fade out again instead of switching off at once
- Popups share one look: the same corners, border and shadow
- Channel names and icons in the sidebar fade to the accent colour under the pointer and back, menus and notices open over the same short time as other popups, Escape plays the share picker and unencrypted-chat popup out, and the code block's expand arrow turns smoothly
- Text and icons that light up under the pointer fade back too: category and server names, voice rows and the call panel, back links, the Find button, reply lines, theme cards, network tiles and the time beside grouped messages, plus the buttons on notices, the pencils on your profile card, the account picture on rows, a picture's file size and the emoji picker's tabs; the keyboard focus ring fades in and out too, and no longer nudges links when it shows, and so does the outline of a text box you type in
- Things that appear in place go the way they came: unread badges shrink away, and the typing line, jump buttons, reaction palette, message suggestions, the reply bar, the call bar and a settings page closed with its back link fade out instead of vanishing
- Removing an account says that it deletes this device's encryption keys, saved messages, notes and drafts, and offers Sign out instead
- Signing out, signing out other devices and changing your password say that direct messages sent meanwhile can't be read on those devices; signing out a device from Settings now asks first
- When this device's keys can't be saved, are gone from the credential store or can't be opened, Hermes says so plainly instead of blaming a damaged file or the device
- An encrypted channel message that can't be read yet says why: waiting for a member to share keys, waiting for approval, or written before this device and never shared
- The text cursor stops blinking and stays shown 10 seconds after your last key or click, so a window left open with the message box focused draws nothing
- The upload limit defaults to Automatic: it follows the share's size and frame rate and slows down on a slow link. A limit you picked yourself stays.
- The voice panel's loss now counts voice that did not arrive (rebuilt or covered up), not the connection's resent packets; Diagnostics shows those as "Resent".
- Screen share video waits behind the call's control messages when both are sent at once.
- Someone who lost part of a share picks up again from a small recovery frame instead of a full keyframe, so the others watching no longer see a burst
- Screen shares on slow or busy connections keep their lag low: a frame is not encoded while earlier ones still wait on the link, the bitrate follows what the connection carries, a watcher who falls behind is skipped until they catch up instead of being sent seconds of backlog, and sharing runs below normal priority so games keep the processor

### Fixed
- Switching between channels no longer makes the message box fade out and back in; only the messages change
- A voice channel's page no longer has a chat button that opened an empty chat which never loaded
- A server's tooltip no longer covers its right-click menu, and the menu only offers Move up or Move down where the server can move
- "View server as" says so when the server has no roles besides @everyone
- Tab and Shift+Tab now move between buttons, links and list entries in settings, with the focus ring; Enter or Space presses them
- Opening an invite link for a server you are already signed in to joins with that account (or just opens the server) instead of asking you to create an account
- A signed-out account's row keeps "Sign in" visible when its name is long
- An empty voice channel says "Nobody is here yet" in the middle of the page
- The "Enter sends" setting explains what Enter does when it is off
- Notices on settings pages no longer cover the settings list and its way back
- The "Remove account?" dialog has room for its three buttons
- Text and buttons in the built-in themes meet the WCAG AA contrast guideline: darker red buttons in Dark, a deeper gold accent, green and amber in Light, a lighter error red in Neko
- Members who may not start a channel key no longer get an error while answering another device's key request
- Copying selected messages with Markdown off copies the text as shown, not formatted
- A font in Settings that is not installed on this computer falls back to Hermes' own JetBrainsMono Nerd Font instead of one Windows picks, so code blocks stay monospaced
- Sharing a window runs at full frame rate on the GPU instead of about one frame a second
- No more "pulse" every few seconds: keyframes are no longer sent on a timer, and a keyframe for someone who starts watching no longer comes out blotchy and discoloured.
- Fine lines (a terminal's scanlines, thin text) no longer turn into wide stripes when a share is scaled down, on the sharer's side or in a smaller tile or window. Watchers with a GPU decoder now also spend less processor time per picture.

### Security
- Updated serde_json (a crafted message could overflow the server's stack), zstd, url and curve25519-dalek for published advisories; CI now checks advisories and licences with cargo-deny

## 1.4.4

### New
- Screen sharing has an upload limit (Settings, Screen sharing), 8 Mbit/s by default, so a share leaves room for games on both ends

### Changed
- The hardware encoder favours quality, for sharper shares at the same upload, and small share tiles shimmer less
- People without a profile picture show a silhouette in your theme's colours
- Messages this device cannot read yet show as a placeholder whose characters slowly change, with no name or picture; the lock beside it says why
- A share opened in its own window shows only there; its tile in the call says so, and the same button brings the share back
- Sharing your screen without a hardware video encoder uses several processor cores: about twice the frame rate at 1080p
- Your profile card, opened from your name at the bottom of the sidebar, sits as far from the window's bottom as from the sidebar

### Fixed
- A screen share shown larger than it was sent no longer looks blocky or broken up
- A channel no longer keeps its unread dot when there is nothing new in it
- Opening a screen share in its own window no longer crashes Hermes
- Watching a 1080p or larger share at 60 fps no longer drops many of its pictures while the screen moves
- Coloured text and edges in shares you watch no longer get blocky colour fringes

## 1.4.3

### New
- A "Codes" link under the time and date patterns (Settings > Chat) lists every code with what it gives right now
- Settings > Appearance > Layout: choose how long the pointer rests on a long description before it scrolls, from 0 to 2 seconds
- Settings > Diagnostics: choose how long old logs are kept, from 3 to 30 days
- A user guide (docs/user-guide.md) that tours the app's features

### Changed
- Settings descriptions too long for their line no longer hide behind an (i): resting the pointer on one scrolls it to its end, and it goes round again while the pointer stays
- Updates moved to Settings > About: "Check for updates" sits by the version number and says how the check went, with "Check for updates on start" and "Auto-update" under it
- "Animate in the background" sits under "Animate pictures" in Settings > Chat, and can only be turned on while that is on
- Voice channels no longer take text messages (servers from this version refuse them)

### Fixed
- Videos show their real shape and a sharp first picture before they are played, also ones sent without a picture
- Videos recorded with the phone held upright show and play upright, no longer squeezed into a wide box
- A channel no longer stays unread after its newest message was deleted, and voice channels never show as unread
- The screen share picker no longer cuts off the bottoms of window and program names at larger text sizes; hovering a name shows it in full
- Notifications show mentions as @name and text without its formatting, instead of raw mention codes; spoilers stay hidden

## 1.4.2

### New
- See what's new before you update: clicking the update notice lists the changes of every version since yours, each version on its own, with the Update button below
- A new updater window
  - Hermes steps aside while it updates and opens again on the new version
  - The × in its corner cancels the download, and Hermes comes back as it was
  - With automatic updates on, Hermes opens straight into the updater when a new version is out
- A new Windows installer
  - The first page asks for a normal or a portable installation
  - It follows Windows' light or dark mode
  - The licence opens inside the installer, so it needs no internet
  - Installing or uninstalling only closes the Hermes in that folder; other copies keep running
  - Uninstalling can also delete your data (it asks first, and the answer starts on No)
- Portable installations
  - Sign-ins and encryption keys can stay in the Hermes folder instead of Windows' credential store (Settings > Window & startup > Portable)
  - Updates are downloaded into the folder, so nothing is left on the computer

### Changed
- An installation made by the old installer is taken over in its folder, and Apps & features lists Hermes once
- Right-click menus of the empty space in the server list and the channel list open where you clicked
