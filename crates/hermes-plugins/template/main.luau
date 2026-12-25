-- This runs once, when the plugin is turned on. Everything it can do is in `hermes`; what needs
-- a permission has to be listed in metadata.json. The guide: docs/plugins.md
--
-- Turn on Developer mode (Settings, Diagnostics): saving a file then starts the plugin again,
-- and what `print` says shows under the plugin's details.

-- "/roll 20" puts the result into the message box.
hermes.commands.add {
	name = "roll",
	description = "Roll a die",
	run = function(args)
		local sides = tonumber(args) or 6
		return `rolled {math.random(1, math.max(1, sides // 1))} of {sides}`
	end,
}

-- Every message passes here before it is sent.
hermes.composer.on_send(function(draft)
	local short, long = hermes.settings.get("short"), hermes.settings.get("long")
	if short == "" then
		return draft
	end
	-- %w+ is one word, so "brb" inside another word stays.
	draft.text = draft.text:gsub("%w+", function(word)
		return if word == short then long else word
	end)
	return draft
end)

print("my-plugin is on")
