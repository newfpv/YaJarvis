local phases = {
    ["dialog.listening"] = "listening",
    ["dialog.thinking"] = "thinking",
    ["dialog.speaking_start"] = "speaking",
    ["dialog.ended"] = "idle",
}

local phase

-- Route speaker controls to max_lighting before generic smart-home shortcuts.
local function display_command(text)
    local function has(part)
        return text:find(part, 1, true) ~= nil
    end
    local ring = has("кольц") and (has("колонк") or has("музык") or has("подсветк")
        or has("яркост") or has("перелив") or has("диалог") or has("режим")
        or has("пульсац") or has("комет") or has("ровно") or has("спокойнее"))
    local face = has("лиц") and (has("табло") or has("джарвис") or has("колонк") or has("танец"))
    if ring or face or (has("подсветк") and has("колонк")) or (has("стробоскоп") and has("кольц")) then
        return { passthrough = true }
    end
end

return {
    command = display_command,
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
            music_ring = settings.music_ring ~= false,
            music_pattern = settings.music_pattern or "Пульсация",
            music_color = settings.music_color or "Переливание",
            music_brightness = math.min(100, math.max(10, math.floor(tonumber(settings.music_brightness) or 65))),
            music_flash = settings.music_flash == true,
            music_dance = settings.music_dance ~= false,
        })
    end,
    on_event = function(event)
        local next = phases[event.type]
        if next and next ~= phase and type(event.ts) == "number" then
            phase = next
            jarvis.store.set("display", {
                phase = next,
                timestamp = event.ts,
                source = event.source,
                request = jarvis.random(1, 2000000000),
            })
        end
    end,
}
