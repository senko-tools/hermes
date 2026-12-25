-- /remind 20m tea is ready. Reminders are forgotten when the bot is stopped.

local UNITS = { s = 1, m = 60, h = 3600 }
local LONGEST = 12 * 3600

local function seconds(text)
	local total, rest = 0, text
	while rest ~= "" do
		local n, unit, after = string.match(rest, "^(%d+)([smh])(.*)$")
		if not n then
			return nil
		end
		total += tonumber(n) * UNITS[unit]
		rest = after
	end
	return total
end

bot.command {
	name = "remind",
	description = "Reminds you here after a while",
	options = {
		{ name = "in", description = "20m, 1h30m", required = true },
		{ name = "what", description = "What to be reminded of", required = true },
	},
	run = function(call)
		local wait = seconds(string.lower(call.options["in"]))
		if not wait or wait < 1 or wait > LONGEST then
			call.whisper("Write the time like 20m or 1h30m, up to 12 hours.")
			return
		end
		bot.after(wait, function()
			call.reply(`{call.user.name}: {call.options.what}`)
		end)
		call.whisper(`I'll remind you in {call.options["in"]}.`)
	end,
}
