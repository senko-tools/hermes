-- /remind 20m tea is ready. What is still to come is kept when the bot stops.

local UNITS = { s = 1, m = 60, h = 3600, d = 86400 }
local LONGEST = 30 * 86400

local function seconds(text)
	local total, rest = 0, text
	while rest ~= "" do
		local n, unit, after = string.match(rest, "^(%d+)([smhd])(.*)$")
		if not n then
			return nil
		end
		total += tonumber(n) * UNITS[unit]
		rest = after
	end
	return total
end

local function waiting()
	return bot.storage.get("waiting") or {}
end

local SNOOZE = { { id = "snooze", label = "In 10 minutes again" } }

local function remember(channel, text, wait)
	local list = waiting()
	table.insert(list, { channel = channel, text = text, at = os.time() + wait })
	bot.storage.set("waiting", list)
end

bot.command {
	name = "remind",
	description = "Reminds you here after a while",
	options = {
		{ name = "in", description = "20m, 1h30m, 2d", required = true },
		{ name = "what", description = "What to be reminded of", required = true },
	},
	run = function(call)
		local wait = seconds(string.lower(call.options["in"]))
		if not wait or wait < 1 or wait > LONGEST then
			call.whisper("Write the time like 20m, 1h30m or 2d, up to 30 days.")
			return
		end
		local text = `{call.user.mention} {call.options.what}`
		if call.private then
			-- A bot can't start writing to someone by itself, so this one is not kept.
			bot.after(wait, function()
				call.reply(text)
			end)
		else
			remember(call.channel, text, wait)
		end
		call.whisper(`I'll remind you in {call.options["in"]}.`)
	end,
}

bot.on_press("snooze", function(press)
	remember(press.channel, `{press.user.mention} once more, as you asked`, 600)
	return "In 10 minutes again."
end)

bot.every(1, function()
	local due, later = {}, {}
	for _, one in waiting() do
		table.insert(if one.at <= os.time() then due else later, one)
	end
	if #due == 0 then
		return
	end
	-- Kept first, so that nothing is said twice.
	bot.storage.set("waiting", later)
	for _, one in due do
		local ok, why = pcall(bot.post, one.channel, one.text, { buttons = SNOOZE })
		if not ok then
			print(`could not remind: {why}`)
		end
	end
end)
