-- Makes `hermes`, what a plugin sees of the app, and `dispatch`, which runs what a plugin
-- registered. Everything goes through `emit`, one message to Hermes, which checks it again.
local emit, start, after, json = ...

local commands, menus, panels, actions = {}, {}, {}, {}
local on_send, on_message, on_settings = {}, {}, {}
local settings, storage = start.settings, start.storage
local request = 0

local function text(value, what)
	if type(value) ~= "string" then
		error(`{what} is a text`, 3)
	end
	return value
end

local function callable(value, what)
	if type(value) ~= "function" then
		error(`{what} is a function`, 3)
	end
	return value
end

-- Asks Hermes for something and waits for the answer; other work goes on meanwhile.
local function ask(message)
	request += 1
	message.request = request
	emit(message)
	local err, data = coroutine.yield(request)
	if err then
		error(err, 3)
	end
	return data
end

-- What a panel shows, with functions replaced by names Hermes can call back.
local function drawn(panel, node, path)
	if type(node) == "string" then
		return { kind = "text", text = node }
	end
	if type(node) ~= "table" then
		error("a panel is made of texts and hermes.ui parts", 0)
	end
	local out = {}
	for key, value in node do
		if key == "run" then
			out.id = path
			actions[panel][path] = callable(value, "run")
		elseif key == "children" then
			if #value > 0 then
				out.children = {}
				for n, child in value do
					out.children[n] = drawn(panel, child, `{path}.{n}`)
				end
			end
		else
			out[key] = value
		end
	end
	return out
end

local function draw(id)
	local panel = panels[id]
	if not panel then
		error(`there is no panel {id}`, 0)
	end
	actions[id] = {}
	local content = panel.render()
	emit({ t = "panel", id = id, title = panel.title, content = if content then drawn(id, content, "p") else nil })
end

local function part(kind)
	return function(props)
		local node = table.clone(props or {})
		node.kind = kind
		return node
	end
end

local function group(kind)
	return function(children)
		return { kind = kind, children = children or {} }
	end
end

local hermes = {
	plugin = { id = start.id, version = start.version },
	settings = {
		get = function(key)
			return settings[key]
		end,
		on_change = function(run)
			table.insert(on_settings, callable(run, "on_change"))
		end,
	},
	storage = {
		get = function(key)
			return storage[text(key, "the key")]
		end,
		set = function(key, value)
			storage[text(key, "the key")] = value
			emit({ t = "store", data = storage })
		end,
	},
	notify = function(message)
		emit({ t = "notify", text = text(message, "a notice") })
	end,
	commands = {
		add = function(command)
			local name = text(command.name, "name")
			commands[name] = callable(command.run, "run")
			emit({
				t = "command",
				name = name,
				description = command.description,
				shortcut = command.shortcut,
			})
		end,
	},
	composer = {
		on_send = function(run)
			table.insert(on_send, callable(run, "on_send"))
			emit({ t = "on_send" })
		end,
	},
	menu = {
		add = function(entry)
			local label = text(entry.label, "label")
			menus[label] = callable(entry.run, "run")
			emit({ t = "menu_entry", id = label, label = label })
		end,
	},
	messages = {
		on_new = function(run)
			table.insert(on_message, callable(run, "on_new"))
			emit({ t = "on_message" })
		end,
		send = function(chat, message)
			return ask({ t = "send", chat = text(chat, "the chat"), text = text(message, "a message") })
		end,
	},
	clipboard = {
		set = function(value)
			emit({ t = "clipboard", text = text(value, "what goes on the clipboard") })
		end,
	},
	json = json,
	open = function(url)
		emit({ t = "open", url = text(url, "a link") })
	end,
	fetch = function(url, options)
		options = options or {}
		return ask({
			t = "fetch",
			url = text(url, "a link"),
			method = options.method,
			headers = options.headers,
			body = options.body,
		})
	end,
	ui = {
		panel = function(panel)
			local id = text(panel.id, "id")
			panels[id] = { title = panel.title or id, render = callable(panel.render, "render") }
			draw(id)
		end,
		update = draw,
		text = part("text"),
		button = part("button"),
		switch = part("switch"),
		input = part("input"),
		progress = part("progress"),
		divider = part("divider"),
		row = group("row"),
		column = group("column"),
	},
	after = function(seconds, run)
		after(seconds, callable(run, "after"), false)
	end,
	every = function(seconds, run)
		after(seconds, callable(run, "every"), true)
	end,
}
for _, part in hermes do
	if type(part) == "table" then
		table.freeze(part)
	end
end
table.freeze(hermes)

local function dispatch(what, data)
	if what == "command" then
		return commands[data.name](data.args, data.chat)
	elseif what == "send" then
		local draft = { text = data.text }
		for _, run in on_send do
			local changed = run(draft)
			if type(changed) == "string" then
				draft = { text = changed }
			elseif type(changed) == "table" then
				draft = changed
			end
		end
		return { text = draft.text }
	elseif what == "menu" then
		return menus[data.id](data.message)
	elseif what == "message" then
		for _, run in on_message do
			run(data)
		end
	elseif what == "action" then
		local run = actions[data.panel] and actions[data.panel][data.id]
		if run then
			run(data.value)
			draw(data.panel)
		end
	elseif what == "settings" then
		settings = data
		for _, run in on_settings do
			run()
		end
		for id in panels do
			draw(id)
		end
	end
	return nil
end

return hermes, dispatch
