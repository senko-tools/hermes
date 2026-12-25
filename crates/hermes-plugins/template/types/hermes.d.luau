-- Types of the plugin interface, for editors with Luau support (luau-lsp: "definition files").
-- Hermes does not run this file.

export type Draft = { text: string }
export type Selected = { text: string, author: string }
export type NewMessage = { chat: string, text: string, author: string, mine: boolean }
export type Answer = { status: number, ok: boolean, type: string, body: string }
export type Request = { method: string?, headers: { [string]: string }?, body: string? }
export type Part = any

declare hermes: {
	plugin: { id: string, version: string },

	settings: {
		-- The value of a setting from metadata.json.
		get: (key: string) -> any,
		on_change: (run: () -> ()) -> (),
	},

	-- Needs "storage". Texts, numbers, switches and tables of them; 1 MB in all.
	storage: {
		get: (key: string) -> any,
		set: (key: string, value: any) -> (),
	},

	-- Needs "notify".
	notify: (text: string) -> (),

	-- Needs "commands". What `run` gives back goes into the message box.
	commands: {
		add: (command: {
			name: string,
			description: string?,
			shortcut: string?, -- such as "Ctrl+Alt+R"
			run: (args: string, chat: string?) -> string?,
		}) -> (),
	},

	-- Needs "composer.transform".
	composer: {
		on_send: (run: (draft: Draft) -> Draft | string | nil) -> (),
	},

	-- Needs "ui.menu"; `run` gets the message with "messages.selected".
	menu: {
		add: (entry: { label: string, run: (message: Selected?) -> () }) -> (),
	},

	messages: {
		-- Needs "messages.read". Only in the chats picked for the plugin.
		on_new: (run: (message: NewMessage) -> ()) -> (),
		-- Needs "messages.send". Only in the chats picked for the plugin.
		send: (chat: string, text: string) -> boolean,
	},

	-- Needs "clipboard.write". Only right after the plugin was used.
	clipboard: { set: (text: string) -> () },

	-- Needs "links.open". Only right after the plugin was used.
	open: (url: string) -> (),

	-- Needs "network". Only the websites in metadata.json, with https.
	fetch: (url: string, options: Request?) -> Answer,

	-- Needs "ui.panel".
	ui: {
		panel: (panel: { id: string, title: string, render: () -> Part }) -> (),
		update: (id: string) -> (),
		text: (part: { text: string, style: ("normal" | "title" | "muted" | "code")? }) -> Part,
		button: (part: { label: string, primary: boolean?, run: () -> () }) -> Part,
		switch: (part: { label: string, on: boolean, run: (on: boolean) -> () }) -> Part,
		input: (part: { value: string?, placeholder: string?, run: (value: string) -> () }) -> Part,
		progress: (part: { value: number }) -> Part,
		divider: () -> Part,
		row: (children: { Part }) -> Part,
		column: (children: { Part }) -> Part,
	},

	-- Texts in JSON and what they hold.
	json: { encode: (value: any) -> string, decode: (text: string) -> any },

	after: (seconds: number, run: () -> ()) -> (),
	every: (seconds: number, run: () -> ()) -> (),
}
