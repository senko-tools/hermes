local function ask(url)
	local answer = hermes.fetch(url)
	if not answer.ok then
		error(`Open-Meteo answered {answer.status}`, 0)
	end
	return hermes.json.decode(answer.body)
end

local function encoded(text)
	return (text:gsub("[^%w%-_%.~]", function(c)
		return string.format("%%%02X", c:byte())
	end))
end

hermes.commands.add {
	name = "weather",
	description = "The weather somewhere",
	run = function(args)
		local place = if args ~= "" then args else hermes.settings.get("place")
		if place == "" then
			error("type a place: /weather Helsinki", 0)
		end
		local found = ask(`https://geocoding-api.open-meteo.com/v1/search?count=1&name={encoded(place)}`)
		local at = found.results and found.results[1]
		if not at then
			error(`no place is called {place}`, 0)
		end
		local unit = hermes.settings.get("unit"):lower()
		local now = ask(
			`https://api.open-meteo.com/v1/forecast?latitude={at.latitude}&longitude={at.longitude}`
				.. `&current=temperature_2m,wind_speed_10m&temperature_unit={unit}`
		)
		return `{at.name}: {now.current.temperature_2m} {now.current_units.temperature_2m}, `
			.. `wind {now.current.wind_speed_10m} {now.current_units.wind_speed_10m}`
	end,
}
