local phases = {
    ["dialog.listening"] = "listening",
    ["dialog.thinking"] = "thinking",
    ["dialog.speaking_start"] = "speaking",
    ["dialog.ended"] = "idle",
}

local phase

return {
    init = function()
        jarvis.status("Табло и индикация диалога")
    end,
    configure = function(settings)
        local screen = settings.screen
        if screen == nil then screen = settings.auto_display end
        local brightness = math.min(100, math.max(10, math.floor(tonumber(settings.brightness) or 100)))
        jarvis.store.set("lighting", {
            screen = screen ~= false,
            ring = settings.ring ~= false,
            brightness = brightness,
            skin = settings.skin or "classic",
        })
    end,
    on_event = function(event)
        local next = phases[event.type]
        if next and next ~= phase and type(event.ts) == "number" then
            phase = next
            jarvis.store.set("display", {
                phase = next,
                timestamp = event.ts,
                request = jarvis.random(1, 2000000000),
            })
        end
    end,
}
