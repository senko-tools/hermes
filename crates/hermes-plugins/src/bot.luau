-- Makes `bot`, what a bot's script sees, and `dispatch`, which runs what it registered.
-- Everything goes through `emit` to hermes-bot, which has the key and does the talking.
local emit, start, after, json = ...

local commands, presses = {}, {}
local heard = { message = {}, mention = {}, event = {}, read = {}, deleted = {} }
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

-- Someone's or something's ID, also from a table that has one.
local function id_of(value, what)
	return text(if type(value) == "table" then value.id else value, what)
end

-- What is under a message, without the functions: those stay here.
local function controls(options)
	local out = {}
	for _, one in (options and options.buttons) or {} do
		local kind = if one.url then "link" elseif one.choices then "choice" else "button"
		if one.run then
			presses[text(one.id, "a button's id")] = callable(one.run, "run")
		end
		table.insert(out, {
			kind = kind,
			id = one.id,
			label = one.label,
			style = one.style,
			url = one.url,
			choices = one.choices,
		})
	end
	return out
end

-- `where`: a table with `at`, something people asked, or `channel`.
local function send(what, where, value, options, message)
	return ask(what, {
		at = where.at,
		channel = where.channel,
		message = message,
		text = text(value, "a message"),
		buttons = controls(options),
	})
end

-- A message the bot wrote, to change or take back later.
local function posted(where, id)
	return table.freeze({
		id = id,
		channel = where.channel,
		edit = function(value, options)
			send("edit", where, value, options, id)
		end,
		delete = function()
			ask("delete", { at = where.at, channel = where.channel, message = id })
		end,
	})
end

-- What a script gets of a command or a direct message, with ways to answer it.
local function answerable(data)
	local at = data.at
	local where = { at = at, channel = data.channel }
	data.at = nil
	data.reply = function(value, options)
		return posted(where, send("post", where, value, options).id)
	end
	data.whisper = function(value)
		ask("whisper", { at = at, text = text(value, "a message") })
	end
	if data.may then
		data.can = function(right)
			return table.find(data.may, text(right, "a right")) ~= nil
		end
	end
	if data.message then
		data.message = posted(where, data.message)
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
			data = { name = name, description = command.description, options = command.options, needs = command.needs },
		})
	end,
	on_message = function(run)
		table.insert(heard.message, callable(run, "on_message"))
	end,
	on_mention = function(run)
		table.insert(heard.mention, callable(run, "on_mention"))
	end,
	on_read = function(run)
		table.insert(heard.read, callable(run, "on_read"))
	end,
	on_deleted = function(run)
		table.insert(heard.deleted, callable(run, "on_deleted"))
	end,
	on_event = function(run)
		table.insert(heard.event, callable(run, "on_event"))
	end,
	on_press = function(id, run)
		presses[text(id, "a button's id")] = callable(run, "on_press")
	end,
	channels = function()
		return ask("channels")
	end,
	post = function(channel, value, options)
		local made = send("post", { channel = id_of(channel, "a channel") }, value, options)
		return posted({ channel = made.channel }, made.id)
	end,
	message = function(channel, id)
		return posted({ channel = id_of(channel, "a channel") }, text(id, "a message's id"))
	end,
	kick = function(server, user)
		ask("kick", { server = id_of(server, "a server"), user = id_of(user, "a user") })
	end,
	timeout = function(server, user, seconds)
		ask("timeout", {
			server = id_of(server, "a server"),
			user = id_of(user, "a user"),
			seconds = seconds,
		})
	end,
	ban = function(server, user, options)
		options = options or {}
		ask("ban", {
			server = id_of(server, "a server"),
			user = id_of(user, "a user"),
			reason = options.reason,
			hours = options.hours,
			delete_hours = options.delete_hours,
		})
	end,
	unban = function(server, user)
		ask("unban", { server = id_of(server, "a server"), user = id_of(user, "a user") })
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
	elseif what == "press" then
		local press = answerable(data)
		-- "vote:12" is the button "vote" with the value "12".
		local name, value = string.match(press.id, "^([^:]*):(.*)$")
		press.value = value
		local run = presses[press.id] or presses[name]
		if not run then
			error(`nothing is there for the button "{press.id}": use bot.on_press`)
		end
		local said = run(press)
		if type(said) == "string" or type(said) == "number" then
			press.whisper(said)
		end
	elseif heard[what] then
		local answers = what ~= "event" and what ~= "deleted"
		if answers then
			answerable(data)
		end
		if what == "read" then
			-- Everyone there would see it.
			data.whisper = nil
			data.delete = function()
				ask("delete", { channel = data.channel, message = data.id })
			end
		end
		for _, run in heard[what] do
			local said = run(data)
			if answers then
				answered(data, said)
			end
		end
	end
	return nil
end

return bot, dispatch
