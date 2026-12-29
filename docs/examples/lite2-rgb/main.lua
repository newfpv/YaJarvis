-- plugin.json: kind="lua", permissions=["led.rgb", "spectrum", "timers"].
return {
  init = function()
    if not jarvis.led then return end  -- older core or missing permission
    local owns, checked, timer = false, false, nil
    timer = jarvis.timers.every(100, function()
      if not checked then
        local caps = jarvis.led.capabilities()
        if not caps.ready then return end  -- host is still starting up
        if not caps.supported then jarvis.timers.cancel(timer); return end
        checked = true
      end
      local sound = jarvis.music.spectrum()
      if not sound.available or not sound.playing then
        if owns then jarvis.led.release(); owns = false end
        return
      end
      local level = math.floor(math.max(0, math.min(1, sound.bass)) * 160)
      -- Busy/rate-limited is normal. Drop this frame rather than retrying.
      if pcall(jarvis.led.set_rgb, {{level,0,0},{0,level,0},{0,0,level}}, 250) then
        owns = true
      end
    end)
  end
}
