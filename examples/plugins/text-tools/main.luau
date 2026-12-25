-- Parameters that only follow people around.
local tracking = { fbclid = true, gclid = true, igshid = true, mc_eid = true, si = true }

local function clean(link)
	local base, query, rest = link:match("^([^?#]+)%?([^#]*)(.*)$")
	if not base then
		return link
	end
	local kept = {}
	for part in query:gmatch("[^&]+") do
		local name = part:match("^[^=]+")
		if name and not tracking[name] and name:sub(1, 4) ~= "utm_" then
			table.insert(kept, part)
		end
	end
	return base .. (if #kept > 0 then "?" .. table.concat(kept, "&") else "") .. rest
end

hermes.composer.on_send(function(draft)
	if hermes.settings.get("clean") then
		draft.text = draft.text:gsub("https?://[^%s<>]+", clean)
	end
	return draft
end)

hermes.menu.add {
	label = "Count words",
	run = function(message)
		if not message then
			return
		end
		local count = 0
		for _ in message.text:gmatch("%S+") do
			count += 1
		end
		hermes.notify(`{count} words`)
	end,
}
