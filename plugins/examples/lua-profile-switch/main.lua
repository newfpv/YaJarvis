local bridge = "http://127.0.0.1:8080/api/ha/"

local aliases = {
    ["себя"] = "return_profile",
    ["джимини"] = "return_profile",
    ["джемини"] = "return_profile",
    ["gemini"] = "return_profile",
    ["вижен"] = "vision_profile",
    ["вижена"] = "vision_profile",
    ["vision"] = "vision_profile",
    ["альтрон"] = "altron_profile",
    ["альтрона"] = "altron_profile",
    ["алтрон"] = "altron_profile",
    ["алтрона"] = "altron_profile",
    ["ультрон"] = "altron_profile",
    ["ультрона"] = "altron_profile",
    ["altron"] = "altron_profile",
    ["ultron"] = "altron_profile",
}

local default_profiles = {
    return_profile = "Jarvis",
    vision_profile = "Vision",
    altron_profile = "Altron",
}

local wake_names = {"джарвис ", "джавис ", "жарвис ", "jarvis "}
local switch_prefixes = {"переключись на ", "переключи на ", "переключи ассистента на ", "на "}

local function target_profile(text)
    text = jarvis.norm(text or "")
    for _, wake_name in ipairs(wake_names) do
        if text:sub(1, #wake_name) == wake_name then
            text = text:sub(#wake_name + 1)
            break
        end
    end
    for _, prefix in ipairs(switch_prefixes) do
        if text:sub(1, #prefix) == prefix then
            return aliases[text:sub(#prefix + 1)]
        end
    end
end

local function token()
    return (jarvis.settings.bridge_token or ""):match("^%s*(.-)%s*$")
end

local function refresh_status()
    jarvis.status(token() == "" and "Укажите токен моста YaJarvis" or "Токен задан")
end

local function request(path, payload)
    local secret = token()
    if secret == "" then
        return nil, "Укажите токен моста в настройках плагина."
    end

    local options = {
        method = payload and "POST" or "GET",
        timeout_ms = 2500,
        headers = {["Authorization"] = "Bearer " .. secret},
    }
    if payload then
        options.headers["Content-Type"] = "application/json"
        options.body = jarvis.json.encode(payload)
    end

    local sent, response = pcall(jarvis.fetch, bridge .. path, options)
    if not sent or type(response) ~= "table" then
        return nil, "Локальный мост YaJarvis не ответил."
    end
    if response.status == 401 or response.status == 403 then
        return nil, "Мост YaJarvis отклонил токен. Проверьте его в настройках."
    end
    if not response.ok then
        return nil, "Мост YaJarvis вернул ошибку HTTP " .. tostring(response.status) .. "."
    end

    local decoded, data = pcall(jarvis.json.decode, response.body)
    if not decoded or type(data) ~= "table" then
        return nil, "Мост YaJarvis вернул непонятный ответ."
    end
    return data
end

return {
    init = refresh_status,
    configure = refresh_status,

    panel_action = function(req)
        if req.action ~= "test-connection" then
            return {message = "Неизвестное действие."}
        end
        local data, err = request("status")
        if not data then
            return {message = err}
        end
        jarvis.status("Связь с мостом проверена")
        return {message = "Токен принят. Локальный мост YaJarvis доступен."}
    end,

    voice_command = function(req)
        local role = target_profile(req.text)
        if not role then
            return {status = "declined"}
        end
        local profile = (jarvis.settings[role] or default_profiles[role]):match("^%s*(.-)%s*$")
        if profile == "" then
            return {status = "failed", answer = "Укажите имя профиля в настройках плагина."}
        end

        local data, err = request("action", {action = "profile", profile = profile})
        if not data then
            return {status = "failed", answer = err}
        end
        if data.ok ~= true then
            return {status = "failed", answer = "Не удалось переключиться на «" .. profile .. "»."}
        end
        return {status = "handled", answer = data.message or ("Выбран профиль «" .. profile .. "».")}
    end,
}
