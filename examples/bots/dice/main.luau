-- /roll 2d6 and /stats, with the results remembered.

local function throw(text)
	local count, sides = string.match(text, "^(%d*)d(%d+)$")
	if not sides then
		count, sides = "1", string.match(text, "^(%d+)$")
	end
	local n, s = tonumber(if count == "" then "1" else count), tonumber(sides)
	if not n or not s or n < 1 or n > 20 or s < 2 or s > 1000 then
		return nil
	end
	local rolls, sum = {}, 0
	for i = 1, n do
		rolls[i] = math.random(1, s)
		sum += rolls[i]
	end
	return rolls, sum
end

bot.command {
	name = "roll",
	description = "Rolls dice, like 20 or 2d6",
	options = {
		{ name = "dice", description = "20, d6, 3d8" },
	},
	run = function(call)
		local what = string.lower(call.options.dice or "6")
		local rolls, sum = throw(what)
		if not rolls then
			call.whisper("Write it like 20, d6 or 3d8, with up to 20 dice.")
			return
		end
		local key = "rolls:" .. call.user.id
		bot.storage.set(key, (bot.storage.get(key) or 0) + #rolls)
		if #rolls == 1 then
			return `{call.user.name} rolled **{sum}** ({what})`
		end
		return `{call.user.name} rolled {table.concat(rolls, " + ")} = **{sum}**`
	end,
}

bot.command {
	name = "stats",
	description = "How often you rolled, only for you",
	run = function(call)
		call.whisper(`Dice you rolled so far: {bot.storage.get("rolls:" .. call.user.id) or 0}`)
	end,
}
