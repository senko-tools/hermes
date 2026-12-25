-- For editors: what `bot` offers. hermes-bot does not read this file.

-- `mention` in a message names them, and they are told.
export type User = { id: string, name: string, username: string, mention: string }

-- One of: a button (`id`, `label`), a link (`label`, `url`), a list (`id`, `label`, `choices`).
export type Button = {
	id: string?,
	label: string,
	style: ("normal" | "primary" | "danger")?,
	url: string?,
	choices: { string }?,
	run: ((press: Press) -> string?)?,
}

export type Extras = { buttons: { Button }? }

export type Message = {
	id: string,
	channel: string,
	edit: (text: string, extras: Extras?) -> (),
	delete: () -> (),
}

export type Call = {
	name: string,
	options: { [string]: any },
	user: User,
	channel: string,
	server: string?,
	private: boolean,
	can: (right: string) -> boolean,
	reply: (text: string, extras: Extras?) -> Message,
	whisper: (text: string) -> (),
}

export type Press = {
	id: string,
	value: string?,
	choice: string?,
	message: Message,
	user: User,
	channel: string,
	server: string?,
	can: (right: string) -> boolean,
	reply: (text: string, extras: Extras?) -> Message,
	whisper: (text: string) -> (),
}

export type Mention = {
	id: string,
	text: string,
	user: User,
	channel: string,
	server: string?,
	can: (right: string) -> boolean,
	reply: (text: string, extras: Extras?) -> Message,
	whisper: (text: string) -> (),
}

export type Event = {
	what: "joined" | "left" | "kicked" | "banned" | "unbanned" | "timed_out",
	server: string,
	user: User,
	by: User?,
	reason: string?,
	seconds: number?,
}

export type Channel = { id: string, name: string, reads: boolean, server: { id: string, name: string } }

export type Written = {
	id: string,
	text: string,
	user: User,
	channel: string,
	reply: (text: string, extras: Extras?) -> Message,
}

-- Something written in a channel the bot reads. `edited`: its text was changed just now.
export type Read = {
	id: string,
	text: string,
	edited: boolean,
	files: { { name: string, size: number } },
	answers: string?,
	user: User,
	channel: string,
	thread_of: string?,
	server: string,
	can: (right: string) -> boolean,
	reply: (text: string, extras: Extras?) -> Message,
	delete: () -> (),
}

export type Deleted = { id: string, channel: string, server: string }

export type Option = {
	name: string,
	description: string?,
	kind: ("text" | "number" | "yes_no" | "choice" | "user")?,
	required: boolean?,
	choices: { string }?,
}

export type Command = {
	name: string,
	description: string?,
	options: { Option }?,
	needs: string?,
	run: (call: Call) -> string?,
}

export type Answer = { status: number, content_type: string?, body: string }

declare bot: {
	id: string,
	command: (command: Command) -> (),
	on_message: (run: (message: Written) -> string?) -> (),
	on_mention: (run: (message: Mention) -> string?) -> (),
	on_event: (run: (event: Event) -> ()) -> (),
	on_read: (run: (message: Read) -> string?) -> (),
	on_deleted: (run: (message: Deleted) -> ()) -> (),
	on_press: (id: string, run: (press: Press) -> string?) -> (),
	channels: () -> { Channel },
	post: (channel: string | Channel, text: string, extras: Extras?) -> Message,
	message: (channel: string | Channel, id: string) -> Message,
	kick: (server: string, user: string | User) -> (),
	timeout: (server: string, user: string | User, seconds: number) -> (),
	ban: (
		server: string,
		user: string | User,
		options: { reason: string?, hours: number?, delete_hours: number? }?
	) -> (),
	unban: (server: string, user: string | User) -> (),
	storage: {
		get: (key: string) -> any,
		set: (key: string, value: any) -> (),
	},
	json: {
		encode: (value: any) -> string,
		decode: (text: string) -> any,
	},
	fetch: (
		url: string,
		options: { method: string?, headers: { [string]: string }?, body: string? }?
	) -> Answer,
	after: (seconds: number, run: () -> ()) -> (),
	every: (seconds: number, run: () -> ()) -> (),
}
