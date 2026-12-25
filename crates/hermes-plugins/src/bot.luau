-- Makes `bot`, what a bot's script sees, and `dispatch`, which runs what it registered.
-- Everything goes through `emit` to hermes-bot, which has the key and does the talking.
local emit, start, after, json = ...

local commands, on_message = {}, {}
local storage = start.storage
local request = 0

local function text(value, what)
	if type(value) == "number" then
		return tostring(value)
	end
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

local function wait(message)
	request += 1
	message.request = request
	emit(message)
	local err, data = coroutine.yield(request)
	if err then
		error(err, 3)
	end
	return data
end

local function ask(what, data)
	return wait({ t = "bot", what = what, data = data })
end

-- A message the bot wrote, to change or take back later.
local function posted(at, id)
	return table.freeze({
		id = id,
		edit = function(value)
			ask("edit", { at = at, message = id, text = text(value, "a message") })
		end,
		delete = function()
			ask("delete", { at = at, message = id })
		end,
	})
end

-- What a script gets of a command or a direct message, with ways to answer it.
local function answerable(data)
	local at = data.at
	data.at = nil
	data.reply = function(value)
		return posted(at, ask("post", { at = at, text = text(value, "a message") }).id)
	end
	data.whisper = function(value)
		ask("whisper", { at = at, text = text(value, "a message") })
	end
	return data
end

local function answered(data, value)
	if type(value) == "string" or type(value) == "number" then
		data.reply(value)
	end
end

local bot = {
	id = start.id,
	command = function(command)
		local name = text(command.name, "name")
		commands[name] = callable(command.run, "run")
		emit({
			t = "bot",
			what = "command",
			data = { name = name, description = command.description, options = command.options },
		})
	end,
	on_message = function(run)
		table.insert(on_message, callable(run, "on_message"))
	end,
	storage = table.freeze({
		get = function(key)
			return storage[text(key, "the key")]
		end,
		set = function(key, value)
			storage[text(key, "the key")] = value
			emit({ t = "store", data = storage })
		end,
	}),
	json = table.freeze(json),
	fetch = function(url, options)
		options = options or {}
		return wait({
			t = "fetch",
			url = text(url, "a link"),
			method = options.method,
			headers = options.headers,
			body = options.body,
		})
	end,
	after = function(seconds, run)
		after(seconds, callable(run, "after"), false)
	end,
	every = function(seconds, run)
		after(seconds, callable(run, "every"), true)
	end,
}
table.freeze(bot)

local function dispatch(what, data)
	if what == "command" then
		local call = answerable(data)
		answered(call, commands[data.name](call))
	elseif what == "message" then
		for _, run in on_message do
			answered(data, run(if data.reply then data else answerable(data)))
		end
	end
	return nil
end

return bot, dispatch
