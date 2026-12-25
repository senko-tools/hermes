-- Greets people, and lets those who may moderate do it by command. Tick "Remove people",
-- "Ban people" and "Who joins and leaves" when you add it.

bot.command {
	name = "welcome-here",
	description = "Greets everyone new in this channel",
	needs = "manage_space",
	run = function(call)
		if not call.server then
			return "Use this in a server."
		end
		bot.storage.set(`welcome-{call.server}`, call.channel)
		call.whisper("New people are greeted here from now on.")
	end,
}

bot.on_event(function(event)
	local channel = bot.storage.get(`welcome-{event.server}`)
	if event.what == "joined" and channel then
		bot.post(channel, `Welcome, {event.user.mention}!`)
	end
end)

bot.command {
	name = "timeout",
	description = "Someone can only read for a while",
	options = {
		{ name = "who", kind = "user", required = true },
		{ name = "minutes", kind = "number", required = true },
	},
	needs = "kick_members",
	run = function(call)
		bot.timeout(call.server, call.options.who, call.options.minutes * 60)
		return `{call.options.who.name} can only read for {call.options.minutes} minutes.`
	end,
}

-- Asks first. The answer counts only from someone who may ban, whoever presses.
bot.command {
	name = "ban",
	description = "Bans someone",
	options = {
		{ name = "who", kind = "user", required = true },
		{ name = "why" },
	},
	needs = "ban_members",
	run = function(call)
		local who = call.options.who
		bot.storage.set(`why-{who.id}`, call.options.why)
		call.reply(`Ban {who.name} ({who.username})?`, {
			buttons = {
				{ id = `ban:{who.id}`, label = "Ban", style = "danger" },
				{ id = "keep", label = "Don't" },
			},
		})
	end,
}

bot.on_press("ban", function(press)
	if not press.can("ban_members") then
		return "Only someone who may ban people can press this."
	end
	bot.ban(press.server, press.value, { reason = bot.storage.get(`why-{press.value}`) })
	press.message.edit(`Banned, as {press.user.name} said.`)
end)

bot.on_press("keep", function(press)
	if not press.can("ban_members") then
		return "Only someone who may ban people can press this."
	end
	press.message.edit("Nobody was banned.")
end)

bot.on_mention(function(message)
	return "Type / to see what I can do."
end)
