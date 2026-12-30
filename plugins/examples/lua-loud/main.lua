-- on_event получает и другие типы событий: всегда смотрите на ev.type.
-- jarvis.say звучит и ночью, и в «Не беспокоить»; ночью громкость обычно ограничена, так что до максимума не дойдёт.
return {
  on_event = function(ev)
    if ev.type == 'speaker.volume' and ev.max then
      jarvis.say(jarvis.settings.phrase)
    end
  end,
}
