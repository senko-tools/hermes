# Plugins

Plugins add things to the desktop app: commands, buttons, panels, changes to what you type. A plugin
is a folder with two text files, `metadata.json` and `main.luau`. Nothing has to be built or
installed to make one.

- [Using plugins](#using-plugins)
- [Your first plugin](#your-first-plugin)
- [metadata.json](#metadatajson)
- [What a plugin can do](#what-a-plugin-can-do)
- [Recipes](#recipes)
- [Limits](#limits)
- [How you are protected](#how-you-are-protected)

## Using plugins

1. Open Settings, *Plugins*, *Open folder*, and unpack the plugin there, so that you get
   `plugins/its-name/metadata.json`.
2. Press *Look again*. The plugin is listed, and it is off: none of its code has run.
3. Turn it on. Hermes first shows what it could do from then on. If you don't like something, leave
   it off; there is nothing in between.

When any of its files change, also by an update, it is off until you allow it again. *Forget* deletes
its settings and data; delete its folder to be rid of it.

Three examples to try are in [`examples/plugins`](../examples/plugins): a timer, the weather, and one
that cleans links and counts words.

**If Hermes makes trouble since you added one**, start it with `hermes --safe-mode`: no plugin runs
then, and you can turn it off in the settings.

## Your first plugin

1. Settings, *Plugins*, *New plugin*, *Create*. A small one that works appears in your folder.
2. Turn on *Developer mode* in Settings, *Diagnostics*.
3. Turn the plugin on, then type `/roll 20` in a chat.
4. Open its `main.luau` in any editor, change something, save. It starts again by itself, and what
   you `print` appears under its *Details*.

With Developer mode, saving is enough as long as the plugin asks for no more than you allowed
before.

The language is [Luau](https://luau.org), a safer and faster Lua. If you know Lua, you know it;
[its introduction](https://luau.org/getting-started) takes a few minutes. For completion and
error-checking while typing, give your editor's Luau extension the file `types/hermes.d.luau` from
the new plugin as a definition file.

## metadata.json

```json
{
  "id": "org.example.shortcuts",
  "name": "Shortcuts",
  "version": "1.0.0",
  "api": 1,
  "author": "Example",
  "description": "Writes out short words as you send.",
  "main": "main.luau",
  "permissions": {
    "composer.transform": { "why": "Replaces your short words" }
  },
  "settings": [
    { "key": "brb", "type": "text", "label": "brb becomes", "default": "be right back" }
  ]
}
```

| Key | |
|---|---|
| `id` | Its name for good, like a web address backwards: small letters, digits, `-` and dots |
| `name`, `version` | What people see |
| `api` | The version of this interface: `1` |
| `author`, `description`, `main` | Can be left out; `main` is `main.luau` then |
| `permissions` | What it needs, each with a `why` in your own words |
| `settings` | Hermes makes a settings page out of these |

A misspelled key is an error, and the settings say which one.

**Settings** have a `key`, a `type`, a `label`, and if you like a `hint` and a `default`. The types are
`text`, `number`, `switch` and `choice`; a choice also needs `"options": ["one", "two"]`.

**Themes**: `.toml` files in a `themes` folder of the plugin can be picked in *Appearance* while it is
on. A plugin with only themes needs no permission, but still a `main.luau`, which can be empty.

## What a plugin can do

Everything is in the table `hermes`. Using something without its permission is an
error, which you find in the plugin's log.

| Permission | Gives | |
|---|---|---|
| none | `hermes.settings.get(key)`, `hermes.settings.on_change(run)` | Your settings from `metadata.json` |
| none | `hermes.after(seconds, run)`, `hermes.every(seconds, run)` | Later, or again and again |
| none | `hermes.json.encode(value)`, `hermes.json.decode(text)` | |
| none | `hermes.plugin.id`, `hermes.plugin.version`, `print(...)`, `require("./file")` | |
| `commands` | `hermes.commands.add { name, description, shortcut, run }` | `/name` and Ctrl+K. What `run(args)` returns goes into the message box |
| `composer.transform` | `hermes.composer.on_send(run)` | Change `draft.text` before a message goes out |
| `notify` | `hermes.notify(text)` | A notice inside Hermes |
| `storage` | `hermes.storage.get(key)`, `hermes.storage.set(key, value)` | Kept on this computer |
| `ui.panel` | `hermes.ui.panel { id, title, render }`, `hermes.ui.update(id)` | A panel, opened with Ctrl+K or from the plugin's details |
| `ui.menu` | `hermes.menu.add { label, run }` | An entry under *Plugins* in a message's menu |
| `messages.selected` | the message in `run(message)` of a menu entry | `message.text`, `message.author` |
| `messages.read` | `hermes.messages.on_new(run)` | New messages, only in chats you pick for it |
| `messages.send` | `hermes.messages.send(chat, text)` | Only in chats you pick for it |
| `network` | `hermes.fetch(url, options)` | Only the `sites` named in the metadata, over https |
| `clipboard.write` | `hermes.clipboard.set(text)` | Only right after you used the plugin |
| `links.open` | `hermes.open(url)` | Only right after you used the plugin |

A shortcut needs Ctrl or Alt, such as `"Ctrl+Alt+T"`. Hermes' own keys and commands always win.

**Panels** are described, and Hermes draws them, so they fit every theme. `render` returns parts from
`hermes.ui`: `text`, `button`, `switch`, `input`, `progress`, `divider`, `row` and `column`. After
something in the panel is used, it is drawn again by itself. After anything else, call
`hermes.ui.update(id)`.

`hermes.fetch` and `hermes.messages.send` wait for the answer, and the rest of the plugin goes on
meanwhile. They stop with an error if something goes wrong; `pcall` catches it.

## Recipes

**Replace words as you send**
```lua
hermes.composer.on_send(function(draft)
	draft.text = draft.text:gsub("%f[%w]brb%f[%W]", hermes.settings.get("brb"))
	return draft
end)
```

**A command with a shortcut**
```lua
hermes.commands.add {
	name = "shrug",
	description = "Shrug",
	shortcut = "Ctrl+Alt+S",
	run = function(args)
		return args .. " ¯\\_(ツ)_/¯"
	end,
}
```

**A counter in a panel that is remembered** (`ui.panel`, `storage`)
```lua
local ui = hermes.ui
local count = hermes.storage.get("count") or 0

hermes.ui.panel {
	id = "counter",
	title = "Counter",
	render = function()
		return ui.column {
			ui.text { text = tostring(count), style = "title" },
			ui.button { label = "One more", primary = true, run = function()
				count += 1
				hermes.storage.set("count", count)
			end },
		}
	end,
}
```

**Something from a message's menu** (`ui.menu`, `messages.selected`, `clipboard.write`)
```lua
hermes.menu.add {
	label = "Copy as quote",
	run = function(message)
		if message then
			hermes.clipboard.set("> " .. message.text:gsub("\n", "\n> "))
		end
	end,
}
```

**Ask a website** (`network` with `"sites": ["api.example.com"]`)
```lua
local answer = hermes.fetch("https://api.example.com/things", {
	method = "POST",
	headers = { ["Content-Type"] = "application/json" },
	body = hermes.json.encode { name = "thing" },
})
if answer.ok then
	print(hermes.json.decode(answer.body).id)
end
```

**Answer in a chat you picked** (`messages.read`, `messages.send`)
```lua
hermes.messages.on_new(function(message)
	-- Without this it would answer itself.
	if not message.mine and message.text == "!ping" then
		hermes.messages.send(message.chat, "pong")
	end
end)
```

It writes as you, from your account. Tell the others in that chat.

## Limits

A plugin that breaks the first four is stopped, the rest is refused. One that fails three times is
turned off.

| | |
|---|---|
| Memory | 32 MB |
| Starting | 1 second of work |
| Each time it is called | 50 ms of work. A message you send waits at most 250 ms for the plugins that may change it. Waiting for a website doesn't count |
| Talking to Hermes | 500 messages in 10 seconds |
| Files | 500 files, 16 MB, no links to other places, text only |
| Storage | 1 MB |
| Notices | 6 a minute |
| Messages it sends | 10 a minute |
| Websites | 60 requests a minute, 256 KB there and 512 KB back |

If a plugin fails while you send, the message goes out without it.

## How you are protected

- **It is asked for first.** Hermes reads only `metadata.json` until you say yes, and remembers your
  answer with a fingerprint of all its files.
- **It runs apart from Hermes**, in a process of its own that can't open files, start programs or
  reach the network. If the script language had a hole, Windows and Linux themselves
  still keep it from your files and from starting programs. Only the network would be open to it on Windows.
- **Hermes checks everything it asks for**, each time.
- **It never gets** your password, sign-ins, encryption keys or recovery key. There is no permission for
  them.
- **Websites** have to be named in advance, and can't be your computer or home network.
- **A link it adds to your message is shown to you before it is sent**, because an address can carry
  text out.

What you should still think about: a plugin that can read messages *and* use the internet can give away
what it reads, also from encrypted chats. Hermes warns you in red and names the website. Only you can
decide whether you trust its author.

### Programs as plugins

The other languages and full access some plugins need are possible, but not safe. With

```toml
[plugins]
allow_unsafe = true
```

in `config.toml` (there is no button for it), a plugin may have `"program": "name.exe"` in its metadata.
It is started as a normal program, can do everything you can do on the computer, and speaks the same
messages over its input and output: one JSON object per line, described in
[`protocol.rs`](../crates/hermes-plugins/src/protocol.rs). Leave this off unless you wrote the plugin or
read all of it.
