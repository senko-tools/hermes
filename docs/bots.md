# Bots

A bot answers commands like `/roll 20` in your servers, and what people write to it directly. It is a
program that runs on a computer of yours: your PC, a Raspberry Pi, a server. Making one takes a text file.

- [Your first bot](#your-first-bot)
- [Adding a bot to a server](#adding-a-bot-to-a-server)
- [Using bots](#using-bots)
- [What a bot can do](#what-a-bot-can-do)
- [Buttons and lists](#buttons-and-lists)
- [Writing by itself](#writing-by-itself)
- [Moderating](#moderating)
- [Reading a channel](#reading-a-channel)
- [One message from a script](#one-message-from-a-script)
- [Bots in other languages](#bots-in-other-languages)
- [bot.json: what it may reach](#botjson-what-it-may-reach)
- [Keeping it running](#keeping-it-running)
- [Its key](#its-key)
- [Limits](#limits)
- [What a bot sees, and what protects you](#what-a-bot-sees-and-what-protects-you)
- [For hosts](#for-hosts)

## Your first bot

You need the program `hermes-bot`: a download on the [releases page](https://github.com/senko-tools/hermes/releases) from
1.6.0 on, for Windows and for Linux (x86_64 and ARM, like a Raspberry Pi with a 64-bit system). Or build it from the
source code with `cargo build --release -p hermes-bot`; you find it in `target/release`.

1. Make a folder with a bot that works:

   ```
   hermes-bot new my-bot
   ```

2. It asks for the bot's key. In Hermes, open Settings, *Bots*, *New bot…*, give it a name, and *Copy
   key*. Paste it.
3. Start it:

   ```
   hermes-bot run my-bot
   ```

4. In Hermes, open your server's settings, *Bots*, *Add bot…*, and enter its name.
5. Type `/hello` in a channel.

Now open `my-bot/main.luau` in any editor, change something, and start it again (Ctrl+C stops it).

The language is [Luau](https://luau.org), a safer and faster Lua, the same as for [plugins](plugins.md).
For completion while typing, give your editor's Luau extension the file `types/bot.d.luau`.

Bots to start from are in [`examples/bots`](../examples/bots): dice, reminders, one that says which of your services
are up, one that greets and moderates (`helper`), a word filter, a log, and one in Python. Copy one's `main.luau` (and `bot.json`) into your folder.

## Adding a bot to a server

Server settings, *Bots*, needs *Manage Server*. You see what the bot can do and who made it before it is
added. A bot of someone else can only be added if they turned on *Others can add it*.

Whoever adds a bot stands for it: it never can do more there than that person. If they leave or
lose the right, the page says that the bot can do less. Someone else with *Manage Server* takes it over with
*Permissions…*, *Allow*.

What you can tick:

| | |
|---|---|
| Write messages | In every channel that whoever adds it can write in. Without it, only whoever used a command sees the answer |
| Remove people | Also timeouts. Like you, it can't touch the owner or people with a role as high as yours |
| Ban people | |
| Delete messages | Anyone's, in the channels it reads |
| Hear who joins and leaves | |
| Hear of moderation | Who removed, banned or timed out whom. Needs someone who can see the audit log |

What a bot does is in the audit log under its own name.

**Reading a channel** is asked for apart: *Reading…* beside the bot. Everything written in the channels you tick goes to
the bot from then on, and so to whoever runs it. Everyone in the channel sees, above the message box, that a bot reads it.
Untick a channel and the bot gets nothing more.

## Using bots

- Type `/` for the commands of the bots here. `<this>` is needed, `[this]` is not. Put several words that belong
  together in quotes: `/remind "20m" tea`. The last text option takes the rest of the line.
- Hermes' own commands come first, then those of your plugins, then bots. If two bots have the same command,
  write `/roll@dice`.
- Where a command wants a person, write `@name`.
- **Buttons** and lists under a bot's message can be pressed by everyone who reads it; the bot is told who did.
  A button that opens a page says where it leads.
- **Mention a bot** (`@dice`) and it gets that message, and only that one. Hermes says so above the message box before you
  send it.
- An answer marked *only you can see this* is above the message box. It isn't kept: copy it if you need it.
- If a bot isn't running, Hermes says so at once and puts what you typed back.
- Click a bot's name to see whose it is, or to write to it directly.

## What a bot can do

```lua
bot.command {
	name = "add",
	description = "Adds two numbers",
	options = {
		{ name = "a", kind = "number", required = true },
		{ name = "b", kind = "number", required = true },
	},
	run = function(call)
		return `{call.options.a + call.options.b}`
	end,
}
```

What `run` returns is posted as the answer.

| | |
|---|---|
| `bot.command{ name, description, options, run }` | A command. Options have a `name`, `description`, `required`, and a `kind`: `text`, `number`, `yes_no`, `choice` (with `choices = {…}`) or `user` |
| `needs = "ban_members"` | In a command: only people with that right here can use it. Others are told so |
| `call.options.name` | What was typed, already of the right kind; `nil` if left out |
| `call.user.name`, `.username`, `.id`, `.mention` | Who asked. `mention` in a message notifies them. An option of the kind `user` has `name`, `username` and `id` |
| `call.can("kick_members")` | Whether they may do that here |
| `call.channel`, `call.server`, `call.private` | The IDs of the channel and server, and whether it is a direct message |
| `call.reply(text)` | Answers now, and more than once if you like. Gives the message, which has `edit(text)` and `delete()` |
| `call.whisper(text)` | Answers so that only whoever asked sees it |
| `bot.on_message(function(message) … end)` | A direct message to the bot: `message.text`, `.user`, `.reply(text)` |
| `bot.on_mention(function(message) … end)` | A message in a channel that names it; also `whisper` and `can` |
| `bot.on_read`, `bot.on_deleted` | [Reading a channel](#reading-a-channel) |
| `bot.on_event(function(event) … end)` | `event.what` is `joined`, `left`, `kicked`, `banned`, `unbanned` or `timed_out`, with `.user`, `.server`, and where it fits `.by`, `.reason`, `.seconds`. Only what was ticked |
| `bot.storage.get(key)`, `.set(key, value)` | Kept when the bot stops, in `data/storage.json` |
| `bot.fetch(url, { method, headers, body })` | Asks a website named in `bot.json`; gives `status`, `content_type` and `body` |
| `bot.json.encode(value)`, `.decode(text)` | |
| `bot.after(seconds, run)`, `bot.every(seconds, run)` | Later, and again and again |
| `print(…)` | To the window the bot runs in |

A command can be answered for 24 hours, also from `bot.after`, as long as the bot keeps running. If the
channel got a new key meanwhile, that works for 15 minutes, while whoever asked is online.

If a command fails, its error is in the window the bot runs in, and whoever asked is told that something went
wrong.

## Buttons and lists

```lua
bot.command {
	name = "ready",
	run = function(call)
		call.reply("Ready?", {
			buttons = {
				{ id = "yes", label = "Yes", style = "primary" },
				{ id = "side", label = "Side", choices = { "left", "right" } },
				{ label = "Rules", url = "https://example.org/rules" },
			},
		})
	end,
}

bot.on_press("yes", function(press)
	press.message.edit(`{press.user.name} is ready.`)
end)

bot.on_press("side", function(press)
	return `You took {press.choice}.`
end)
```

- `style` is `normal`, `primary` or `danger`. A message has up to 25 buttons and lists.
- What `on_press` returns only the person who pressed sees. `press.reply(text)` answers everyone.
- `press.message.edit(text, { buttons = … })` changes the message; without `buttons` it has none any more.
- An ID like `vote:12` runs `on_press("vote", …)`, and `press.value` is `12`. That way old buttons work after
  the bot was started again.
- **Everyone can press.** Check who did: `if not press.can("ban_members") then return "Not for you." end`
- **What was pressed is only what somebody's app says.** A changed app can press an ID, or name a choice or a message, that
  isn't there. Look at `press.value` and `press.choice` before you act on them.

## Writing by itself

```lua
bot.every(3600, function()
	bot.post("My server/general", "An hour has passed.")
end)
```

| | |
|---|---|
| `bot.post(channel, text, { buttons })` | Writes in a channel: its ID, `"#name"`, or `"server/name"`. Gives the message |
| `bot.channels()` | Those it may write in or reads, each with `id`, `name`, `server` and `reads` |
| `bot.message(channel, id)` | A message of its own from before, to `edit` or `delete`. Keep `message.channel` and `message.id` in the storage |

It needs *Write messages*. A channel nobody has written in yet has no key, so a bot can't write there first.

## Moderating

```lua
bot.command {
	name = "quiet",
	options = { { name = "who", kind = "user", required = true } },
	needs = "kick_members",
	run = function(call)
		bot.timeout(call.server, call.options.who, 600)
		return "Ten minutes of quiet."
	end,
}
```

`bot.kick(server, user)`, `bot.timeout(server, user, seconds)` (0 ends it), `bot.ban(server, user, { reason, hours,
delete_hours })`, `bot.unban(server, user)`.

**The bot has rights that whoever types a command may not have.** Without `needs` or `call.can`, everyone could ban
through it. The names are those of the rights in Hermes: `manage_space`, `manage_channels`, `manage_roles`,
`kick_members`, `ban_members`, `manage_messages`, `mention_everyone`, `view_audit_log`.

## Reading a channel

```lua
bot.on_read(function(message)
	if string.find(string.lower(message.text), "durian", 1, true) then
		message.delete()
	end
end)
```

| | |
|---|---|
| `bot.on_read(function(message) … end)` | Something was written, or changed (`message.edited`), in a channel the bot reads or a thread there. It has `id`, `text`, `user`, `channel`, `server`, `files` (names and sizes), `answers` (the ID of the message it answers), `can`, `reply` and `delete` |
| `bot.on_deleted(function(message) … end)` | One was deleted: its `id`, `channel` and `server` |

- Someone who manages the server has to let it: server settings, *Bots*, *Reading…*. That ends when they can no longer
  manage it or see the channel, and when the bot gets a new key. Then somebody lets it again.
- What `on_read` returns is posted for everyone. Nothing here is *only for you*.
- It gets nothing from before it was let in, nothing written while it isn't running, no contents of files, and nothing other bots
  write.
- Deleting others' messages needs *Delete messages* too.
- **People trust you with what they write.** Tell them what the bot is for, and keep nothing you don't need: what a
  script stores or prints is not encrypted.

## One message from a script

```
hermes-bot send "#general" "Backup done" --bot /path/to/my-bot
df -h | hermes-bot send "My server/alerts" - --bot /path/to/my-bot
```

It is encrypted like any other. The folder only needs the bot's key. `-` takes the text from the input; what is typed
after `send` others on that computer could see in the list of programs.

## Bots in other languages

```
hermes-bot run my-bot --program "python bot.py"
```

`hermes-bot` signs in and encrypts, and talks with your program over its input and output: one JSON object a line, at
most 1 MB. [`examples/bots/python/bot.py`](../examples/bots/python/bot.py) is a whole one without any library.

**Such a program is not locked in**: it can do everything you can on that computer. It isn't given the bot's key,
but could read it from the folder.

It gets:

| | |
|---|---|
| `{"t":"start", "storage": …}` | First. Answer with your commands, then `{"t":"ready"}` |
| `{"t":"call", "id", "what", "data"}` | `what` is `command`, `press`, `message`, `mention`, `event`, `read` or `deleted`; `data` has what Luau gets, `at` for answering, and `may`, the rights of whoever asked. Say `{"t":"done", "id"}` when finished, with `"error"` if it went wrong |
| `{"t":"reply", "request", "error", "data"}` | The answer to your request with that number |

It says:

| | |
|---|---|
| `{"t":"bot", "what":"command", "data":{name, description, options, needs}}` | One for each command, before `ready` |
| `{"t":"bot", "request":1, "what", "data"}` | `what` is `post` `{at` or `channel, text, buttons}`, `edit` `{…, message}`, `delete`, `whisper` `{at, text}`, `channels`, `kick`, `timeout`, `ban`, `unban`. A button says its `kind`: `button`, `link` or `choice` |
| `{"t":"store", "data": …}` | Keeps this; you get it back at the start |
| `{"t":"log", "text"}` | To the window. What you write to the error output shows there too |

Ignore what you don't know: later versions may send more.

## bot.json: what it may reach

```json
{
  "main": "main.luau",
  "websites": ["api.example.org"],
  "home_network": ["192.168.1.10:8096", "127.0.0.1:3000"]
}
```

The script reaches only what is here. Websites are named without `https://`, and are always asked over https. Your own
computer and network are listed as addresses with their port, and plain http is fine there. Everything can be
left out.

## Keeping it running

On Linux, let systemd start it. As `/etc/systemd/system/my-bot.service`:

```ini
[Unit]
Description=My Hermes bot
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/hermes-bot run .
DynamicUser=yes
StateDirectory=my-bot
WorkingDirectory=/var/lib/my-bot
Restart=on-failure
RestartSec=10
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
```

Put what is in the bot's folder into `/var/lib/my-bot`, then `systemctl enable --now my-bot`.
`journalctl -u my-bot` shows what it prints.

It connects again by itself after a lost connection. When its key was replaced or the bot deleted, it stops and
says so.

## Its key

The bot key is one line, in `bot.key` in the bot's folder or in the environment variable `HERMES_BOT_KEY`. **Whoever has
it is the bot**: don't put it into a chat or on GitHub (`hermes-bot new` writes a `.gitignore` that leaves it
out). If someone got it, Settings, *Bots*, *New bot key*: the old one stops working at once.

Hermes shows the key once and doesn't keep it. Lost it? Make a new one too.

Run a bot with one program at a time.

## Limits

| | |
|---|---|
| Bots per person | 10, unless the host says otherwise |
| Commands | 100, each with up to 10 options |
| Memory of the script | 32 MB |
| Private answers | 20 to one command, within 15 minutes |
| Work without a pause | 1 second; waiting for a website or an answer doesn't count |
| Storage | 1 MB |
| Timers | 100 at once |
| Removing, banning, timeouts | half of the server's `actions_per_minute` in a minute |

## What a bot sees, and what protects you

- **A bot sees the commands, button presses and messages people send to it**, who sent them and where, and what was ticked
  when it was added. Unless somebody let it read a channel, it gets nothing of what people
  write to each other, not who is online or typing, and no member lists. The server doesn't send it,
  and in encrypted channels the bot has no key to read it with.
- **Reading is your choice, and shows.** Only someone who manages the server can let a bot read a channel. Their app then
  starts a new key for it and hands the bot that one, so older messages stay closed. Every later key goes to the bot only if
  it can prove that it was let in: the server saying so is not enough. Taking it back starts a key without the bot.
- **Commands and answers are encrypted**, also from the server. It sees that you used a bot, which one, and when, but
  not the command or what you wrote. A bot's list of commands is not secret.
- **A bot is marked everywhere**, by the server and not by its maker, and its profile says whose it is. It is a bot for
  good: a person's account can't become one, nor the other way around.
- **What you send to a bot, its owner can read**, like a message to a person. Only add bots of people you trust.
- **Your app checks the bot's key.** Its owner's device signs it, so the server can't put itself in between.
- **What a bot writes by itself** is weaker against a server run by someone hostile: nobody asked, so the bot has to take
  the server's word for who is a member, and such a server could make up one to read those messages. Answers to
  commands, presses and mentions don't have this gap.
- **For you as its owner:** the script runs in a process of its own that can't open files, start programs or reach the
  network, and never sees the bot's key. `hermes-bot` does those things for it, after checking them against
  `bot.json`.

How the encryption works: [e2ee.md](e2ee.md#bots).

## For hosts

In `hermes.toml`, or in Settings, *Administration*:

```toml
[bots]
enabled = true              # false: no bots can be made or added; those there already go on
who_can_create = "everyone" # everyone | admins (of this instance)
max_per_user = 10
```

Bots have limits of their own, and never become admins. Deleting or disabling an account stops its bots too.
