-- Яндекс Музыка: официальный лёгкий Lua-плагин для воспроизведения без Алисы.
-- Сетевые запросы и декодирование MP3 выполняются ядром через jarvis.fetch / jarvis.md5 / jarvis.audio.

local API_BASE = "https://api.music.yandex.net"
local CLIENT_HEADER = "YandexMusicAndroid/24023621"
local DOWNLOAD_SALT = "XGRlBW9FXlekgbPrRHuSiA"
local AUTH_URL = "https://oauth.yandex.ru/authorize?response_type=token&client_id=23cabbbdc6cd418abb4b39c32c41195d"

local function arr(t)
  if type(t) ~= "table" or #t == 0 then
    return jarvis.json.decode("[]")
  end
  return t
end

local function trim(s)
  return tostring(s or ""):match("^%s*(.-)%s*$")
end

local function norm(s)
  return jarvis.norm(tostring(s or ""))
end

local function utf8_char_len(s)
  local n = utf8.len(s)
  if n then return n end
  return #s
end

local function utf8_slice(s, first, last)
  local len = utf8.len(s)
  if not len then
    return s:sub(first, last)
  end
  if first < 1 then first = 1 end
  if not last or last > len then last = len end
  if first > last then return "" end
  local b_start = utf8.offset(s, first)
  if not b_start then return "" end
  local b_end = utf8.offset(s, last + 1)
  if b_end then
    return s:sub(b_start, b_end - 1)
  end
  return s:sub(b_start)
end

local RU_CASE_SUFFIXES = {
  "ой", "ей", "ом", "ем", "ам", "ям", "ов", "ев",
  "а", "я", "е", "и", "у", "ю", "о", "ы", "ь", "й",
}

local RU_POSSESSIVE_SUFFIXES = {
  "иной", "ины", "ину", "ина", "ин",
}

local function strip_suffix_list(word, suffixes)
  local wlen = utf8_char_len(word)
  if wlen < 3 then return word end
  local min_stem = wlen <= 4 and 2 or 3
  for _, suf in ipairs(suffixes) do
    local slen = utf8_char_len(suf)
    if wlen - slen >= min_stem and word:sub(-#suf) == suf then
      return utf8_slice(word, 1, wlen - slen)
    end
  end
  return word
end

local function ru_stem(word)
  return strip_suffix_list(word, RU_CASE_SUFFIXES)
end

local function ru_word_matches(q_word, c_word)
  if q_word == "" or c_word == "" then return false end
  if q_word == c_word then return true end
  local cs = ru_stem(c_word)
  local qs = ru_stem(q_word)
  if utf8_char_len(qs) >= 2 and qs == cs then
    return true
  end
  return false
end

local function ru_word_possessive_matches(q_word, c_word)
  if q_word == "" or c_word == "" then return false end
  local qp = strip_suffix_list(q_word, RU_POSSESSIVE_SUFFIXES)
  if qp ~= q_word and utf8_char_len(qp) >= 2 then
    if qp == ru_stem(c_word) then return true end
  end
  return false
end

local function split_words(s)
  local out = {}
  for w in s:gmatch("%S+") do
    out[#out + 1] = w
  end
  return out
end

local function ru_name_matches(query_norm, cand_norm, allow_possessive)
  local q = trim(query_norm)
  local c = trim(cand_norm)
  if q == "" or c == "" then return false end
  if q == c then return true end
  local qw = split_words(q)
  local cw = split_words(c)
  if #qw ~= #cw then return false end
  for i = 1, #qw do
    if ru_word_matches(qw[i], cw[i]) then
      -- ok
    elseif allow_possessive and #qw == 1 and ru_word_possessive_matches(qw[i], cw[i]) then
      -- ok
    else
      return false
    end
  end
  return true
end

local function parse_aliases(raw)
  local out = {}
  local seen = {}
  local function push(item)
    local s = trim(item)
    local k = norm(s)
    if s ~= "" and k ~= "" and not seen[k] then
      seen[k] = true
      out[#out + 1] = s
    end
  end
  if type(raw) == "table" then
    for _, v in ipairs(raw) do push(v) end
  elseif type(raw) == "string" then
    for part in raw:gmatch("[^,;\n]+") do
      push(part)
    end
  end
  return out
end

local function extract_token(raw)
  local s = trim(raw)
  if s == "" then return "" end
  local after = s:match("access_token=([^&#%s]+)")
  if after and after ~= "" then
    return trim(after)
  end
  for _, prefix in ipairs({ "^OAuth%s+", "^oauth%s+", "^Bearer%s+", "^bearer%s+" }) do
    local stripped = s:match(prefix .. "(.+)$")
    if stripped then
      return trim(stripped)
    end
  end
  return s
end

local function cover_url(raw)
  local s = trim(raw)
  if s == "" then return "" end
  local sized = s:gsub("%%%%", "400x400")
  if sized:match("^https?://") then
    return sized
  end
  return "https://" .. sized:gsub("^/+", "")
end

local function value_id_str(v)
  if type(v) == "string" then
    local head = v:match("^([^:]+)") or v
    return trim(head)
  elseif type(v) == "number" then
    return tostring(math.floor(v))
  end
  return ""
end

local function parse_track(v)
  if type(v) ~= "table" then return nil end
  local inner = type(v.track) == "table" and v.track or v
  local id = value_id_str(inner.id or inner.ID)
  if id == "" then return nil end
  if inner.available == false then return nil end
  local base_title = trim(inner.title or inner.Title)
  if base_title == "" then return nil end
  local version = trim(inner.version)
  local title = version ~= "" and (base_title .. " (" .. version .. ")") or base_title
  local authors = {}
  if type(inner.artists) == "table" then
    for _, a in ipairs(inner.artists) do
      if type(a) == "table" then
        local an = trim(a.name)
        if an ~= "" then authors[#authors + 1] = an end
      end
    end
  end
  local author = #authors > 0 and table.concat(authors, ", ") or trim(inner.Author or inner.author)
  local first_album = type(inner.albums) == "table" and inner.albums[1] or nil
  local album = type(first_album) == "table" and trim(first_album.title) or trim(inner.Album or inner.album)
  local album_id = type(first_album) == "table" and value_id_str(first_album.id) or ""
  local art_raw = trim(inner.coverUri)
  if art_raw == "" then art_raw = trim(inner.ogImage) end
  if art_raw == "" and type(first_album) == "table" then art_raw = trim(first_album.coverUri) end
  if art_raw == "" then art_raw = trim(inner.Art or inner.art) end
  local art = cover_url(art_raw)
  local dur_ms = tonumber(inner.durationMs)
  local duration = dur_ms and math.floor(dur_ms / 1000) or math.floor(tonumber(inner.Duration or inner.duration) or 0)
  local url = album_id ~= "" and ("https://music.yandex.ru/album/" .. album_id .. "/track/" .. id)
    or ("https://music.yandex.ru/track/" .. id)
  return {
    ID = id,
    AlbumID = album_id,
    Title = title,
    Author = author,
    Album = album,
    Art = art,
    Url = url,
    Duration = duration,
  }
end

local function empty_track()
  return {
    ID = "",
    Title = "",
    Author = "",
    Album = "",
    Art = "",
    Url = "",
    Duration = 0,
  }
end

local function shuffle_list(list)
  local n = #list
  for i = n, 2, -1 do
    local j = jarvis.random(1, i)
    list[i], list[j] = list[j], list[i]
  end
end

local cfg = {
  token = "",
  high_quality = true,
  account = nil,
  -- «Настроить волну» как в приложении: характер, настроение, язык
  wave_diversity = "default",
  wave_mood = "all",
  wave_language = "any",
}

local state = {
  phase = "idle", -- idle | loading | buffering | playing | paused
  track = empty_track(),
  pos = 0,
  dur = 0,
  queue = {},
  related = {},
  prev_stack = {},
  history = {},
  liked_ids = {},
  radio = true,
  is_repeat = false,
  repeat_all = false,
  playlist = false,
  played = {},
  wave_fill_at = 0,
  similar_seen = {},
  similar_requests = 0,
  wave_batches = {},
  wave_mode = false,
  wave_batch_id = "",
  -- сессия «Моей волны» нового API (/rotor/session); пусто — старый /rotor/station
  wave_session = "",
  wave_played = {},
  liked_cache = nil,
  -- очередь, в которую по мере загрузки добавляется остаток «Мне нравится»
  liked_follow = nil,
  audio_gen = 0,
  consecutive_errors = 0,
  error = "",
  accounts = {},
  default_account_id = "",
  playback_account_id = "",
}

local function find_account_by_id(id)
  local target = trim(id)
  if target == "" then return nil, nil end
  for i, acc in ipairs(state.accounts) do
    if acc.id == target then return acc, i end
  end
  return nil, nil
end

local function find_account_by_token(tok)
  local t = trim(tok)
  if t == "" then return nil, nil end
  for i, acc in ipairs(state.accounts) do
    if acc.token == t then return acc, i end
  end
  return nil, nil
end

local function default_account()
  local acc = find_account_by_id(state.default_account_id)
  if acc then return acc end
  return state.accounts[1]
end

local function current_playback_account()
  local acc = find_account_by_id(state.playback_account_id)
  if acc then return acc end
  return default_account()
end

local function account_display_label(acc)
  if not acc then return "" end
  if trim(acc.label) ~= "" then return trim(acc.label) end
  if trim(acc.display_name) ~= "" then return trim(acc.display_name) end
  if trim(acc.login) ~= "" then return trim(acc.login) end
  if (tonumber(acc.uid) or 0) > 0 then return "UID " .. tostring(math.floor(tonumber(acc.uid))) end
  return "Аккаунт"
end

local function account_public(acc)
  local is_active_now = state.phase ~= "idle"
  return {
    id = acc.id,
    label = trim(acc.label),
    aliases = arr(acc.aliases),
    voiceprint_id = trim(acc.voiceprint_id),
    uid = tonumber(acc.uid) or 0,
    login = trim(acc.login),
    display_name = trim(acc.display_name),
    has_plus = acc.has_plus == true,
    verified = acc.verified == true,
    active = (acc.id == state.default_account_id),
    playing = (acc.id == state.playback_account_id and is_active_now),
  }
end

local function accounts_public_list()
  local out = {}
  for _, acc in ipairs(state.accounts) do
    out[#out + 1] = account_public(acc)
  end
  return out
end

local function refresh_status_badge()
  local count = #state.accounts
  if count == 0 then
    jarvis.status("Нужен OAuth-токен")
    return
  end
  local def = default_account()
  if count == 1 and def then
    local who = (trim(def.display_name) ~= "" and def.display_name ~= def.login)
      and (def.display_name .. " (" .. def.login .. ")")
      or (trim(def.label) ~= "" and def.label
        or (trim(def.login) ~= "" and def.login
          or ((tonumber(def.uid) or 0) > 0 and ("UID " .. tostring(math.floor(tonumber(def.uid)))) or "")))
    if who == "" then
      jarvis.status("")
    elseif def.verified then
      jarvis.status(who .. (def.has_plus and " · Плюс" or " · без Плюса"))
    else
      jarvis.status(who)
    end
    return
  end
  local label = account_display_label(def)
  jarvis.status(label .. " · " .. tostring(count) .. " акк.")
end

local function save_accounts()
  if not jarvis.store then return end
  pcall(jarvis.store.set, "accounts", arr(state.accounts))
  pcall(jarvis.store.set, "active_account_id", state.default_account_id)
end

local function reset_account_caches()
  state.wave_session = ""
  state.wave_batch_id = ""
  state.wave_batches = {}
  state.wave_played = {}
  state.liked_ids = {}
  state.liked_cache = nil
  state.liked_follow = nil
  state.related = {}
  state.queue = {}
  state.played = {}
  state.similar_seen = {}
  state.similar_requests = 0
  state.playlist = false
  state.repeat_all = false
  cfg.account = nil
end

local function normalize_account_entry(raw)
  if type(raw) ~= "table" then return nil end
  local tok = extract_token(raw.token)
  if tok == "" then return nil end
  local id = trim(raw.id)
  if id == "" then
    id = "acc_" .. jarvis.md5(tok):sub(1, 8)
  end
  return {
    id = id,
    token = tok,
    label = trim(raw.label),
    aliases = parse_aliases(raw.aliases),
    voiceprint_id = trim(raw.voiceprint_id),
    uid = tonumber(raw.uid) or 0,
    login = trim(raw.login),
    display_name = trim(raw.display_name),
    has_plus = raw.has_plus == true,
    verified = raw.verified == true,
  }
end

local function load_accounts()
  state.accounts = {}
  state.default_account_id = ""
  state.playback_account_id = ""
  if not jarvis.store then return end
  local ok_list, saved_list = pcall(jarvis.store.get, "accounts")
  if ok_list and type(saved_list) == "table" then
    local seen_ids = {}
    for _, item in ipairs(saved_list) do
      local acc = normalize_account_entry(item)
      if acc and not seen_ids[acc.id] then
        seen_ids[acc.id] = true
        state.accounts[#state.accounts + 1] = acc
      end
    end
  end
  local ok_active, active_id = pcall(jarvis.store.get, "active_account_id")
  if ok_active and type(active_id) == "string" and find_account_by_id(active_id) then
    state.default_account_id = trim(active_id)
  elseif state.accounts[1] then
    state.default_account_id = state.accounts[1].id
  end
  local def = default_account()
  if def then
    state.playback_account_id = def.id
    cfg.token = def.token
  else
    cfg.token = ""
  end
end

local function upsert_account(token_raw, opts)
  opts = type(opts) == "table" and opts or {}
  local tok = extract_token(token_raw)
  if tok == "" then
    error("Укажите OAuth-токен Яндекс Музыки")
  end
  local existing = find_account_by_token(tok)
  local acc
  if existing then
    acc = existing
    if opts.label ~= nil and trim(opts.label) ~= "" then
      acc.label = trim(opts.label)
    end
    if opts.aliases ~= nil then
      acc.aliases = parse_aliases(opts.aliases)
    end
    if opts.voiceprint_id ~= nil then
      acc.voiceprint_id = trim(opts.voiceprint_id)
    end
  else
    local id = "acc_" .. jarvis.md5(tok):sub(1, 8)
    while find_account_by_id(id) do
      id = id .. tostring(jarvis.random(0, 9))
    end
    acc = {
      id = id,
      token = tok,
      label = trim(opts.label),
      aliases = parse_aliases(opts.aliases),
      voiceprint_id = trim(opts.voiceprint_id),
      uid = 0,
      login = "",
      display_name = "",
      has_plus = false,
      verified = false,
    }
    state.accounts[#state.accounts + 1] = acc
  end
  if acc.voiceprint_id ~= "" then
    for _, other in ipairs(state.accounts) do
      if other.id ~= acc.id and other.voiceprint_id == acc.voiceprint_id then
        other.voiceprint_id = ""
      end
    end
  end
  local should_select = (state.default_account_id == "") or (opts.select ~= false)
  if should_select then
    state.default_account_id = acc.id
    if state.phase == "idle" or state.playback_account_id == "" then
      state.playback_account_id = acc.id
      reset_account_caches()
    end
    cfg.token = acc.token
    cfg.account = nil
  end
  save_accounts()
  refresh_status_badge()
  return acc
end

local function activate_playback_account(acc)
  if not acc then return nil end
  if state.playback_account_id ~= acc.id then
    state.playback_account_id = acc.id
    reset_account_caches()
  end
  cfg.token = acc.token
  return acc
end

local function available_account_names()
  local names = {}
  for _, acc in ipairs(state.accounts) do
    names[#names + 1] = "«" .. account_display_label(acc) .. "»"
  end
  return table.concat(names, ", ")
end

local function account_candidates(acc)
  local list = {}
  local function add(v)
    local n = norm(v)
    if n ~= "" then list[#list + 1] = n end
  end
  add(acc.label)
  add(acc.display_name)
  add(acc.login)
  if type(acc.aliases) == "table" then
    for _, a in ipairs(acc.aliases) do add(a) end
  end
  return list
end

local function find_account_by_query(query)
  local q = trim(query)
  if q == "" then
    return nil, "Не указан аккаунт."
  end
  if #state.accounts == 0 then
    return nil, "Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»."
  end
  local q_lower = q:lower()
  for _, acc in ipairs(state.accounts) do
    if acc.id:lower() == q_lower
      or (trim(acc.login) ~= "" and acc.login:lower() == q_lower)
      or ((tonumber(acc.uid) or 0) > 0 and tostring(math.floor(tonumber(acc.uid))) == q)
    then
      return acc, nil
    end
  end
  local nq = norm(q)
  local exact = {}
  for _, acc in ipairs(state.accounts) do
    for _, cand in ipairs(account_candidates(acc)) do
      if cand == nq then
        exact[#exact + 1] = acc
        break
      end
    end
  end
  if #exact == 1 then return exact[1], nil end
  if #exact > 1 then
    local names = {}
    for _, a in ipairs(exact) do names[#names + 1] = "«" .. account_display_label(a) .. "»" end
    return nil, "Найдено несколько аккаунтов: " .. table.concat(names, ", ") .. ". Уточните имя."
  end
  local stemmed = {}
  for _, acc in ipairs(state.accounts) do
    for _, cand in ipairs(account_candidates(acc)) do
      if ru_name_matches(nq, cand, false) then
        stemmed[#stemmed + 1] = acc
        break
      end
    end
  end
  if #stemmed == 1 then return stemmed[1], nil end
  if #stemmed > 1 then
    local names = {}
    for _, a in ipairs(stemmed) do names[#names + 1] = "«" .. account_display_label(a) .. "»" end
    return nil, "Найдено несколько аккаунтов: " .. table.concat(names, ", ") .. ". Уточните имя."
  end
  local poss = {}
  for _, acc in ipairs(state.accounts) do
    for _, cand in ipairs(account_candidates(acc)) do
      if ru_name_matches(nq, cand, true) then
        poss[#poss + 1] = acc
        break
      end
    end
  end
  if #poss == 1 then return poss[1], nil end
  if #poss > 1 then
    local names = {}
    for _, a in ipairs(poss) do names[#names + 1] = "«" .. account_display_label(a) .. "»" end
    return nil, "Найдено несколько аккаунтов: " .. table.concat(names, ", ") .. ". Уточните имя."
  end
  return nil, "Аккаунт «" .. q .. "» не найден. Доступны: " .. available_account_names() .. "."
end

local function match_configured_account_silent(phrase)
  local nq = norm(phrase)
  if nq == "" or #state.accounts == 0 then return nil end
  local acc, err = find_account_by_query(phrase)
  if acc and not err then return acc end
  return nil
end

local function find_account_by_speaker(speaker)
  if type(speaker) ~= "table" or speaker.confident ~= true then
    return nil
  end
  local sp_id = trim(speaker.id)
  if sp_id ~= "" then
    for _, acc in ipairs(state.accounts) do
      if trim(acc.voiceprint_id) == sp_id then
        return acc
      end
    end
  end
  local sp_name = norm(speaker.name)
  if sp_name ~= "" then
    local hits = {}
    for _, acc in ipairs(state.accounts) do
      if trim(acc.voiceprint_id) == "" then
        for _, cand in ipairs(account_candidates(acc)) do
          if ru_name_matches(sp_name, cand, false) then
            hits[#hits + 1] = acc
            break
          end
        end
      end
    end
    if #hits == 1 then return hits[1] end
  end
  return nil
end

local function extract_account_from_query(raw_q)
  local q = trim(raw_q)
  if q == "" or #state.accounts == 0 then
    return q, nil
  end
  local explicit_patterns = {
    "^(.-)%s+для%s+аккаунта%s+(.+)$",
    "^(.-)%s+для%s+(.+)$",
    "^(.-)%s+аккаунта%s+(.+)$",
    "^(.-)%s+аккаунт%s+(.+)$",
    "^(.-)%s+от%s+(.+)$",
    "^аккаунта%s+(%S+)%s+(.+)$",
    "^аккаунт%s+(%S+)%s+(.+)$",
  }
  local n = norm(q)
  for idx, pat in ipairs(explicit_patterns) do
    local a, b = n:match(pat)
    if a and b then
      local head, tail = a, b
      if idx >= 6 then
        head, tail = b, a
      end
      local acc_raw = trim(tail)
      for _, suf in ipairs({ " на яндекс музыке", " в яндекс музыке", " через яндекс музыку", " яндекс музыка", " яндекс музыку", " яндекс", " вперемешку", " перемешай" }) do
        if #acc_raw > #suf and acc_raw:sub(-#suf) == suf then
          acc_raw = trim(acc_raw:sub(1, #acc_raw - #suf))
        end
      end
      local matched = match_configured_account_silent(acc_raw)
      if matched then
        return trim(head), matched
      end
    end
  end
  local words = split_words(n)
  if #words >= 2 then
    local last = words[#words]
    local rest_last = table.concat(words, " ", 1, #words - 1)
    if rest_last:find("волн", 1, true)
      or rest_last:find("лайк", 1, true)
      or rest_last:find("любим", 1, true)
      or rest_last:find("нравит", 1, true)
      or rest_last:find("избран", 1, true)
      or rest_last:find("понравивш", 1, true)
      or rest_last:find("плейлист", 1, true)
    then
      local matched = match_configured_account_silent(last)
      if matched then
        return trim(rest_last), matched
      end
    end
    local first = words[1]
    local rest_first = table.concat(words, " ", 2, #words)
    if rest_first:find("волн", 1, true)
      or rest_first:find("лайк", 1, true)
      or rest_first:find("любим", 1, true)
      or rest_first:find("нравит", 1, true)
      or rest_first:find("избран", 1, true)
      or rest_first:find("понравивш", 1, true)
      or rest_first:find("плейлист", 1, true)
    then
      local matched = match_configured_account_silent(first)
      if matched then
        return trim(rest_first), matched
      end
    end
  end
  return q, nil
end

local function resolve_playback_account(args, query_for_fallback)
  args = type(args) == "table" and args or {}
  local explicit = trim(args.account)
  if explicit ~= "" then
    local acc, err = find_account_by_query(explicit)
    if not acc then error(err) end
    return acc, trim(query_for_fallback)
  end
  if query_for_fallback and trim(query_for_fallback) ~= "" then
    local cleaned, matched = extract_account_from_query(query_for_fallback)
    if matched then
      return matched, cleaned
    end
  end
  if type(args.speaker) == "table" then
    local matched = find_account_by_speaker(args.speaker)
    if matched then
      return matched, trim(query_for_fallback)
    end
  end
  local def = default_account()
  if not def then
    error("Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»")
  end
  return def, trim(query_for_fallback)
end

local function load_history()
  if not jarvis.store then return end
  local ok, saved = pcall(jarvis.store.get, "history")
  if ok and type(saved) == "table" then
    local out = {}
    for _, t in ipairs(saved) do
      if type(t) == "table" and trim(t.ID) ~= "" and trim(t.Title) ~= "" then
        out[#out + 1] = {
          ID = trim(t.ID),
          Title = trim(t.Title),
          Author = trim(t.Author),
          Album = trim(t.Album),
          Art = trim(t.Art),
          Url = trim(t.Url),
          Duration = tonumber(t.Duration) or 0,
          Updated = tonumber(t.Updated) or 0,
        }
        if #out >= 40 then break end
      end
    end
    state.history = out
  end
end

local function save_history()
  if not jarvis.store then return end
  pcall(jarvis.store.set, "history", state.history)
end

local function record_history(track)
  if not track or trim(track.ID) == "" then return end
  local entry = {
    ID = trim(track.ID),
    Title = trim(track.Title),
    Author = trim(track.Author),
    Album = trim(track.Album),
    Art = trim(track.Art),
    Url = trim(track.Url),
    Duration = tonumber(track.Duration) or 0,
    Updated = jarvis.now(),
  }
  local next_hist = { entry }
  for _, old in ipairs(state.history) do
    if old.ID ~= entry.ID then
      next_hist[#next_hist + 1] = old
      if #next_hist >= 40 then break end
    end
  end
  state.history = next_hist
  save_history()
end

local function apply_settings(s)
  s = type(s) == "table" and s or {}
  local tok = extract_token(s.token)
  if tok ~= "" then
    local existing = find_account_by_token(tok)
    if not existing then
      upsert_account(tok, { select = true })
    elseif state.default_account_id == "" then
      state.default_account_id = existing.id
      if state.playback_account_id == "" then
        state.playback_account_id = existing.id
      end
      cfg.token = existing.token
      save_accounts()
    end
  end
  cfg.high_quality = trim(s.quality) ~= "normal"
  local function pick(v, allowed, default)
    v = trim(v)
    for _, a in ipairs(allowed) do
      if v == a then return v end
    end
    return default
  end
  cfg.wave_diversity = pick(s.wave_diversity, { "default", "favorite", "popular", "discover" }, "default")
  cfg.wave_mood = pick(s.wave_mood, { "all", "active", "fun", "calm", "sad" }, "all")
  cfg.wave_language = pick(s.wave_language, { "any", "russian", "not-russian" }, "any")
  refresh_status_badge()
end

local function is_playing()
  return state.phase == "playing" or state.phase == "buffering"
end

local function is_active()
  return state.phase ~= "idle"
end

local function remote_state()
  local active = is_active()
  local status_text
  if state.phase == "idle" then
    status_text = state.error ~= "" and state.error or "Сейчас ничего не играет"
  elseif state.phase == "loading" then
    status_text = "Загружаю Яндекс Музыку"
  elseif state.phase == "paused" then
    status_text = "На паузе «" .. state.track.Title .. "»"
  else
    status_text = "Играет «" .. state.track.Title .. "»"
  end
  return {
    playing = is_playing(),
    active = active,
    paused = state.phase == "paused",
    proposal = false,
    personal_search = false,
    ["repeat"] = state.is_repeat,
    cur = active and state.track or empty_track(),
    pos = active and (math.floor((state.pos or 0) * 10 + 0.5) / 10) or 0,
    status = status_text,
  }
end

local function build_snapshot()
  local active = is_active()
  local next_list = {}
  for _, t in ipairs(state.queue) do
    next_list[#next_list + 1] = t
    if #next_list >= 50 then break end
  end
  if #next_list < 50 and (state.radio or state.wave_mode) then
    for _, t in ipairs(state.related) do
      next_list[#next_list + 1] = t
      if #next_list >= 50 then break end
    end
  end
  local liked_list = {}
  for id, yes in pairs(state.liked_ids) do
    if yes then liked_list[#liked_list + 1] = id end
  end
  local hist = {}
  for i = 1, math.min(30, #state.history) do
    hist[i] = state.history[i]
  end
  local tr = active and state.track or empty_track()
  local dur = 0
  if active then
    dur = (state.dur and state.dur > 0) and state.dur or (tr.Duration or 0)
  end
  local active_acc = current_playback_account()
  return {
    source = "yandex-music",
    source_name = "Яндекс Музыка",
    playing = is_playing(),
    paused = state.phase == "paused",
    loading = state.phase == "loading" or state.phase == "buffering",
    track = tr,
    album = active and tr.Album or "",
    cover = active and tr.Art or "",
    link = active and tr.Url or "",
    pos = active and (state.pos or 0) or 0,
    dur = dur,
    next = arr(next_list),
    queue = #state.queue,
    wave = state.wave_mode,
    can_reorder = true,
    repeat_mode = state.is_repeat and "one" or state.repeat_all and "all" or "off",
    radio = state.radio,
    ["repeat"] = state.is_repeat,
    liked = active and tr.ID ~= "" and (state.liked_ids[tr.ID] == true) or false,
    can_like = true,
    liked_ids = arr(liked_list),
    history = arr(hist),
    error = state.error,
    account_id = active_acc and active_acc.id or "",
    account_name = active_acc and account_display_label(active_acc) or "",
    accounts = arr(accounts_public_list()),
  }
end

local function ok_reply(value)
  return { state = remote_state(), value = value }
end

local function auth_headers(tok)
  return {
    ["Authorization"] = "OAuth " .. tok,
    ["X-Yandex-Music-Client"] = CLIENT_HEADER,
    ["Accept-Language"] = "ru",
  }
end

local function api_request(method, path, body, extra_headers, custom_timeout_ms, acc_override)
  local acc = acc_override or current_playback_account()
  local tok = acc and acc.token or cfg.token
  if tok == "" then
    error("Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»")
  end
  local headers = auth_headers(tok)
  if type(extra_headers) == "table" then
    for k, v in pairs(extra_headers) do headers[k] = v end
  end
  local resp = jarvis.fetch(API_BASE .. path, {
    method = method,
    headers = headers,
    body = body,
    timeout_ms = custom_timeout_ms or 8000,
  })
  if resp.status == 401 or resp.status == 403 then
    error("Токен Яндекс Музыки отклонён (HTTP " .. tostring(resp.status) .. "). Обновите OAuth-токен.")
  elseif not resp.ok then
    error("Яндекс Музыка: HTTP " .. tostring(resp.status))
  end
  local ok_dec, data = pcall(jarvis.json.decode, resp.body or "")
  if not ok_dec or type(data) ~= "table" then
    error("Яндекс Музыка: неверный формат ответа JSON")
  end
  if data.error and data.error ~= false then
    local msg = type(data.error) == "table" and trim(data.error.message or data.error.name) or tostring(data.error)
    if msg ~= "" then error("Яндекс Музыка: " .. msg) end
  end
  return data.result ~= nil and data.result or data
end

local function account_status(acc_override, force)
  local acc = acc_override or current_playback_account()
  if not acc or acc.token == "" then
    error("Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»")
  end
  if not force and acc.verified and (tonumber(acc.uid) or 0) > 0 then
    return {
      uid = acc.uid,
      login = acc.login,
      display_name = acc.display_name,
      has_plus = acc.has_plus,
      account = acc,
    }
  end
  local r = api_request("GET", "/account/status", nil, nil, 7000, acc)
  local raw_acc = type(r.account) == "table" and r.account or {}
  local uid = tonumber(raw_acc.uid) or 0
  if uid <= 0 then
    error("Яндекс Музыка не вернула uid аккаунта")
  end
  local has_plus = false
  if type(r.plus) == "table" and r.plus.hasPlus == true then
    has_plus = true
  elseif type(r.subscription) == "table" and type(r.subscription.autoRenewable) == "table" and #r.subscription.autoRenewable > 0 then
    has_plus = true
  end
  local login = trim(raw_acc.login)
  local display_name = trim(raw_acc.displayName or raw_acc.fullName)
  local dup = nil
  for i, other in ipairs(state.accounts) do
    if other.id ~= acc.id and (tonumber(other.uid) or 0) == uid then
      dup = { idx = i, acc = other }
      break
    end
  end
  if dup then
    local target = dup.acc
    target.token = acc.token
    target.login = login
    target.display_name = display_name
    target.has_plus = has_plus
    target.verified = true
    if trim(target.label) == "" then
      target.label = trim(acc.label) ~= "" and trim(acc.label) or (display_name ~= "" and display_name or login)
    end
    if trim(acc.voiceprint_id) ~= "" then
      target.voiceprint_id = trim(acc.voiceprint_id)
    end
    if state.default_account_id == acc.id then state.default_account_id = target.id end
    if state.playback_account_id == acc.id then state.playback_account_id = target.id end
    for i, item in ipairs(state.accounts) do
      if item.id == acc.id then
        table.remove(state.accounts, i)
        break
      end
    end
    acc = target
  else
    acc.uid = uid
    acc.login = login
    acc.display_name = display_name
    acc.has_plus = has_plus
    acc.verified = true
    if trim(acc.label) == "" then
      acc.label = display_name ~= "" and display_name or login
    end
  end
  cfg.account = { token = acc.token, info = { uid = acc.uid, login = acc.login, display_name = acc.display_name, has_plus = acc.has_plus } }
  save_accounts()
  refresh_status_badge()
  return {
    uid = acc.uid,
    login = acc.login,
    display_name = acc.display_name,
    has_plus = acc.has_plus,
    account = acc,
  }
end

local function parse_tracks_array(arr_in)
  local out = {}
  if type(arr_in) ~= "table" then return out end
  for _, v in ipairs(arr_in) do
    local tr = parse_track(v)
    if tr then out[#out + 1] = tr end
  end
  return out
end

local function track_count_label(n)
  local count = math.floor(tonumber(n) or 0)
  if count <= 0 then return "" end
  local mod100 = count % 100
  local mod10 = count % 10
  local word = "треков"
  if mod100 < 11 or mod100 > 19 then
    if mod10 == 1 then word = "трек"
    elseif mod10 >= 2 and mod10 <= 4 then word = "трека" end
  end
  return tostring(count) .. " " .. word
end

local function parse_artists(artists)
  local authors = {}
  if type(artists) == "table" then
    for _, a in ipairs(artists) do
      if type(a) == "table" then
        local an = trim(a.name)
        if an ~= "" then authors[#authors + 1] = an end
      end
    end
  end
  return table.concat(authors, ", ")
end

local function editorial(v)
  local owner = type(v.owner) == "table" and v.owner or {}
  local login = trim(owner.login):lower()
  return value_id_str(owner.uid or v.uid) == "103372440" or login == "music-blog"
    or login == "yandex-music" or login == "yamusic"
    or (login == "" and norm(owner.name) == norm("Яндекс Музыка"))
end

local function parse_album_item(v)
  if type(v) ~= "table" then return nil end
  local id = value_id_str(v.id or v.ID)
  if id == "" then return nil end
  if v.available == false then return nil end
  local base_title = trim(v.title or v.Title)
  if base_title == "" then return nil end
  local version = trim(v.version)
  local title = version ~= "" and (base_title .. " (" .. version .. ")") or base_title
  local author = parse_artists(v.artists)
  if author == "" then author = trim(v.Author or v.author) end
  local art_raw = trim(v.coverUri)
  if art_raw == "" then art_raw = trim(v.ogImage) end
  local art = cover_url(art_raw)
  local year = tonumber(v.year)
  return {
    kind = "album",
    ID = id,
    Title = title,
    Author = editorial(v) and "Яндекс Музыка" or author,
    Count = track_count_label(v.trackCount),
    Year = (year and year > 0) and tostring(math.floor(year)) or "",
    Art = art,
    Thumb = art,
    Url = "https://music.yandex.ru/album/" .. id,
  }
end

local function playlist_cover(v)
  local cover = type(v.cover) == "table" and v.cover or {}
  local items = type(cover.itemsUri) == "table" and cover.itemsUri or {}
  local first = type(v.tracks) == "table" and v.tracks[1] or nil
  local track = type(first) == "table" and (first.track or first) or {}
  for _, raw in ipairs({ cover.uri or "", v.coverUri or "", v.ogImage or "",
      items[1] or "", cover.customCoverUri or "", type(v.cover) == "string" and v.cover or "",
      type(track) == "table" and track.coverUri or "" }) do
    if type(raw) == "string" and trim(raw) ~= "" then return cover_url(raw) end
  end
  return ""
end

local function parse_playlist_item(v)
  if type(v) ~= "table" then return nil end
  local owner = value_id_str(type(v.owner) == "table" and v.owner.uid or v.uid)
  local kind_str = value_id_str(v.kind)
  if owner == "" or kind_str == "" then return nil end
  local title = trim(v.title or v.Title)
  if title == "" then return nil end
  local author = type(v.owner) == "table" and trim(v.owner.name ~= "" and v.owner.name or v.owner.login) or ""
  local art = playlist_cover(v)
  local id = owner .. ":" .. kind_str
  return {
    kind = "playlist",
    ID = id,
    Title = title,
    Author = author,
    Count = track_count_label(v.trackCount),
    Art = art,
    Thumb = art,
    Url = "https://music.yandex.ru/users/" .. owner .. "/playlists/" .. kind_str,
  }
end

local function api_search(query, limit, kind)
  local q = trim(query)
  if q == "" then return {} end
  local search_type = trim(kind):lower()
  if search_type == "video" or search_type == "tracks" or search_type == "" then
    search_type = "track"
  elseif search_type ~= "album" and search_type ~= "playlist" and search_type ~= "all" then
    search_type = "track"
  end
  local path = "/search?type=" .. jarvis.urlencode(search_type) .. "&text=" .. jarvis.urlencode(q) .. "&page=0&nocorrect=false"
  local r = api_request("GET", path)
  local cap = limit or 20
  local out = {}
  local is_all = search_type == "all"
  local track_cap = is_all and 8 or cap
  local album_cap = is_all and 6 or cap
  local pl_cap = is_all and 6 or cap
  if search_type == "track" or is_all then
    local tracks = r.tracks and r.tracks.results or {}
    local added = 0
    for _, tr in ipairs(parse_tracks_array(tracks)) do
      tr.kind = "track"
      tr.Thumb = tr.Art
      out[#out + 1] = tr
      added = added + 1
      if added >= track_cap or #out >= cap then break end
    end
  end
  if search_type == "album" or is_all then
    local albums = r.albums and r.albums.results or {}
    if type(albums) == "table" then
      local added = 0
      for _, raw in ipairs(albums) do
        local item = parse_album_item(raw)
        if item then
          out[#out + 1] = item
          added = added + 1
          if added >= album_cap or #out >= cap then break end
        end
      end
    end
  end
  if search_type == "playlist" or is_all then
    local pls = r.playlists and r.playlists.results or {}
    if type(pls) == "table" then
      -- Сохраняем исходную релевантность внутри каждой группы до применения лимита.
      local curated, other = {}, {}
      for _, raw in ipairs(pls) do
        local item = parse_playlist_item(raw)
        if item then
          local dest = editorial(raw) and curated or other
          dest[#dest + 1] = item
        end
      end
      local added = 0
      for _, group in ipairs({ curated, other }) do
        for _, item in ipairs(group) do
          if added >= pl_cap or #out >= cap then break end
          out[#out + 1] = item
          added = added + 1
        end
      end
    end
  end
  return out
end

-- «Моя волна». Как приложение Яндекс Музыки: сессия /rotor/session/new (seeds user:onyourwave и
-- настройки волны), следующие треки — по очереди уже сыгранных, обратная связь — события
-- radioStarted / trackStarted / trackFinished / skip / like / dislike. Без события старта и без
-- обратной связи Яндекс отдаёт в основном лайкнутые треки. Нет сессии — старый /rotor/station.
local WAVE_STATION = "user:onyourwave"

local function wave_key(track_id, album_id)
  track_id = trim(track_id)
  album_id = trim(album_id)
  if album_id == "" and state.track and state.track.ID == track_id then
    album_id = trim(state.track.AlbumID)
  end
  if album_id ~= "" then return track_id .. ":" .. album_id end
  return track_id
end

-- Время в ISO 8601 (UTC) без os.date — его может не быть в песочнице.
local function iso_now()
  local ms = math.floor(jarvis.now())
  local secs = math.floor(ms / 1000)
  local days = math.floor(secs / 86400)
  local rem = secs - days * 86400
  local z = days + 719468
  local era = math.floor(z / 146097)
  local doe = z - era * 146097
  local yoe = math.floor((doe - math.floor(doe / 1460) + math.floor(doe / 36524) - math.floor(doe / 146096)) / 365)
  local y = yoe + era * 400
  local doy = doe - (365 * yoe + math.floor(yoe / 4) - math.floor(yoe / 100))
  local mp = math.floor((5 * doy + 2) / 153)
  local d = doy - math.floor((153 * mp + 2) / 5) + 1
  local m = mp < 10 and mp + 3 or mp - 9
  if m <= 2 then y = y + 1 end
  return string.format("%04d-%02d-%02dT%02d:%02d:%02d.%03dZ", y, m, d,
    math.floor(rem / 3600), math.floor(rem % 3600 / 60), rem % 60, ms % 1000)
end

local function wave_seeds()
  local seeds = { WAVE_STATION }
  if cfg.wave_diversity ~= "default" then seeds[#seeds + 1] = "settingDiversity:" .. cfg.wave_diversity end
  if cfg.wave_mood ~= "all" then seeds[#seeds + 1] = "settingMoodEnergy:" .. cfg.wave_mood end
  if cfg.wave_language ~= "any" then seeds[#seeds + 1] = "settingLanguage:" .. cfg.wave_language end
  return seeds
end

local JSON_HEADERS = { ["Content-Type"] = "application/json" }

-- Настройки волны для старого API (как «Настроить волну» в приложении).
local function apply_station_settings()
  local form = "moodEnergy=" .. jarvis.urlencode(cfg.wave_mood)
    .. "&diversity=" .. jarvis.urlencode(cfg.wave_diversity)
    .. "&language=" .. jarvis.urlencode(cfg.wave_language)
    .. "&type=rotor"
  pcall(api_request, "POST", "/rotor/station/" .. WAVE_STATION .. "/settings3", form,
    { ["Content-Type"] = "application/x-www-form-urlencoded" }, 4000)
end

local function station_tracks(last_key)
  local path = "/rotor/station/" .. WAVE_STATION .. "/tracks?settings2=true"
  if last_key and trim(last_key) ~= "" then
    path = path .. "&queue=" .. jarvis.urlencode(trim(last_key))
  end
  local r = api_request("GET", path)
  return trim(r.batchId), parse_tracks_array(r.sequence)
end

local function api_wave_feedback(batch_id, ev_type, track_id, total_played_s)
  if cfg.token == "" then return end
  local key = (track_id and trim(track_id) ~= "") and wave_key(track_id) or nil
  if state.wave_session ~= "" then
    local event = { type = ev_type, timestamp = iso_now() }
    if key then event.trackId = key end
    if total_played_s then event.totalPlayedSeconds = total_played_s end
    if ev_type == "radioStarted" then event.from = "radio-mobile-user-onyourwave-default" end
    pcall(api_request, "POST", "/rotor/session/" .. jarvis.urlencode(state.wave_session) .. "/feedback",
      jarvis.json.encode({ event = event, batchId = batch_id ~= "" and batch_id or nil }), JSON_HEADERS, 4000)
    return
  end
  if not batch_id or batch_id == "" then return end
  local payload = { type = ev_type, timestamp = tostring(math.floor(jarvis.now() / 1000)) }
  if key then payload.trackId = key end
  if total_played_s then payload.totalPlayedSeconds = total_played_s end
  if ev_type == "radioStarted" then payload.from = "user-onyourwave" end
  pcall(api_request, "POST",
    "/rotor/station/" .. WAVE_STATION .. "/feedback?batch-id=" .. jarvis.urlencode(batch_id),
    jarvis.json.encode(payload), JSON_HEADERS, 4000)
end

-- Начать волну: новая сессия, при ошибке — старая станция.
local function api_wave_start()
  state.wave_played = {}
  local ok, r = pcall(api_request, "POST", "/rotor/session/new", jarvis.json.encode({
    seeds = wave_seeds(),
    includeTracksInResponse = true,
    includeWaveModel = false,
    interactive = true,
  }), JSON_HEADERS)
  if ok and type(r) == "table" and trim(r.radioSessionId) ~= "" then
    local tracks = parse_tracks_array(r.sequence)
    if #tracks > 0 then
      state.wave_session = trim(r.radioSessionId)
      local bid = trim(r.batchId)
      api_wave_feedback(bid, "radioStarted", nil, nil)
      jarvis.log("Яндекс Музыка: Моя волна (сессия, " .. #tracks .. " треков)")
      return bid, tracks
    end
  end
  jarvis.log("Яндекс Музыка: сессия волны недоступна (" .. (ok and "пустой ответ" or tostring(r)) .. "), старый API станции")
  state.wave_session = ""
  apply_station_settings()
  local bid, tracks = station_tracks(nil)
  if #tracks == 0 then
    error("Яндекс Музыка: «Моя волна» не вернула треки")
  end
  api_wave_feedback(bid, "radioStarted", nil, nil)
  return bid, tracks
end

-- Следующая порция волны после трека `last_id`.
local function api_wave_tracks(last_track_id)
  local last_key = last_track_id and wave_key(last_track_id) or ""
  if last_key ~= "" then
    local played = state.wave_played
    if played[#played] ~= last_key then played[#played + 1] = last_key end
    while #played > 20 do table.remove(played, 1) end
  end
  if state.wave_session ~= "" then
    local ok, r = pcall(api_request, "POST", "/rotor/session/" .. jarvis.urlencode(state.wave_session) .. "/tracks",
      jarvis.json.encode({ queue = arr(state.wave_played) }), JSON_HEADERS)
    if ok and type(r) == "table" then
      local tracks = parse_tracks_array(r.sequence)
      if #tracks > 0 then return trim(r.batchId), tracks end
    end
    jarvis.log("Яндекс Музыка: сессия волны не отдала треки, перехожу на станцию")
    state.wave_session = ""
  end
  local bid, tracks = station_tracks(last_key)
  if #tracks == 0 then
    error("Яндекс Музыка: «Моя волна» не вернула треки")
  end
  return bid, tracks
end

local function api_similar(track_id)
  local id = trim(track_id)
  if id == "" then return {} end
  local ok, r = pcall(api_request, "GET", "/tracks/" .. jarvis.urlencode(id) .. "/similar", nil, nil, 2200)
  if not ok or type(r) ~= "table" then return {} end
  return parse_tracks_array(r.similarTracks)
end

-- id лайкнутых треков в порядке раздела «Мне нравится» (новые сверху).
local function api_liked_ids()
  local acc = account_status()
  local r = api_request("GET", "/users/" .. tostring(acc.uid) .. "/likes/tracks")
  local raw_likes = r.library and r.library.tracks or {}
  local ids = {}
  local id_set = {}
  for _, v in ipairs(raw_likes) do
    local id = value_id_str(type(v) == "table" and (v.id or v.ID) or v)
    if id ~= "" and not id_set[id] then
      id_set[id] = true
      ids[#ids + 1] = id
    end
  end
  state.liked_ids = id_set
  return ids
end

local LIKED_MAX = 3000
local LIKED_TTL_MS = 5 * 60 * 1000

local LIKED_BATCH = 100
-- Сколько частей грузить сразу, пока панель или голос ждут ответа.
local LIKED_FIRST = 5
local LIKED_WAIT_MS = 4000

-- Следующая часть списка. Не вышло — та же часть ещё раз, после третьей неудачи пропуск.
local function liked_step(load)
  local slice = {}
  local last = math.min(load.next + LIKED_BATCH - 1, load.count)
  for j = load.next, last do slice[#slice + 1] = load.ids[j] end
  local ok, res = pcall(api_request, "POST", "/tracks",
    "track-ids=" .. jarvis.urlencode(table.concat(slice, ",")),
    { ["Content-Type"] = "application/x-www-form-urlencoded" }, 12000)
  if not ok then
    load.tries = load.tries + 1
    load.error = res
    if load.tries < 3 then return {} end
    jarvis.log("«Мне нравится»: пропущены треки " .. load.next .. "–" .. last .. ": " .. tostring(res))
  end
  load.tries = 0
  load.next = last + 1
  local added = ok and parse_tracks_array(res) or {}
  for _, t in ipairs(added) do load.tracks[#load.tracks + 1] = t end
  if load.next > load.count then load.ids = nil end
  return added
end

-- Остаток большого списка грузится по таймеру: ядро прерывает вызов плагина через 20 секунд.
local function liked_rest(load)
  if not load.ids then return end
  jarvis.timers.after(load.tries > 0 and 1500 or 100, function()
    local follow = state.liked_follow
    if follow and follow.load ~= load then follow = nil end
    if state.liked_cache ~= load and not follow then return end
    local added = liked_step(load)
    if follow and is_active() then
      for _, t in ipairs(added) do
        local at = #state.queue + 1
        table.insert(state.queue, follow.shuffle and jarvis.random(1, at) or at, t)
      end
    end
    liked_rest(load)
  end)
end

-- Раздел «Мне нравится» (до 3000 треков); кеш на 5 минут, чтобы номер трека в панели совпадал
-- с порядком при воспроизведении. Большой список сначала приходит не весь: `ids` в ответе
-- остаётся, пока догружается остальное, а `tracks` растёт только с конца.
local function api_liked_tracks(refresh)
  local cache = state.liked_cache
  if cache and (cache.ids or not refresh) and jarvis.now() - cache.at < LIKED_TTL_MS then return cache end
  local from = jarvis.now()
  local ids = api_liked_ids()
  local load = { at = from, ids = ids, count = math.min(#ids, LIKED_MAX), next = 1, tries = 0, tracks = {} }
  if load.count == 0 then load.ids = nil end
  for _ = 1, LIKED_FIRST do
    if not load.ids or jarvis.now() - from > LIKED_WAIT_MS then break end
    liked_step(load)
  end
  if #load.tracks == 0 and load.error then error(load.error, 0) end
  state.liked_cache = load
  liked_rest(load)
  return load
end

local function api_like_track(track_id, liked)
  state.liked_cache = nil
  local acc = account_status()
  local op = liked and "add-multiple" or "remove"
  local form = "track-ids=" .. jarvis.urlencode(track_id)
  api_request(
    "POST",
    "/users/" .. tostring(acc.uid) .. "/likes/tracks/" .. op,
    form,
    { ["Content-Type"] = "application/x-www-form-urlencoded" }
  )
  state.liked_ids[track_id] = liked or nil
  if liked and state.wave_mode then
    api_wave_feedback(state.wave_batch_id, "like", track_id, nil)
  end
end

local function api_dislike_track(track_id, played_s)
  local acc = account_status()
  local form = "track-ids=" .. jarvis.urlencode(track_id)
  api_request(
    "POST",
    "/users/" .. tostring(acc.uid) .. "/dislikes/tracks/add-multiple",
    form,
    { ["Content-Type"] = "application/x-www-form-urlencoded" }
  )
  state.liked_ids[track_id] = nil
  if state.wave_mode then
    api_wave_feedback(state.wave_batch_id, "dislike", track_id, math.floor(played_s or 0))
  end
end

local function api_playlists()
  local acc = account_status()
  local out = {}
  local seen = {}
  local ok_list, list_res = pcall(api_request, "GET", "/users/" .. tostring(acc.uid) .. "/playlists/list")
  if ok_list and type(list_res) == "table" then
    for _, pl in ipairs(list_res) do
      if type(pl) == "table" then
        local owner = type(pl.owner) == "table" and tonumber(pl.owner.uid) or tonumber(pl.uid) or acc.uid
        local kind = tonumber(pl.kind)
        local title = trim(pl.title)
        local count = tonumber(pl.trackCount) or 0
        if kind and title ~= "" and count > 0 then
          local key = tostring(owner) .. ":" .. tostring(kind)
          if not seen[key] then
            seen[key] = #out + 1
            local art = playlist_cover(pl)
            out[#out + 1] = {
              Art = art, Thumb = art,
              ID = key,
              Title = title,
              Count = tostring(count),
              owner_uid = owner,
              kind = kind,
              track_count = count,
            }
          end
        end
      end
    end
  end
  local ok_feed, feed_res = pcall(api_request, "GET", "/feed")
  if ok_feed and type(feed_res) == "table" and type(feed_res.generatedPlaylists) == "table" then
    for _, item in ipairs(feed_res.generatedPlaylists) do
      local pl = type(item) == "table" and type(item.data) == "table" and item.data or nil
      if pl then
        local owner = type(pl.owner) == "table" and tonumber(pl.owner.uid) or tonumber(pl.uid) or acc.uid
        local kind = tonumber(pl.kind)
        local title = trim(pl.title)
        local count = tonumber(pl.trackCount) or 0
        if kind and title ~= "" then
          local key = tostring(owner) .. ":" .. tostring(kind)
          local art = playlist_cover(pl)
          if art == "" then art = playlist_cover(item) end
          local existing = out[seen[key]]
          if existing then
            if existing.Art == "" then existing.Art, existing.Thumb = art, art end
          else
            seen[key] = #out + 1
            out[#out + 1] = {
              Art = art, Thumb = art,
              ID = key,
              Title = title,
              Count = tostring(count),
              owner_uid = owner,
              kind = kind,
              track_count = count,
              Generated = true,
            }
          end
        end
      end
    end
  end
  return out
end

local function api_playlist_tracks(owner_uid, kind)
  local path = "/users/" .. jarvis.urlencode(tostring(owner_uid)) .. "/playlists/" .. jarvis.urlencode(tostring(kind))
  local r = api_request("GET", path)
  return parse_tracks_array(r.tracks), trim(r.title)
end

local function api_playlist_tracks_by_uuid(uuid)
  local path = "/playlist/" .. jarvis.urlencode(tostring(uuid))
  local r = api_request("GET", path)
  return parse_tracks_array(r.tracks), trim(r.title)
end

local function api_album_tracks(album_id)
  local path = "/albums/" .. jarvis.urlencode(tostring(album_id)) .. "/with-tracks"
  local r = api_request("GET", path)
  local out = {}
  if type(r.volumes) == "table" then
    for _, vol in ipairs(r.volumes) do
      if type(vol) == "table" then
        for _, v in ipairs(vol) do
          local tr = parse_track(v)
          if tr then out[#out + 1] = tr end
        end
      end
    end
  end
  return out, trim(r.title)
end

local function parse_artist_item(v)
  if type(v) ~= "table" then return nil end
  if type(v.artist) == "table" then v = v.artist end
  local id = value_id_str(v.id)
  local name = trim(v.name)
  if id == "" or name == "" then return nil end
  local art_raw = type(v.cover) == "table" and trim(v.cover.uri) or ""
  if art_raw == "" then art_raw = trim(v.ogImage) end
  local art = cover_url(art_raw)
  local n = type(v.counts) == "table" and tonumber(v.counts.tracks) or nil
  return {
    kind = "artist",
    ID = "artist:" .. id,
    Title = name,
    Count = track_count_label(n),
    Art = art,
    Thumb = art,
    Url = "https://music.yandex.ru/artist/" .. id,
  }
end

-- Альбомы и исполнители из «Коллекции» (лайкнутые).
local function api_liked_albums()
  local acc = account_status()
  local r = api_request("GET", "/users/" .. tostring(acc.uid) .. "/likes/albums?rich=true")
  local out = {}
  if type(r) == "table" then
    for _, v in ipairs(r) do
      local al = parse_album_item(type(v) == "table" and (v.album or v) or nil)
      if al then
        al.ID = "album:" .. al.ID
        out[#out + 1] = al
      end
    end
  end
  return out
end

local function api_liked_artists()
  local acc = account_status()
  local r = api_request("GET", "/users/" .. tostring(acc.uid) .. "/likes/artists?with-timestamps=false")
  local out = {}
  if type(r) == "table" then
    for _, v in ipairs(r) do
      local a = parse_artist_item(v)
      if a then out[#out + 1] = a end
    end
  end
  return out
end

local function api_artist_tracks(artist_id)
  local r = api_request("GET", "/artists/" .. jarvis.urlencode(tostring(artist_id)) .. "/tracks?page=0&page-size=100")
  local title = ""
  local b = api_request("GET", "/artists/" .. jarvis.urlencode(tostring(artist_id)) .. "/brief-info")
  if type(b) == "table" and type(b.artist) == "table" then title = trim(b.artist.name) end
  return parse_tracks_array(type(r) == "table" and r.tracks or nil), title
end

local function api_chart_tracks()
  local r = api_request("GET", "/landing3/chart")
  local list = {}
  local chart = type(r) == "table" and r.chart or nil
  if type(chart) == "table" and type(chart.tracks) == "table" then
    for _, v in ipairs(chart.tracks) do
      if type(v) == "table" then list[#list + 1] = v.track or v end
    end
  end
  return parse_tracks_array(list), "Чарт Яндекс Музыки"
end

-- объявлена ниже, но нужна уже здесь: без этого play_track_batch зовёт пустую глобальную
local begin_batch

local function play_track_batch(tracks, title_key, title_val, empty_err, shuffle, queue_only)
  if #tracks == 0 then
    error(empty_err)
  end
  if shuffle then shuffle_list(tracks) end
  if queue_only and is_active() then
    for _, t in ipairs(tracks) do state.queue[#state.queue + 1] = t end
    local res = { track = tracks[1], queued = true }
    if title_val ~= "" then res[title_key] = title_val end
    return res
  end
  local first = begin_batch(tracks, false, "", true)
  local res = { track = first }
  if title_val ~= "" then res[title_key] = title_val end
  return res
end

local function api_track_by_id(track_id)
  local form = "track-ids=" .. jarvis.urlencode(track_id)
  local r = api_request("POST", "/tracks", form, {
    ["Content-Type"] = "application/x-www-form-urlencoded",
  })
  local list = parse_tracks_array(r)
  if #list == 0 then
    error("Трек #" .. tostring(track_id) .. " не найден")
  end
  return list[1]
end

local function xml_tag(body, tag)
  return body:match("<" .. tag .. ">%s*(.-)%s*</" .. tag .. ">")
end

local function resolve_stream_url(track_id)
  local list = api_request("GET", "/tracks/" .. jarvis.urlencode(track_id) .. "/download-info")
  if type(list) ~= "table" then
    error("Нет ссылок на скачивание трека")
  end
  local max_br = cfg.high_quality and 320 or 192
  local best = nil
  local best_score = -1
  for _, item in ipairs(list) do
    if type(item) == "table" and trim(item.codec) == "mp3" and trim(item.downloadInfoUrl) ~= "" then
      local br = tonumber(item.bitrateInKbps) or 0
      local score = (br <= max_br) and (1000 + br) or br
      if score > best_score then
        best_score = score
        best = item
      end
    end
  end
  if not best then
    error("Яндекс Музыка не отдала MP3-поток для этого трека (нужна подписка Плюс или регион РФ)")
  end
  local dl_url = trim(best.downloadInfoUrl)
  if not dl_url:match("^https://") then
    error("Некорректный downloadInfoUrl")
  end
  local sep = dl_url:find("?", 1, true) and "&" or "?"
  local resp = jarvis.fetch(dl_url .. sep .. "format=json", {
    method = "GET",
    timeout_ms = 7000,
  })
  if not resp.ok then
    error("Ошибка download-info: HTTP " .. tostring(resp.status))
  end
  local body = trim(resp.body)
  local host, path, ts, s
  if body:sub(1, 1) == "{" then
    local ok, obj = pcall(jarvis.json.decode, body)
    if ok and type(obj) == "table" then
      host = trim(obj.host)
      path = trim(obj.path)
      ts = trim(obj.ts)
      s = trim(obj.s)
    end
  end
  if not host or host == "" then
    host = trim(xml_tag(body, "host"))
    path = trim(xml_tag(body, "path"))
    ts = trim(xml_tag(body, "ts"))
    s = trim(xml_tag(body, "s"))
  end
  if host == "" or path == "" or ts == "" or s == "" then
    error("Не удалось разобрать ссылку аудиопотока Яндекс Музыки")
  end
  local clean_path = path:gsub("^/+", "")
  local sign = jarvis.md5(DOWNLOAD_SALT .. clean_path .. s)
  return "https://" .. host .. "/get-mp3/" .. sign .. "/" .. ts .. "/" .. clean_path
end

local function push_prev(track)
  if not track or trim(track.ID) == "" then return end
  local last = state.prev_stack[#state.prev_stack]
  if not last or last.ID ~= track.ID then
    state.prev_stack[#state.prev_stack + 1] = track
    if #state.prev_stack > 30 then
      table.remove(state.prev_stack, 1)
    end
  end
end

local function stop_audio_only()
  if jarvis.audio then
    jarvis.audio.stop()
  end
  state.audio_gen = state.audio_gen + 1
end

local function start_track(track, start_sec)
  start_sec = tonumber(start_sec) or 0
  if start_sec < 0 then start_sec = 0 end
  if is_active() and state.track.ID ~= "" and state.track.ID ~= track.ID then
    push_prev(state.track)
  end
  state.track = track
  state.pos = start_sec
  state.dur = track.Duration or 0
  state.phase = "buffering"
  state.error = ""
  record_history(track)

  if state.radio and not state.playlist and not state.repeat_all and not state.wave_mode and start_sec < 0.5 then
    state.similar_requests = 0
    state.wave_fill_at = jarvis.now() + 1500
    if #state.related == 0 then
      state.similar_seen = { [track.ID] = true }
      for _, t in ipairs(api_similar(track.ID)) do
        if not state.similar_seen[t.ID] then
          state.similar_seen[t.ID] = true
          state.related[#state.related + 1] = t
          if #state.related >= 50 then break end
        end
      end
    end
  end

  local stream_url = resolve_stream_url(track.ID)
  local res = jarvis.audio.play(stream_url, {
    start_sec = start_sec,
    duration = track.Duration or 0,
  })
  state.audio_gen = tonumber(res and res.generation) or (state.audio_gen + 1)
  if state.wave_mode and start_sec < 0.5 then
    state.wave_batch_id = state.wave_batches[track.ID] or state.wave_batch_id
    state.wave_batches[track.ID] = nil
    -- всё сыгранное в волне уходит Яндексу в queue следующего запроса
    local key = wave_key(track.ID, track.AlbumID)
    local played = state.wave_played
    if played[#played] ~= key then played[#played + 1] = key end
    while #played > 20 do table.remove(played, 1) end
    api_wave_feedback(state.wave_batch_id, "trackStarted", track.ID, nil)
  end
  return track
end

begin_batch = function(tracks, wave_mode, batch_id, replace_queue)
  local first = table.remove(tracks, 1)
  if not first then error("Список треков пуст") end
  state.played = tracks.prefix or {}
  state.playlist = replace_queue
  state.liked_follow = nil
  if not replace_queue then state.repeat_all = false end
  state.wave_batches = {}
  state.wave_fill_at = jarvis.now() + 1500
  if replace_queue then
    state.related = {}
    state.queue = {}
    for _, t in ipairs(tracks) do
      state.queue[#state.queue + 1] = t
    end
  else
    -- Волна: старая очередь («Мне нравится», плейлист) больше не должна играть
    -- раньше треков волны, иначе после первого трека волны шли лайкнутые.
    state.queue = {}
    state.related = {}
    for _, t in ipairs(tracks) do
      if wave_mode then state.wave_batches[t.ID] = batch_id end
      state.related[#state.related + 1] = t
    end
  end
  state.wave_mode = wave_mode
  if not wave_mode then state.wave_session = "" end
  if batch_id then state.wave_batch_id = batch_id end
  state.consecutive_errors = 0
  return start_track(first, 0)
end

local function halt(pause)
  stop_audio_only()
  if pause and is_active() and state.track.ID ~= "" then
    state.phase = "paused"
  else
    state.phase = "idle"
    state.track = empty_track()
    state.pos = 0
    state.dur = 0
    state.wave_mode = false
  end
  if not pause then
    state.error = ""
  end
end

local function advance_next(skip_feedback)
  if state.wave_mode and skip_feedback and state.track.ID ~= "" then
    api_wave_feedback(state.wave_batch_id, "skip", state.track.ID, state.pos or 0)
  end
  if state.is_repeat and not skip_feedback and state.track.ID ~= "" then
    return start_track(state.track, 0)
  end
  if state.playlist or state.repeat_all then
    if state.track.ID ~= "" then state.played[#state.played + 1] = state.track end
    if #state.queue == 0 and state.repeat_all and #state.related == 0 then
      state.queue, state.played = state.played, {}
    end
  end
  if #state.queue > 0 then
    local nxt = table.remove(state.queue, 1)
    return start_track(nxt, 0)
  end
  if state.playlist then halt(false) return nil end
  if (state.radio or state.wave_mode) and #state.related > 0 then
    local nxt = table.remove(state.related, 1)
    return start_track(nxt, 0)
  end
  if (state.radio or state.wave_mode) and state.track.ID ~= "" then
    local prev_id = state.track.ID
    local bid, list = api_wave_tracks(prev_id)
    if bid ~= "" then state.wave_batch_id = bid end
    local filtered = {}
    for _, t in ipairs(list) do
      if t.ID ~= prev_id then filtered[#filtered + 1] = t end
    end
    if #filtered > 0 then
      local head = table.remove(filtered, 1)
      for _, t in ipairs(filtered) do
        state.related[#state.related + 1] = t
      end
      return start_track(head, 0)
    end
  end
  halt(false)
  return nil
end

local function is_wave_query(q)
  local n = norm(q)
  if n == "" then return true end
  if n:find("моя волна", 1, true) or n:find("мою волну", 1, true) then
    return true
  end
  for _, p in ipairs({
    "моя волна", "мою волну", "яндекс музыка", "яндекс музыку", "яндекс",
    "музыка", "музыку", "что нибудь", "посоветуй", "рекомендации",
    "что нибудь интересное из моих рекомендаций",
  }) do
    if n == p or n == ("включи " .. p) or n == ("поставь " .. p) or n == ("запусти " .. p) or n == ("подбери " .. p) then
      return true
    end
  end
  return false
end

local LIKED_QUERY_SET = {
  ["мне нравится"] = true,
  ["мое любимое"] = true,
  ["любимое"] = true,
  ["твое любимое"] = true,
  ["мои любимые"] = true,
  ["любимые"] = true,
  ["любимые треки"] = true,
  ["любимые песни"] = true,
  ["любимую музыку"] = true,
  ["мои любимые треки"] = true,
  ["мои любимые песни"] = true,
  ["мою любимую музыку"] = true,
  ["мои лайки"] = true,
  ["лайки"] = true,
  ["лайкнутые"] = true,
  ["лайкнутые треки"] = true,
  ["лайкнутые песни"] = true,
  ["понравившиеся"] = true,
  ["понравившиеся треки"] = true,
  ["понравившиеся песни"] = true,
  ["понравившуюся музыку"] = true,
  ["мои понравившиеся"] = true,
  ["избранное"] = true,
  ["мое избранное"] = true,
  ["избранные треки"] = true,
  ["избранные песни"] = true,
}

local function is_liked_query(q)
  local n = norm(q)
  if n == "" then return false end
  local changed = true
  while changed do
    changed = false
    for _, pref in ipairs({ "мой плейлист ", "плейлист ", "включи ", "поставь ", "запусти " }) do
      if n:sub(1, #pref) == pref then
        n = trim(n:sub(#pref + 1))
        changed = true
      end
    end
    for _, suf in ipairs({ " вперемешку", " перемешай", " на яндекс музыке", " в яндекс музыке", " яндекс музыка", " яндекс" }) do
      if #n > #suf and n:sub(-#suf) == suf then
        n = trim(n:sub(1, #n - #suf))
        changed = true
      end
    end
  end
  return LIKED_QUERY_SET[n] == true
end

local function start_wave()
  local bid, tracks = api_wave_start()
  state.is_repeat = false
  state.repeat_all = false
  local list_copy = {}
  for _, t in ipairs(tracks) do list_copy[#list_copy + 1] = t end
  return begin_batch(list_copy, true, bid, false)
end

local function play_liked(shuffle, queue_only, index)
  local load = api_liked_tracks()
  local all = load.tracks
  if #all == 0 then
    error("В разделе «Мне нравится» пока нет треков")
  end
  -- копия: очередь забирает треки из списка, а кеш должен остаться целым
  local tracks = {}
  local from = math.max(1, math.floor(tonumber(index) or 0) + 1)
  if from > #all then from = 1 end
  tracks.prefix = {}
  for k = 1, from - 1 do tracks.prefix[k] = all[k] end
  for k = from, #all do tracks[#tracks + 1] = all[k] end
  if shuffle then shuffle_list(tracks) end
  if queue_only and is_active() then
    for _, t in ipairs(tracks) do state.queue[#state.queue + 1] = t end
    state.liked_follow = load.ids and { load = load, shuffle = shuffle } or nil
    return { track = tracks[1], queued = true }
  end
  local first = begin_batch(tracks, false, "", true)
  state.liked_follow = load.ids and { load = load, shuffle = shuffle } or nil
  return { track = first, playlist = "Мне нравится" }
end

local function match_playlist(playlists, query)
  local nq = norm(query)
  if nq == "" then return playlists[1] end
  for _, pl in ipairs(playlists) do
    if norm(pl.Title) == nq then return pl end
  end
  for _, pl in ipairs(playlists) do
    local nt = norm(pl.Title)
    if nt:find(nq, 1, true) or nq:find(nt, 1, true) then return pl end
  end
  local best, best_hits = nil, 0
  for _, pl in ipairs(playlists) do
    local nt = norm(pl.Title)
    local hits = 0
    for w in nq:gmatch("%S+") do
      if nt:find(w, 1, true) then hits = hits + 1 end
    end
    if hits > best_hits then
      best_hits = hits
      best = pl
    end
  end
  return best
end

local function play_playlist(query, shuffle, queue_only)
  if is_liked_query(query) then
    return play_liked(shuffle, queue_only)
  end
  local pls = api_playlists()
  if #pls == 0 then
    error("Не найдено ни одного плейлиста Яндекс Музыки")
  end
  local pl = match_playlist(pls, query)
  if not pl then
    error("Плейлист «" .. tostring(query) .. "» не найден")
  end
  local tracks = api_playlist_tracks(pl.owner_uid, pl.kind)
  if #tracks == 0 then
    error("В плейлисте «" .. pl.Title .. "» нет доступных треков")
  end
  if shuffle then shuffle_list(tracks) end
  if queue_only and is_active() then
    for _, t in ipairs(tracks) do state.queue[#state.queue + 1] = t end
    return { track = tracks[1], playlist = pl.Title, queued = true }
  end
  local first = begin_batch(tracks, false, "", true)
  return { track = first, playlist = pl.Title }
end

local function parse_playlist_id(raw_id)
  local owner, kind = tostring(raw_id or ""):match("^(%d+):(%d+)$")
  if owner and kind then
    return tonumber(owner), tonumber(kind)
  end
  return nil, nil
end

-- Треки «коллекции» по id из медиатеки: album:<id>, artist:<id>, chart, owner:kind.
local function collection_tracks(id)
  id = trim(id)
  local album_id = id:match("^album:(.+)$")
  if album_id then return api_album_tracks(album_id) end
  local artist_id = id:match("^artist:(.+)$")
  if artist_id then return api_artist_tracks(artist_id) end
  if id == "chart" then return api_chart_tracks() end
  local owner, kind = parse_playlist_id(id)
  if not owner then return nil end
  return api_playlist_tracks(owner, kind)
end


-- Подгружаем по одной порции после старта звука. Передаём Яндексу очередь
-- отдельно от истории, не посылая события прослушивания для будущих треков.
local function fill_wave()
  if not state.wave_mode or state.playlist or state.repeat_all or state.wave_session == "" or
    #state.related + #state.queue >= 50 or jarvis.now() < state.wave_fill_at then return end
  state.wave_fill_at = jarvis.now() + 5000
  local keys, seen = {}, { [state.track.ID] = true }
  for _, key in ipairs(state.wave_played) do
    keys[#keys + 1] = key
    seen[key:match("^[^:]+")] = true
  end
  for _, list in ipairs({state.queue, state.related}) do
    for _, tr in ipairs(list) do
      seen[tr.ID] = true
      keys[#keys + 1] = wave_key(tr.ID, tr.AlbumID)
    end
  end
  local ok, r = pcall(api_request, "POST", "/rotor/session/" .. jarvis.urlencode(state.wave_session) .. "/tracks",
    jarvis.json.encode({ queue = arr(keys) }), JSON_HEADERS, 2000)
  local before = #state.related
  if ok and type(r) == "table" then
    for _, tr in ipairs(parse_tracks_array(r.sequence)) do
      if #state.related + #state.queue >= 50 then break end
      if not seen[tr.ID] then
        seen[tr.ID] = true
        state.wave_batches[tr.ID] = trim(r.batchId)
        state.related[#state.related + 1] = tr
      end
    end
  end
  if before == #state.related then state.wave_fill_at = jarvis.now() + 60000 end
end

-- Похожие треки от сервиса приходят небольшими порциями. Дополняем
-- только автоматическую очередь, не меняя порядок ручного списка.
local function fill_similar()
  if not state.radio or state.wave_mode or state.playlist or state.repeat_all or state.similar_requests >= 4
    or #state.related + #state.queue >= 50 or jarvis.now() < state.wave_fill_at then return end
  local seed = state.related[#state.related - state.similar_requests]
  if not seed then return end
  state.wave_fill_at = jarvis.now() + 5000
  state.similar_requests = state.similar_requests + 1
  local seen = state.similar_seen
  seen[state.track.ID] = true
  for _, tr in ipairs(state.queue) do seen[tr.ID] = true end
  for _, tr in ipairs(api_similar(seed.ID)) do
    if not seen[tr.ID] then
      seen[tr.ID] = true
      state.related[#state.related + 1] = tr
      if #state.related + #state.queue >= 50 then break end
    end
  end
end

local function on_tick()
  if not (state.phase == "playing" or state.phase == "buffering") then
    return
  end
  if not jarvis.audio then return end
  local ast = jarvis.audio.state()
  if type(ast) ~= "table" or tonumber(ast.generation) ~= state.audio_gen then
    return
  end
  if ast.playing then
    state.phase = "playing"
    state.pos = tonumber(ast.pos) or state.pos
    if (tonumber(ast.dur) or 0) > 0 then
      state.dur = tonumber(ast.dur)
    end
    state.consecutive_errors = 0
    if state.wave_mode then fill_wave() else fill_similar() end
  elseif ast.ended then
    local err = trim(ast.error)
    if err ~= "" then
      jarvis.log("Яндекс Музыка: " .. err)
      state.error = err
      state.consecutive_errors = (state.consecutive_errors or 0) + 1
      if state.consecutive_errors >= 3 then
        halt(false)
        state.error = err
        return
      end
      pcall(advance_next, false)
    else
      if state.wave_mode and state.track.ID ~= "" then
        api_wave_feedback(state.wave_batch_id, "trackFinished", state.track.ID, state.dur or 0)
      end
      state.consecutive_errors = 0
      pcall(advance_next, false)
    end
  end
end

local function parse_fast_command(raw)
  local n = norm(raw)
  local changed = true
  while changed do
    changed = false
    for _, lead in ipairs({ "эй ", "слушай ", "джарвис ", "jarvis ", "алиса ", "пожалуйста " }) do
      if n:sub(1, #lead) == lead then
        n = trim(n:sub(#lead + 1))
        changed = true
      end
    end
  end
  if n == "" then return nil end
  if n:find("ютуб", 1, true) or n:find("youtube", 1, true) then return nil end

  -- Явное переключение аккаунта Яндекс Музыки (без байтовых классов [...] на кириллице)
  local switch_patterns = {
    "переключи%s+аккаунт%s+яндекс%s+музыки%s+на%s+(.+)",
    "переключи%s+аккаунт%s+яндекс%s+музыка%s+на%s+(.+)",
    "переключи%s+аккаунт%s+яндекс%s+музыку%s+на%s+(.+)",
    "смени%s+аккаунт%s+яндекс%s+музыки%s+на%s+(.+)",
    "смени%s+аккаунт%s+яндекс%s+музыка%s+на%s+(.+)",
    "смени%s+аккаунт%s+яндекс%s+музыку%s+на%s+(.+)",
    "выбери%s+аккаунт%s+яндекс%s+музыки%s+(.+)",
    "выбери%s+аккаунт%s+яндекс%s+музыка%s+(.+)",
    "выбери%s+аккаунт%s+яндекс%s+музыку%s+(.+)",
    "переключи%s+яндекс%s+музыку%s+на%s+аккаунт%s+(.+)",
    "переключи%s+яндекс%s+музыки%s+на%s+аккаунт%s+(.+)",
    "переключи%s+яндекс%s+музыку%s+на%s+(.+)",
    "выбери%s+аккаунт%s+(.+)%s+в%s+яндекс%s+музыке",
    "выбери%s+аккаунт%s+(.+)%s+на%s+яндекс%s+музыке",
    "аккаунт%s+яндекс%s+музыки%s+(.+)",
    "аккаунт%s+яндекс%s+музыка%s+(.+)",
  }
  for _, pat in ipairs(switch_patterns) do
    local target = n:match("^" .. pat .. "$")
    if target and trim(target) ~= "" then
      return { kind = "switch_account", account = trim(target) }
    end
  end

  local mentions_ym = n:find("яндекс", 1, true) ~= nil
    or n:find("ямузык", 1, true) ~= nil
    or n:find("волн", 1, true) ~= nil
  if not mentions_ym then return nil end

  local has_play = false
  for _, v in ipairs({ "включи", "поставь", "запусти", "сыграй", "играй", "продолжи" }) do
    if n:find(v, 1, true) then has_play = true break end
  end
  if not has_play then return nil end

  local body = n
  for _, v in ipairs({ "включи ", "поставь ", "запусти ", "сыграй ", "играй ", "продолжи " }) do
    if body:sub(1, #v) == v then
      body = trim(body:sub(#v + 1))
      break
    end
  end
  local explicit_account = ""
  local function extract_explicit_clause(s)
    local named = true
    local head, acc_part = s:match("^(.-)%s+для%s+аккаунта%s+(.+)$")
    if not acc_part then head, acc_part = s:match("^(.-)%s+аккаунта%s+(.+)$") end
    if not acc_part then head, acc_part = s:match("^(.-)%s+аккаунт%s+(.+)$") end
    if not acc_part then
      head, acc_part = s:match("^(.-)%s+для%s+(.+)$")
      named = false
    end
    if acc_part then
      local cleaned_acc = trim(acc_part)
      for _, suf in ipairs({ " на яндекс музыке", " в яндекс музыке", " через яндекс музыку", " яндекс музыка", " яндекс музыку", " яндекс", " вперемешку", " перемешай" }) do
        if #cleaned_acc > #suf and cleaned_acc:sub(-#suf) == suf then
          cleaned_acc = trim(cleaned_acc:sub(1, #cleaned_acc - #suf))
        end
      end
      -- «плейлист для бега», «волну для сна» — не владелец, пока такого аккаунта нет
      if cleaned_acc ~= "" and (named or match_configured_account_silent(cleaned_acc)) then
        return trim(head), cleaned_acc
      end
    end
    return s, ""
  end

  local body_without_explicit, parsed_acc = extract_explicit_clause(body)
  if parsed_acc ~= "" then
    explicit_account = parsed_acc
  end

  local matched_acc = nil
  if explicit_account == "" and #state.accounts > 0 then
    local cleaned_body = body
    for _, suf in ipairs({ " на яндекс музыке", " в яндекс музыке", " через яндекс музыку", " яндекс музыки", " яндекс музыка", " яндекс музыку", " яндекс" }) do
      cleaned_body = cleaned_body:gsub(suf, " ")
    end
    cleaned_body = trim(cleaned_body:gsub("%s+", " "))
    local after_extract, m = extract_account_from_query(cleaned_body)
    if m then
      matched_acc = m
      body_without_explicit = after_extract
    end
  end

  if n:find("моя волна", 1, true) or n:find("мою волну", 1, true) or n:find("волну", 1, true) or n:find("волна", 1, true) then
    local is_my_wave = n:find("моя волна", 1, true) ~= nil or n:find("мою волну", 1, true) ~= nil
    if is_my_wave or explicit_account ~= "" or matched_acc ~= nil or n:find("яндекс", 1, true) ~= nil then
      return { kind = "wave", account = explicit_account, matched_acc = matched_acc }
    end
  end

  local shuffle = n:find("вперемешк", 1, true) ~= nil or n:find("перемеш", 1, true) ~= nil
  if n:find("лайк", 1, true) or n:find("понравивш", 1, true) or n:find("любим", 1, true) or n:find("избран", 1, true) or n:find("мне нравится", 1, true) then
    return { kind = "liked", shuffle = shuffle, account = explicit_account, matched_acc = matched_acc }
  end

  if n:find("плейлист", 1, true) then
    local q = body_without_explicit
    for _, w in ipairs({
      "включи", "поставь", "запусти", "пожалуйста", "на яндекс музыке", "в яндекс музыке",
      "через яндекс музыку", "яндекс музыки", "яндекс музыка", "яндекс музыку", "мой плейлист",
      "плейлист", "вперемешку", "перемешай",
    }) do
      q = q:gsub(w, " ")
    end
    q = trim(q:gsub("%s+", " "))
    if q ~= "" then
      return { kind = "playlist", query = q, shuffle = shuffle, account = explicit_account, matched_acc = matched_acc }
    end
  end

  if n == "включи яндекс музыку" or n == "поставь яндекс музыку" or n == "запусти яндекс музыку" or (explicit_account ~= "" and n:find("яндекс", 1, true)) then
    return { kind = "wave", account = explicit_account, matched_acc = matched_acc }
  end
  return nil
end

function init()
  load_accounts()
  apply_settings(jarvis.settings)
  load_history()
  jarvis.timers.every(500, on_tick)
end

function configure(s)
  apply_settings(s)
end

function stop()
  halt(false)
end

function volume(req)
  if jarvis.audio and type(req) == "table" and tonumber(req.v) then
    jarvis.audio.set_gain(tonumber(req.v))
  end
  return true
end

local function account_suffix(acc)
  if #state.accounts > 1 and acc then
    return " (" .. account_display_label(acc) .. ")"
  end
  return ""
end

local function attach_account_meta(res, acc)
  if type(res) == "table" and acc then
    res.account_id = acc.id
    if #state.accounts > 1 then
      local label = account_display_label(acc)
      res.account = label
      res.account_name = label
    end
  end
  return res
end

function music(req)
  req = type(req) == "table" and req or {}
  local op = trim(req.op)
  local args = type(req.args) == "table" and req.args or {}

  if op == "state" then
    return ok_reply(remote_state())
  elseif op == "snapshot" then
    return ok_reply(build_snapshot())
  elseif op == "accounts_list" then
    return ok_reply({
      accounts = arr(accounts_public_list()),
      active_id = state.default_account_id,
      default_account_id = state.default_account_id,
      active_account_id = state.default_account_id,
      playback_id = state.playback_account_id,
      configured = (#state.accounts > 0),
    })
  elseif op == "account_add" then
    local sel = args.select
    if sel == nil then sel = args.set_active end
    local acc = upsert_account(args.token, {
      label = args.label,
      aliases = args.aliases,
      voiceprint_id = args.voiceprint_id,
      select = sel,
    })
    return ok_reply({
      account = account_public(acc),
      accounts = arr(accounts_public_list()),
      active_id = state.default_account_id,
      default_account_id = state.default_account_id,
      active_account_id = state.default_account_id,
      playback_id = state.playback_account_id,
      configured = (#state.accounts > 0),
    })
  elseif op == "account_select" then
    local target_q = trim(args.id) ~= "" and trim(args.id) or trim(args.account)
    local acc, err = find_account_by_query(target_q)
    if not acc then error(err) end
    state.default_account_id = acc.id
    activate_playback_account(acc)
    save_accounts()
    refresh_status_badge()
    return ok_reply({
      account = account_public(acc),
      active_id = acc.id,
      default_account_id = acc.id,
      active_account_id = acc.id,
      playback_id = state.playback_account_id,
      accounts = arr(accounts_public_list()),
    })
  elseif op == "account_update" then
    local acc = find_account_by_id(args.id)
    if not acc then error("Аккаунт не найден") end
    if args.label ~= nil then acc.label = trim(args.label) end
    if args.aliases ~= nil then acc.aliases = parse_aliases(args.aliases) end
    if args.voiceprint_id ~= nil then
      local vp = trim(args.voiceprint_id)
      acc.voiceprint_id = vp
      if vp ~= "" then
        for _, other in ipairs(state.accounts) do
          if other.id ~= acc.id and other.voiceprint_id == vp then
            other.voiceprint_id = ""
          end
        end
      end
    end
    save_accounts()
    refresh_status_badge()
    return ok_reply({
      account = account_public(acc),
      active_id = state.default_account_id,
      default_account_id = state.default_account_id,
      active_account_id = state.default_account_id,
      playback_id = state.playback_account_id,
      accounts = arr(accounts_public_list()),
    })
  elseif op == "account_remove" then
    local acc, idx = find_account_by_id(args.id)
    if not acc then error("Аккаунт не найден") end
    local was_playing = (state.playback_account_id == acc.id)
    table.remove(state.accounts, idx)
    if was_playing then
      halt(false)
      reset_account_caches()
    end
    if state.default_account_id == acc.id then
      state.default_account_id = state.accounts[1] and state.accounts[1].id or ""
    end
    if was_playing or state.playback_account_id == "" then
      local def = default_account()
      state.playback_account_id = def and def.id or ""
      cfg.token = def and def.token or ""
    end
    cfg.account = nil
    save_accounts()
    refresh_status_badge()
    return ok_reply({
      removed = true,
      active_id = state.default_account_id,
      default_account_id = state.default_account_id,
      active_account_id = state.default_account_id,
      playback_id = state.playback_account_id,
      configured = (#state.accounts > 0),
      accounts = arr(accounts_public_list()),
    })
  elseif op == "account_clear" then
    halt(false)
    state.accounts = {}
    state.default_account_id = ""
    state.playback_account_id = ""
    reset_account_caches()
    cfg.token = ""
    save_accounts()
    refresh_status_badge()
    return ok_reply({
      cleared = true,
      configured = false,
      active_id = "",
      default_account_id = "",
      active_account_id = "",
      playback_id = "",
      accounts = arr({}),
    })
  elseif op == "account_check" then
    local target = trim(args.id) ~= "" and find_account_by_id(args.id) or default_account()
    if not target then error("Аккаунт не найден") end
    local info = account_status(target, true)
    local actual = info.account or target
    local who = (info.display_name ~= "" and info.display_name ~= info.login)
      and (info.display_name .. " (" .. info.login .. ")")
      or (info.login ~= "" and info.login or ("UID " .. tostring(info.uid)))
    local msg = info.has_plus
      and ("Яндекс Музыка подключена: " .. who .. ", подписка Плюс активна.")
      or ("Вход выполнен: " .. who .. ", но подписка Яндекс Плюс не найдена (полные треки могут быть недоступны).")
    return ok_reply({
      account = account_public(actual),
      message = msg,
      accounts = arr(accounts_public_list()),
    })
  elseif op == "account_wave" then
    local acc
    if trim(args.id) ~= "" then
      acc = find_account_by_id(args.id)
      if not acc then error("Аккаунт не найден") end
    else
      acc = resolve_playback_account(args, "")
    end
    activate_playback_account(acc)
    local tr = start_wave()
    local res = {
      ID = tr.ID,
      Title = tr.Title,
      Author = tr.Author,
      Album = tr.Album,
      Art = tr.Art,
      Url = tr.Url,
      Duration = tr.Duration,
      track = tr,
      wave = true,
      account = account_display_label(acc),
      account_name = account_display_label(acc),
      account_id = acc.id,
    }
    local artist = tr.Author ~= "" and (tr.Author .. " — ") or ""
    res.message = "Включил Мою волну (" .. account_display_label(acc) .. "): " .. artist .. tr.Title
    return ok_reply(res)
  elseif op == "play" then
    local acc, q = resolve_playback_account(args, trim(args.query))
    activate_playback_account(acc)
    if is_wave_query(q) then
      local tr = start_wave()
      local res = {
        ID = tr.ID,
        Title = tr.Title,
        Author = tr.Author,
        Album = tr.Album,
        Art = tr.Art,
        Url = tr.Url,
        Duration = tr.Duration,
        track = tr,
        wave = true,
      }
      return ok_reply(attach_account_meta(res, acc))
    end
    if is_liked_query(q) then
      local shuffle = norm(q):find("перемеш", 1, true) ~= nil
      local res = play_liked(shuffle, false)
      return ok_reply(attach_account_meta(res, acc))
    end
    local tracks = api_search(q, 1)
    if #tracks == 0 then
      error("Ничего не нашёл в Яндекс Музыке по запросу «" .. q .. "»")
    end
    local tr = begin_batch(tracks, false, "", false)
    return ok_reply(attach_account_meta(tr, acc))
  elseif op == "propose" then
    error("Не поддерживается")
  elseif op == "enqueue" then
    local acc, q = resolve_playback_account(args, trim(args.query))
    activate_playback_account(acc)
    local id = trim(args.id)
    if id == "" and (q:match("^%d+$") or q:match("^%d+:%d+$")) then
      id = value_id_str(q)
    end
    local tr = nil
    if id ~= "" then
      tr = api_track_by_id(id)
    else
      local tracks = api_search(q, 1, "track")
      if #tracks == 0 then
        error("Не нашёл «" .. q .. "» в Яндекс Музыке")
      end
      tr = tracks[1]
    end
    if is_active() then
      state.queue[#state.queue + 1] = tr
    else
      start_track(tr, 0)
    end
    return ok_reply(attach_account_meta(tr, acc))
  elseif op == "play_id" then
    local acc = resolve_playback_account(args, "")
    activate_playback_account(acc)
    local id = trim(args.id)
    if id == "" then error("Не указан id трека") end
    local tr = api_track_by_id(id)
    state.wave_mode, state.playlist, state.repeat_all = false, false, false
    state.liked_follow = nil
    state.related, state.queue, state.played = {}, {}, {}
    state.wave_session, state.wave_batches = "", {}
    start_track(tr, 0)
    return ok_reply(attach_account_meta(tr, acc))
  elseif op == "play_liked" then
    local acc = resolve_playback_account(args, "")
    activate_playback_account(acc)
    return ok_reply(attach_account_meta(play_liked(args.shuffle == true, args.queue == true, args.index), acc))
  elseif op == "play_playlist" then
    local acc, q = resolve_playback_account(args, trim(args.query))
    activate_playback_account(acc)
    local shuffle = args.shuffle == true
    local queue_only = args.queue == true
    if trim(args.id) == "liked" then
      return ok_reply(attach_account_meta(play_liked(shuffle, queue_only, args.index), acc))
    end
    local function from_index(tracks)
      local idx = math.floor(tonumber(args.index) or 0)
      if idx <= 0 or idx >= #tracks then return tracks end
      local out = { prefix = {} }
      for k = 1, idx do out.prefix[k] = tracks[k] end
      for k = idx + 1, #tracks do out[#out + 1] = tracks[k] end
      return out
    end
    local cid = trim(args.id)
    if cid == "chart" or cid:match("^album:") or cid:match("^artist:") then
      local tracks, c_title = collection_tracks(cid)
      return ok_reply(attach_account_meta(play_track_batch(from_index(tracks), "playlist", c_title or "", "Здесь нет доступных треков", shuffle, queue_only), acc))
    end
    local owner_str = trim(args.owner)
    local kind_str = trim(args.kind)
    if (owner_str == "" or kind_str == "") and trim(args.id) ~= "" then
      local p_owner, p_kind = parse_playlist_id(args.id)
      if p_owner and p_kind then
        owner_str = tostring(p_owner)
        kind_str = tostring(p_kind)
      end
    end
    local uuid_str = trim(args.uuid)
    if owner_str ~= "" and kind_str ~= "" then
      local tracks, pl_title = api_playlist_tracks(owner_str, kind_str)
      return ok_reply(attach_account_meta(play_track_batch(from_index(tracks), "playlist", pl_title, "В плейлисте нет доступных треков", shuffle, queue_only), acc))
    elseif uuid_str ~= "" then
      local tracks, pl_title = api_playlist_tracks_by_uuid(uuid_str)
      return ok_reply(attach_account_meta(play_track_batch(from_index(tracks), "playlist", pl_title, "В плейлисте нет доступных треков", shuffle, queue_only), acc))
    end
    return ok_reply(attach_account_meta(play_playlist(q, shuffle, queue_only), acc))
  elseif op == "play_album" then
    local acc = resolve_playback_account(args, "")
    activate_playback_account(acc)
    local id = trim(args.id)
    if id == "" then error("Не указан id альбома") end
    local tracks, al_title = api_album_tracks(id)
    return ok_reply(attach_account_meta(play_track_batch(
      tracks,
      "album",
      al_title,
      "В альбоме #" .. tostring(id) .. " нет доступных треков",
      args.shuffle == true,
      args.queue == true
    ), acc))
  elseif op == "pause" then
    if state.phase == "playing" or state.phase == "buffering" then
      halt(true)
    end
    return ok_reply(remote_state())
  elseif op == "resume" then
    if state.phase == "paused" and state.track.ID ~= "" then
      local tr = start_track(state.track, state.pos or 0)
      return ok_reply(tr)
    end
    return ok_reply(remote_state())
  elseif op == "resume_saved" then
    local acc = resolve_playback_account(args, "")
    activate_playback_account(acc)
    if state.track.ID ~= "" then
      local tr = start_track(state.track, state.pos or 0)
      return ok_reply(attach_account_meta(tr, acc))
    end
    if #state.history > 0 then
      local tr = start_track(state.history[1], 0)
      return ok_reply(attach_account_meta(tr, acc))
    end
    local tr = start_wave()
    return ok_reply(attach_account_meta(tr, acc))
  elseif op == "stop" then
    halt(false)
    return ok_reply(remote_state())
  elseif op == "next" or op == "related" then
    local tr = advance_next(true)
    if tr then
      return ok_reply("Включил «" .. tr.Title .. "».")
    end
    return ok_reply("Остановлено.")
  elseif op == "prev" then
    if #state.prev_stack > 0 then
      local prev_tr = table.remove(state.prev_stack)
      start_track(prev_tr, 0)
      return ok_reply(prev_tr)
    end
    if is_active() and state.track.ID ~= "" then
      start_track(state.track, 0)
      return ok_reply(state.track)
    end
    error("Нет предыдущего трека")
  elseif op == "seek" then
    local delta = tonumber(args.delta) or 0
    local abs = args.abs == true
    if not is_active() or state.track.ID == "" then
      error("Сейчас ничего не играет")
    end
    local dur = state.dur > 0 and state.dur or (state.track.Duration or 0)
    local target = abs and delta or ((state.pos or 0) + delta)
    if target < 0 then target = 0 end
    if dur > 1 and target > dur - 1 then target = dur - 1 end
    local tr = start_track(state.track, target)
    return ok_reply(tr)
  elseif op == "like" then
    local id = trim(args.id)
    if id == "" then id = state.track.ID end
    if id == "" then error("Нет активного трека") end
    local liked = args.liked
    if liked == nil then
      liked = not (state.liked_ids[id] == true)
    end
    api_like_track(id, liked == true)
    return ok_reply({ id = id, liked = liked == true })
  elseif op == "dislike" then
    local id = trim(args.id)
    if id == "" then id = state.track.ID end
    if id == "" then error("Нет активного трека") end
    local was_playing = is_playing()
    local is_current = (id == state.track.ID)
    local played_s = state.pos or 0
    api_dislike_track(id, played_s)
    local next_tr = nil
    if is_current and was_playing then
      local ok_next, tr = pcall(advance_next, false)
      if ok_next then next_tr = tr end
    end
    return ok_reply({ id = id, disliked = true, next = next_tr })
  elseif op == "radio" then
    local on = args.on
    if on == nil then on = not state.radio end
    state.radio = (on == true)
    return ok_reply(state.radio)
  elseif op == "repeat" then
    local on = args.on
    if args.mode ~= nil then on = args.mode == "one"
    elseif on == nil then on = not state.is_repeat end
    state.repeat_all = args.mode == "all"
    state.is_repeat = on == true
    -- Смена режима не должна превращать рекомендации в конечный плейлист.
    if not state.playlist and not state.repeat_all then state.played = {} end
    return ok_reply(state.is_repeat)
  elseif op == "search" then
    local acc = resolve_playback_account(args, "")
    local prev = state.playback_account_id
    if prev ~= acc.id then cfg.token = acc.token end
    local ok_s, items = pcall(api_search, trim(args.query), 20, args.type)
    local cur = current_playback_account()
    cfg.token = cur and cur.token or ""
    if not ok_s then error(items) end
    return ok_reply({ items = arr(items) })
  elseif op == "library" then
    local acc = resolve_playback_account(args, "")
    activate_playback_account(acc)
    local pls = api_playlists()
    local ok_ids, ids = pcall(api_liked_ids)
    if ok_ids and #ids > 0 then
      table.insert(pls, 1, { ID = "liked", Title = "Мне нравится", Count = tostring(#ids), Liked = true, track_count = #ids })
    end
    local ok_al, albums = pcall(api_liked_albums)
    local ok_ar, artists = pcall(api_liked_artists)
    if not ok_al then jarvis.log("альбомы коллекции: " .. tostring(albums)); albums = {} end
    if not ok_ar then jarvis.log("исполнители коллекции: " .. tostring(artists)); artists = {} end
    pls[#pls + 1] = { ID = "chart", Title = "Чарт", Count = "100", Generated = true }
    return ok_reply({ playlists = arr(pls), items = arr(pls), albums = arr(albums), artists = arr(artists) })
  elseif op == "playlist_tracks" or op == "playlist_items" then
    local acc = resolve_playback_account(args, "")
    activate_playback_account(acc)
    if trim(args.id) == "liked" then
      local load = api_liked_tracks(args.refresh == true)
      return ok_reply({
        items = arr(load.tracks), tracks = arr(load.tracks), title = "Мне нравится",
        total = load.count, partial = load.ids and true or nil,
      })
    end
    local tracks, c_title = collection_tracks(args.id)
    if not tracks then error("Неверный id плейлиста") end
    return ok_reply({ items = arr(tracks), tracks = arr(tracks), title = c_title or "" })
  elseif op == "queue_move" or op == "queue_remove" or op == "unqueue" or op == "queue_play" then
    -- Индексы в панели общие для очереди и продолжения волны.
    local function locate(index, expected)
      local n = tonumber(index)
      if not n or n < 0 or n ~= math.floor(n) then error("Неверная позиция") end
      local list, pos = state.queue, n + 1
      if pos > #list and (state.radio or state.wave_mode) then
        list, pos = state.related, pos - #state.queue
      end
      local tr = list[pos]
      if not tr or (type(expected) == "string" and expected ~= tr.ID) then
        error("Очередь уже изменилась")
      end
      return list, pos, tr
    end
    local list, pos, tr = locate(args.index, args.expected)
    if op == "queue_move" then
      local dest, to = locate(args.to, args.target)
      table.remove(list, pos)
      if list == dest then
        table.insert(list, to, tr)
      else
        while #state.queue < args.to do
          table.insert(state.queue, table.remove(state.related, 1))
        end
        table.insert(state.queue, args.to + 1, tr)
      end
    else
      if op == "queue_play" then
        local previous = state.track
        start_track(tr, 0)
        if (state.playlist or state.repeat_all) and previous.ID ~= "" then state.played[#state.played + 1] = previous end
      end
      table.remove(list, pos)
      if op == "queue_play" then return ok_reply(tr) end
    end
    return ok_reply(build_snapshot())
  elseif op == "queue_clear" then
    state.liked_follow = nil
    state.queue = {}
    state.related = {}
    return ok_reply(build_snapshot())
  elseif op == "account" then
    local acc = default_account()
    if not acc then
      return ok_reply({ signed_in = false, accounts = arr({}), active_id = "" })
    end
    local info = account_status(acc, false)
    return ok_reply({
      signed_in = true,
      id = (info.account and info.account.id) or acc.id,
      login = info.login,
      display_name = info.display_name,
      has_plus = info.has_plus,
      active_id = state.default_account_id,
      accounts = arr(accounts_public_list()),
    })
  elseif op == "status" then
    return ok_reply(remote_state())
  else
    error("Операция не поддерживается: " .. op)
  end
end

function command(text, ctx)
  local act = parse_fast_command(text)
  if not act then return nil end
  if #state.accounts == 0 then
    return "Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»."
  end
  if act.kind == "switch_account" then
    local acc, err = find_account_by_query(act.account)
    if not acc then return err end
    state.default_account_id = acc.id
    activate_playback_account(acc)
    save_accounts()
    refresh_status_badge()
    return "Переключил Яндекс Музыку на аккаунт " .. account_display_label(acc) .. "."
  end

  local target_acc = act.matched_acc
  if not target_acc and trim(act.account) ~= "" then
    local found, err = find_account_by_query(act.account)
    if not found then return err end
    target_acc = found
  end
  if not target_acc and type(ctx) == "table" and type(ctx.speaker) == "table" then
    target_acc = find_account_by_speaker(ctx.speaker)
  end
  if not target_acc then
    target_acc = default_account()
  end
  if not target_acc then
    return "Укажите OAuth-токен Яндекс Музыки в разделе «Подключения»."
  end

  local target_id = target_acc.id
  local suf = account_suffix(target_acc)
  local function switch_for_command()
    local acc = find_account_by_id(target_id)
    if not acc then error("Аккаунт Яндекс Музыки удалён") end
    activate_playback_account(acc)
  end

  if act.kind == "wave" then
    state.phase = "buffering"
    state.error = ""
    jarvis.timers.after(10, function()
      local ok, err = pcall(function()
        switch_for_command()
        start_wave()
      end)
      if not ok then
        jarvis.log("Яндекс Музыка (быстрая команда): " .. tostring(err))
        halt(false)
        state.error = tostring(err)
      end
    end)
    return "Включаю Мою волну" .. suf .. "."
  elseif act.kind == "liked" then
    state.phase = "buffering"
    state.error = ""
    jarvis.timers.after(10, function()
      local ok, err = pcall(function()
        switch_for_command()
        play_liked(act.shuffle, false)
      end)
      if not ok then
        jarvis.log("Яндекс Музыка (быстрая команда): " .. tostring(err))
        halt(false)
        state.error = tostring(err)
      end
    end)
    return "Включаю любимые треки" .. suf .. "."
  elseif act.kind == "playlist" then
    state.phase = "buffering"
    state.error = ""
    local q = act.query
    jarvis.timers.after(10, function()
      local ok, err = pcall(function()
        switch_for_command()
        play_playlist(q, act.shuffle, false)
      end)
      if not ok then
        jarvis.log("Яндекс Музыка (быстрая команда): " .. tostring(err))
        halt(false)
        state.error = tostring(err)
      end
    end)
    return "Включаю плейлист «" .. q .. "»" .. suf .. "."
  end
  return nil
end

function panel_action(req)
  req = type(req) == "table" and req or {}
  local action = trim(req.action)
  if action == "token-help" then
    return {
      message = "Откройте в браузере " .. AUTH_URL .. " , войдите в Яндекс и вставьте токен y0_... или всю итоговую ссылку в поле «OAuth-токен Яндекс Музыки».",
    }
  elseif action == "check" then
    local target = default_account()
    local info = account_status(target, true)
    local who = (info.display_name ~= "" and info.display_name ~= info.login)
      and (info.display_name .. " (" .. info.login .. ")")
      or (info.login ~= "" and info.login or ("UID " .. tostring(info.uid)))
    if info.has_plus then
      return { message = "Яндекс Музыка подключена: " .. who .. ", подписка Плюс активна." }
    else
      return { message = "Вход выполнен: " .. who .. ", но подписка Яндекс Плюс не найдена (полные треки могут быть недоступны)." }
    end
  elseif action == "wave" then
    local acc = default_account()
    if acc then activate_playback_account(acc) end
    local tr = start_wave()
    local artist = tr.Author ~= "" and (tr.Author .. " — ") or ""
    return { message = "Включил Мою волну" .. account_suffix(acc) .. ": " .. artist .. tr.Title }
  end
  error("Неизвестное действие карточки: " .. action)
end

return {
  init = init,
  configure = configure,
  stop = stop,
  music = music,
  volume = volume,
  command = command,
  panel_action = panel_action,
}
