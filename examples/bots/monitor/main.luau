-- /status says which of your services answer. Name them here, and in bot.json, which decides what
-- the bot may reach.

local SERVICES = {
	{ name = "Website", url = "https://example.com/" },
	{ name = "Media server", url = "http://192.168.1.10:8096/" },
}

bot.command {
	name = "status",
	description = "Which services are up",
	run = function(call)
		local message = call.reply("Looking…")
		local lines = {}
		for _, service in SERVICES do
			local ok, answer = pcall(bot.fetch, service.url)
			local state = if not ok
				then "no answer"
				elseif answer.status < 500 then "up"
				else `error {answer.status}`
			table.insert(lines, `{service.name}: **{state}**`)
		end
		message.edit(table.concat(lines, "\n"))
	end,
}
