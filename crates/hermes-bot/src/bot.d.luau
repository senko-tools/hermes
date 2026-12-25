-- For editors: what `bot` offers. hermes-bot does not read this file.

export type User = { id: string, name: string, username: string }

export type Message = {
	id: string,
	edit: (text: string) -> (),
	delete: () -> (),
}

export type Call = {
	name: string,
	options: { [string]: any },
	user: User,
	channel: string,
	private: boolean,
	reply: (text: string) -> Message,
	whisper: (text: string) -> (),
}

export type Written = {
	id: string,
	text: string,
	user: User,
	channel: string,
	reply: (text: string) -> Message,
}

export type Option = {
	name: string,
	description: string?,
	kind: ("text" | "number" | "yes_no" | "choice")?,
	required: boolean?,
	choices: { string }?,
}

export type Command = {
	name: string,
	description: string?,
	options: { Option }?,
	run: (call: Call) -> string?,
}

export type Answer = { status: number, content_type: string?, body: string }

declare bot: {
	id: string,
	command: (command: Command) -> (),
	on_message: (run: (message: Written) -> string?) -> (),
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
