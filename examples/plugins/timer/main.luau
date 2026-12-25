local minutes = hermes.storage.get("minutes") or 25
local left, total = 0, 0

local function start(for_minutes)
	minutes = math.clamp(for_minutes, 1, 600)
	hermes.storage.set("minutes", minutes)
	total = minutes * 60
	left = total
end

hermes.ui.panel {
	id = "timer",
	title = "Timer",
	render = function()
		local ui = hermes.ui
		if left > 0 then
			return ui.column {
				ui.text { text = string.format("%d:%02d", left // 60, left % 60), style = "title" },
				ui.progress { value = 1 - left / total },
				ui.button { label = "Stop", run = function()
					left = 0
				end },
			}
		end
		return ui.column {
			ui.text { text = "Minutes, then Enter:", style = "muted" },
			ui.input { value = tostring(minutes), run = function(value)
				start(tonumber(value) or minutes)
			end },
			ui.row {
				ui.button { label = "5", run = function() start(5) end },
				ui.button { label = "25", primary = true, run = function() start(25) end },
				ui.button { label = "50", run = function() start(50) end },
			},
		}
	end,
}

hermes.every(1, function()
	if left > 0 then
		left -= 1
		if left == 0 then
			hermes.notify("time is up")
		end
		hermes.ui.update("timer")
	end
end)

hermes.commands.add {
	name = "timer",
	description = "Start a timer of some minutes",
	shortcut = "Ctrl+Alt+T",
	run = function(args)
		start(tonumber(args) or minutes)
		hermes.notify(`{minutes} minutes from now`)
		hermes.ui.update("timer")
	end,
}
