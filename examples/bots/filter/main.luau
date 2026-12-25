-- Deletes messages with words you don't want. Tick "Write messages" and "Delete messages" when you
-- add it, and let it read the channels it is for: server settings, Bots, Reading.

local function words()
	return bot.storage.get("words") or {}
end

-- Only the words, in small letters, with one space around each.
local function plain(text)
	return " " .. string.gsub(string.lower(text), "[%p%s]+", " ") .. " "
end

local function found(text)
	local said = plain(text)
	for _, word in words() do
		if string.find(said, plain(word), 1, true) then
			return word
		end
	end
	return nil
end

bot.on_read(function(message)
	-- Whoever may delete messages may also say anything.
	if message.can("manage_messages") or not found(message.text) then
		return
	end
	message.delete()
	local note = message.reply(`{message.user.mention}, that word is not welcome here.`)
	bot.after(15, note.delete)
end)

bot.command {
	name = "filter-add",
	description = "Messages with this word are deleted",
	options = { { name = "word", required = true } },
	needs = "manage_messages",
	run = function(call)
		local all, word = words(), string.lower(call.options.word)
		if string.match(word, "^[%p%s]*$") then
			call.whisper("That has no letters in it.")
			return
		end
		if not table.find(all, word) then
			table.insert(all, word)
			bot.storage.set("words", all)
		end
		call.whisper(`Messages with "{word}" are deleted from now on, except from those who may delete messages.`)
	end,
}

bot.command {
	name = "filter-remove",
	description = "A word is fine again",
	options = { { name = "word", required = true } },
	needs = "manage_messages",
	run = function(call)
		local all, word = words(), string.lower(call.options.word)
		local at = table.find(all, word)
		if at then
			table.remove(all, at)
			bot.storage.set("words", all)
		end
		call.whisper(if at then `"{word}" is fine again.` else "That word was not in the list.")
	end,
}

bot.command {
	name = "filter-list",
	description = "The words that are not welcome",
	needs = "manage_messages",
	run = function(call)
		local all = words()
		call.whisper(if #all == 0 then "No words yet: /filter-add" else table.concat(all, ", "))
	end,
}
