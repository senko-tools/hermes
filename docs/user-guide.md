# Using Hermes

A short tour of the desktop client, so that features in menus and the *More* parts of settings are
easy to find. For hosting a server, see [self-hosting.md](self-hosting.md) and the
[README](../README.md#hosting-a-server).

## Three things to know first

- **Right-click almost anything:** servers, channels, messages, people, voice users, invites.
  Every action lives in those menus. Less common message actions (quote, save, forward, pin,
  copy link) are under **More** in a message's menu.
- **`Ctrl+K` opens the command bar.** It jumps to any channel, DM, person, server, theme or
  action, such as *Mentions*, *Saved messages*, *Leave voice* and *Add an account*.
- **`Ctrl+F` searches.** The search box takes filters (see [Search](#search)).

## Getting in

- The first start opens **Setup**: pick a server, make an account or sign in, choose what opens
  your messages on a new device, then a few first choices (theme, notifications, who can message
  you, a microphone test). *Settings → Account → Run Setup again* shows the last two pages again.
- Later, open an invite link (`hermes://…` or the `https://…/invite/…` link a friend sends), or use
  **Add an account**: paste a link or an address, or pick a server by name.
- Your own servers can be in that list too: *Settings → Account → Servers to pick from*. A portable copy leaves this list out, because its settings lie beside the program, where someone
  else could have put them.
- You can be signed in to several servers (instances) at once. Each one has its own spaces, DMs
  and friends.
- **Portable copy:** the portable zip keeps settings, logs and keys in its own folder. See
  *Settings → Window & startup → Portable*.

**Forgot your password?** If your server uses email and your account has an address (Settings, *Account*), press
*Forgot your password?* where you sign in. You get a code by mail and choose a new password. It signs you in, but it
does not open older messages: those need your recovery key, or a device of yours that still has them. On a server
without email, whoever runs it can give you a new password.

## Servers, channels and DMs

- The rail on the left lists your servers. *Move up* and *Move down* in a server's menu reorder
  them.
- **Text channels** are for chat. Double-click a **voice channel** to join it.
- Drag channels to reorder them or move them into categories. You need *Manage channels* for
  this.
- **DMs and group DMs** are listed with your friends under the Friends icon on the rail. Someone
  who doesn't share a server with you may arrive as a *message request*, depending on your
  privacy settings.
- **Notifications** per server or channel are in its menu: *Notify: all / only @mentions /
  nothing*, or *Mute* for a while.
- **Unread:** `Alt+Shift+Down` / `Alt+Shift+Up` go to the next or previous unread channel.
  `Escape` marks the open channel as read. *Mark unread from here* (in a message's menu) moves
  the read mark back.
- **Checking permissions:** with *Manage roles*, *View server as…* (in a role's or member's menu,
  or above the list in Server settings, Roles, for several roles at once) shows the server as they
  see it: channels they can't see disappear, and what they couldn't do is locked. Only that server
  changes, an eye shows on its icon, and nothing can be changed until you press *Stop*. You never
  see more than you can see yourself.

## Messages

- **Formatting:** `**bold**`, `*italic*`, `` `code` ``, fenced code blocks with a language
  (highlighted, with a copy button), `> quotes`, `||spoilers||` and links. The eye button next to
  the message box shows a formatted preview.
- **Files:** drag them in, paste them, or use the attach button. Pictures, GIFs, videos and sound
  files play in the chat (videos and sounds need the FFmpeg that comes with the installer).
- **Reply, react, edit, delete:** from the message's menu, or from the buttons shown on hover.
- **Select** (in a message's menu) picks several messages to delete at once: `Ctrl+click` adds
  one, `Shift+click` a range.
- **Saved messages** are a private bookmark list: *More → Save message*, then *Saved messages*
  in the command bar.
- **Pinned messages** belong to the channel: *Pinned messages* in the channel's menu.
- **Jump to a date:** the calendar button in the channel header.
- **Personal touches:** in a person's menu, *Name them for me…* and *Personal note…* are seen
  only by you.

## With the keyboard or a screen reader

- `Tab` and `Shift+Tab` go through everything that can be pressed; `Enter` or `Space` presses it. In a menu or a dialog
  they stay inside it, and `Escape` closes it.
- **Messages:** `Shift+Tab` from the message box (or `Ctrl+Up`, which can be changed in *Settings → Keybinds*) puts a frame
  around the newest message. `Up`, `Down`, `Page Up`, `Page Down`, `Home` and `End` move it, and `Escape` goes back to the
  message box.

  | Key | What it does with the framed message |
  |---|---|
  | `R` | Reply |
  | `E` | Edit, if it is yours |
  | `A` | React: `1` to `9` choose one, `0` shows all emoji |
  | `Enter` or the menu key | Its menu |
  | `Ctrl+C` | Copy the text |

- **Screen readers** (Narrator, NVDA, Orca): everything has a name, and a framed message is read out whole. What others
  write in the open chat is read as it comes; *Settings → Notifications → Read out new messages* turns that off.

## Search

Search all your servers, or one server or channel, with `Ctrl+F` or the search button. Filters
go into the search text:

| Filter | Example |
|---|---|
| `from:` | `from:alice` |
| `in:` | `in:general` (when searching one server) |
| `has:` | `has:image`, `has:video`, `has:sound`, `has:file`, `has:link`, `has:poll`, `has:pinned` |
| `before:` `after:` `during:` | `after:2026-11-01` |

The *Mentions* page (in the command bar) lists every message that mentions you.

## Polls
- The bars button beside the paperclip makes one: a question, two to ten options, how long it is open, and whether
  people can choose several. A new empty option appears when you fill in the last one.
- Click an option to vote, click it again to take the vote back, or another one to change it.
- Whoever made it, and people with *Manage Messages*, can end it early from the message's menu. It can't be edited,
  because people voted on what it says.
- Others see only the numbers. The server knows who chose which option; in encrypted chats it does not know what the
  options say.

## Threads
- *Reply in thread* in a message's menu opens a pane beside the chat, for talking about that message without filling the
  channel. Only in servers' text channels.
- The message then shows how many replies it has, with a dot when some are new to you; click it to open the thread. The
  *Threads* button over the chat lists the channel's threads.
- You follow a thread when you started it, wrote or were mentioned in it, opened it, or it is about your message.
  The channel then lights up for new replies, and you are notified as set for the channel. Other threads stay quiet.
- Drag the pane's edge to resize it. Escape or its cross closes it, and what you were writing is kept.
- Threads are as encrypted as their channel, and the same people can read them.

## Feeds and webhooks
- A **feed** channel is where other programs post: build results, alerts, news. Choose *Feed* when you make the channel.
  People read and react there, but only webhooks write.
- *Server settings → Channels & permissions → the feed → New webhook* gives an address. Copy it then: it isn't shown
  again. Whoever has it can post, so delete the webhook if it gets out.
- Give the address to a program that can post to a webhook, or try it yourself:
  `curl -H "Content-Type: application/json" -d '{"content":"Soup is ready"}' <address>`. Add `"username"` to post under
  another name.
- Feeds are **not end-to-end encrypted**, because the posts reach the server in clear. Hermes says so in the channel. An
  existing channel can't be turned into a feed.

## Bots

Bots answer commands: type `/` to see those of the bots here. An answer marked *only you can see this* is just that. Every bot
has a BOT tag, and its profile says whose it is. Mention a bot and it gets that message; Hermes says so before you send.
Everyone can press the buttons under its messages. A bot sees what you send to it, and its
owner can read that. It sees nothing else that is written, unless somebody who manages the server let it read a channel: then it says so
above the message box there.

Server settings, *Bots*, adds one (needs *Manage Server*); Settings, *Bots*, makes your own: see [bots.md](bots.md).

## Your server's own emoji
- *Server settings → Emoji* (needs *Manage Server*): add PNG, JPEG, WebP or GIF pictures. Each gets its
  file's name; rename it there. Still pictures are made small for you; animated ones may have 512 kB.
- Type `:name:`, pick a suggestion, or use the emoji picker's *Server emoji* tab. They work in messages
  and as reactions, in every chat you have on that instance.
- Once one is removed, messages show its name instead.
- The pictures and names are **not encrypted**. Which messages use them is, like the messages.

## Voice messages
- The **microphone button** in the message box starts recording, for up to 10 minutes. The microphone,
  noise suppression and volume are those from *Settings → Voice & Audio*.
- **Enter** or the send button sends it. **Escape** or the cross throws it away. The paperclip stops
  and adds the recording to the message you are writing.
- Leaving the chat stops the recording and keeps it in that chat's message box.
- It is encrypted like any other file. A call you are in doesn't hear you while you record.

## Voice, calls and screen sharing

- Double-click a voice channel to join it (*Settings → Voice* can make it one click). The panel at the bottom has mute, deafen, camera, screen share and
  leave. `Ctrl+Shift+M` and `Ctrl+Shift+D` toggle mute and deafen.
- **Push-to-talk** and its key are in *Settings → Voice & Audio*. That tab also has noise
  suppression, echo cancellation, automatic gain and the input sensitivity meter.
- **Per-person volume:** right-click someone in voice → *Volume…* or *Mute for me*.
- **Calls:** *Join voice* in a DM's or group DM's menu starts a call; the others are rung.
- **Camera:** the camera button first shows a picture only you see, where you can also pick another
  camera. *Turn on camera* shows it to the call. Press the button again to turn it off; it never
  turns on by itself. Click someone's picture to enlarge it, or choose *Hide camera* in their menu. The button is missing where the server
  needs an update.
- **Screen sharing:** the share button opens a picker of screens and windows, with a switch for
  sharing their sound (when the server passes it on). Others click your share to watch it, and can pop it out into its own window.
  Quality and frame rate are in *Settings → Screen sharing*.

## Your profile and status

- Click your name at the bottom left for your profile; right-click it for status (Online, Idle,
  Do not disturb, Invisible), Add an account and Sign out (which asks first). While you are
  signed out, a click opens sign-in. The profile card is edited in place: avatar, banner, display
  name and bio.
- *Settings → Account* has your password, two-factor authentication, the devices you are
  signed in on, and *Your data* (export, your messages as text, delete account). *Privacy & safety* has who may DM you
  and blocked people.

## Encryption

DMs and channels marked encrypted are end-to-end encrypted: the server stores only ciphertext.
New devices and new members get keys as described in [e2ee.md](e2ee.md). Server owners choose
per server whether new members can read earlier messages (*Server settings → Encryption*).

**Signing in is enough to read your messages.** With *Easy sign-in* (*Settings → Privacy*, on for
new accounts) your name and password open your older messages on a new device. The server keeps
your keys sealed and is never sent the password itself, so it can't open them. What that means:
- Pick a good password: it is what protects your messages if someone steals the server's data.
- If you forget it, whoever runs the server can give you a new one for signing in, but that
  doesn't open your messages. A device that still has them does, or a *recovery key*
  (*Settings → Privacy*). Keep it somewhere safe.
- Accounts from before this turn it on once, in *Settings → Privacy*.
- **Messages you can't read** have one line under them that says why. A button is there when something
  helps: *Bring my keys*, *Get its keys* or *Ask again*.
- **Letting devices in:** where new devices need approval, someone with *Manage Server* sees each device
  once, with its channels and when it asked. *Turn down* tells the person; they can ask again.
- **Recovery key check:** every half year Hermes asks for its last 4 characters. If you no longer have
  it, make a new one while your devices still open your messages.
- **Before messages would be lost** (removing an account, signing out your devices), Hermes warns you
  and offers to back up your keys first.
- *Turn off* means only a recovery key or another device of yours opens older messages on a new
  one: *Bring my keys here* asks another device (both show a six-digit number; check they match).
- If someone may know your password, change it and tick *Someone may know my old password*.
- *Remove* an account (in *Settings → Account*) deletes that device's keys, with your saved
  messages, notes and drafts; *Sign out* keeps them.
- Uninstalling and choosing to delete your data deletes the keys too.

Messages that are not the usual case say so beside their time: *not encrypted*, *no key* (this
device can't read it; hover it for why) or *unverified* (its signature did not check out).

Messages this device cannot read yet show as made-up text whose characters slowly change. To
keep them still, turn off *Settings → Chat → Animate unreadable messages* (reduced motion in
Windows keeps them still too).

## Settings worth knowing

- **Settings search:** type in the box at the top of Settings. It also finds settings in folded
  *More …* parts and opens them.
- **Appearance:** themes (one, or one for a light and one for a dark system), UI scale, text size, sidebar side and avatar shape. `Ctrl+=`, `Ctrl+-`
  and `Ctrl+0` zoom.
- **Chat:** time and date formats (the *Codes* link lists every code), motion, animated pictures,
  picture size and downloads.
- **Keybinds:** every shortcut above can be changed.
- **Plugins:** small additions other people make, or you: see [plugins.md](plugins.md). Hermes shows what each
  could do before it runs. `hermes --safe-mode` starts without them.
- **Diagnostics:** tests your connection to each server, your microphone and speakers. *Developer
  mode* adds *Copy … ID* to menus. *Keep old logs for* sets how long old logs stay.
- **`config.toml`** in the config folder (*About → Settings file*) has every setting with what it is for; see
  [settings-app.md](settings-app.md). Restart Hermes after editing it.
- **About:** version, *Check for updates*, logs and debug info for bug reports.

## Several chats at once

A share can be popped out into a window of its own. With *Settings → Window → Experimental: more
windows* a call and any chat can have one, too (in the chat's menu, or with a middle click).
`Ctrl+B` hides the sidebar and `Ctrl+U` hides the member list.

## When something goes wrong

- [Troubleshooting](troubleshooting.md) lists common problems and what to do.
- *Reconnect* and *Go offline* are in the menu of each account (instance).
- *Settings → Diagnostics* explains what works and what doesn't.
- Logs are in the `logs` folder of your config folder (*About → Logs*). A crash leaves a
  `crash-….log` there, with the last lines of the log; the next start offers it once (*Open
  report*, *Copy*). Attach it to a bug report.
- Not every crash leaves a report: when Hermes is ended from outside or aborts (a stack
  overflow, running out of memory, a crash inside a graphics or sound driver), the log just stops.
  A hang leaves a `freeze-….log` instead.
