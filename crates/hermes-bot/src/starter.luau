-- A bot for Hermes. Start it with `hermes-bot run` in this folder.
-- What it can do is in docs/bots.md.

bot.command {
	name = "hello",
	description = "Says hello",
	options = {
		{ name = "who", description = "Whom to greet" },
	},
	run = function(call)
		return `Hello, {call.options.who or call.user.name}!`
	end,
}

-- Only whoever asks sees this one.
bot.command {
	name = "secret",
	description = "Tells you something nobody else sees",
	run = function(call)
		call.whisper("Psst: nobody else in this channel can read this.")
	end,
}

-- What people write to the bot in a direct message.
bot.on_message(function(message)
	return `You said: {message.text}`
end)
