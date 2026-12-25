-- Prints what is written in the channels it reads, one line of JSON each. To keep it in a file:
--   hermes-bot run log >> channel.log
-- What it prints is not encrypted. Tell people before you do this.

bot.on_read(function(message)
	print(bot.json.encode {
		what = if message.edited then "edited" else "written",
		id = message.id,
		channel = message.channel,
		by = message.user.username,
		text = message.text,
		files = if #message.files > 0 then message.files else nil,
	})
end)

bot.on_deleted(function(message)
	print(bot.json.encode { what = "deleted", id = message.id, channel = message.channel })
end)
