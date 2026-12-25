# Bots

A bot answers commands like `/roll 20` in your servers, and what people write to it directly. It is a
program that runs on a computer of yours: your PC, a Raspberry Pi, a server. Making one takes a text file.

- [Your first bot](#your-first-bot)
- [Adding a bot to a server](#adding-a-bot-to-a-server)
- [Using bots](#using-bots)
- [What a bot can do](#what-a-bot-can-do)
- [bot.json: what it may reach](#botjson-what-it-may-reach)
- [Keeping it running](#keeping-it-running)
- [Its key](#its-key)
- [Limits](#limits)
- [What a bot sees, and what protects you](#what-a-bot-sees-and-what-protects-you)
- [For hosts](#for-hosts)

## Your first bot

You need the program `hermes-bot`. Build it from the source code with
`cargo build --release -p hermes-bot`; you find it in `target/release`.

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

Three bots to start from are in [`examples/bots`](../examples/bots): dice, reminders, and one that says
which of your services are up. Copy one's `main.luau` (and `bot.json`) into your folder.

## Adding a bot to a server

Server settings, *Bots*, needs *Manage Server*. You see what the bot can do and who made it before it is
added. A bot of someone else can only be added if they turned on *Others can add it*.

Whoever adds a bot stands for it: it never can do more there than that person. If they leave or
lose the right, the page says that the bot can do less. Someone else with *Manage Server* takes it over with
*Permissions…*, *Allow*.

Without *Write messages*, only whoever used a command sees the answer.

## Using bots

- Type `/` for the commands of the bots here. `<this>` is needed, `[this]` is not. Put several words that belong
  together in quotes: `/remind "20m" tea`. The last text option takes the rest of the line.
- Hermes' own commands come first, then those of your plugins, then bots. If two bots have the same command,
  write `/roll@dice`.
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
| `bot.command{ name, description, options, run }` | A command. Options have a `name`, `description`, `required`, and a `kind`: `text`, `number`, `yes_no` or `choice` (with `choices = {…}`) |
| `call.options.name` | What was typed, already of the right kind; `nil` if left out |
| `call.user.name`, `.username`, `.id` | Who asked |
| `call.channel`, `call.private` | The channel's ID, and whether it is a direct message |
| `call.reply(text)` | Answers now, and more than once if you like. Gives the message, which has `edit(text)` and `delete()` |
| `call.whisper(text)` | Answers so that only whoever asked sees it |
| `bot.on_message(function(message) … end)` | A direct message to the bot: `message.text`, `.user`, `.reply(text)` |
| `bot.storage.get(key)`, `.set(key, value)` | Kept when the bot stops, in `data/storage.json` |
| `bot.fetch(url, { method, headers, body })` | Asks a website named in `bot.json`; gives `status`, `content_type` and `body` |
| `bot.json.encode(value)`, `.decode(text)` | |
| `bot.after(seconds, run)`, `bot.every(seconds, run)` | Later, and again and again |
| `print(…)` | To the window the bot runs in |

A command can be answered for 24 hours, also from `bot.after`, as long as the bot keeps running. If the
channel got a new key meanwhile, that works for 15 minutes, while whoever asked is online.

If a command fails, its error is in the window the bot runs in, and whoever asked is told that something went
wrong.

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
| Work without a pause | 50 ms; waiting for a website or an answer doesn't count |
| Storage | 1 MB |
| Timers | 100 at once |

## What a bot sees, and what protects you

- **A bot sees the commands and messages people send to it**, who sent them and where. It gets nothing of what people
  write to each other, not who is online or typing, and no member lists. The server doesn't send it,
  and in encrypted channels the bot has no key to read it with.
- **Commands and answers are encrypted**, also from the server. It sees that you used a bot, which one, and when, but
  not the command or what you wrote. A bot's list of commands is not secret.
- **A bot is marked everywhere**, by the server and not by its maker, and its profile says whose it is. It is a bot for
  good: a person's account can't become one, nor the other way around.
- **What you send to a bot, its owner can read**, like a message to a person. Only add bots of people you trust.
- **Your app checks the bot's key.** Its owner's device signs it, so the server can't put itself in between.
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
