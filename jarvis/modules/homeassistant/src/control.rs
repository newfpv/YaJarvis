use super::*;
use commands::binding_name;
use jarvis_home_common::parser::{stems, subset_stems};

fn clip_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let truncated: String = s.chars().take(max_chars).collect();
    format!("{truncated}…")
}

fn encode_iso_for_query(ts: &str) -> String {
    ts.replace(':', "%3A").replace('+', "%2B")
}

pub(crate) fn is_blocked_service(domain: &str, svc: &str) -> bool {
    matches!(
        domain,
        "hassio" | "backup" | "shell_command" | "python_script" | "pyscript" | "rest_command"
    ) || matches!(
        (domain, svc),
        ("homeassistant", "stop" | "restart" | "check_config")
            | ("recorder", "purge" | "purge_entities")
    )
}

fn filter_attributes(attrs: &Value) -> Value {
    let Some(obj) = attrs.as_object() else {
        return attrs.clone();
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if matches!(
            k.as_str(),
            "entity_picture" | "icon" | "access_token" | "supported_features" | "assumed_state" | "_ha_name"
        ) || k.starts_with("_jarvis_") {
            continue;
        }
        if let Some(s) = v.as_str()
            && s.len() > 400
        {
            out.insert(k.clone(), json!(clip_str(s, 120)));
            continue;
        }
        if let Some(arr) = v.as_array()
            && arr.len() > 24
        {
            out.insert(k.clone(), json!(format!("[{} элементов]", arr.len())));
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

impl Client {
    pub(crate) async fn control(&self, args: Value) -> String {
        match self.try_control(args).await {
            Ok(s) => s,
            Err(e) => e,
        }
    }

    pub(super) async fn try_control(&self, args: Value) -> Result<String, String> {
        let a = args.as_object().ok_or("Не понял команду Home Assistant.")?;
        let get = |key: &str| a.get(key).and_then(Value::as_str).unwrap_or("").trim();
        let action = get("action");

        match action {
            "create_scene" => return self.create_scene(&args).await,
            "create_script" => return self.create_script(&args).await,
            "create_automation" => return self.create_automation(&args).await,
            "search" => return self.action_search(a).await,
            "get_state" => return self.action_get_state(get("entity_id")).await,
            "history" => return self.action_history(a).await,
            "render_template" => return self.action_render_template(get("template")).await,
            "call_service" => return self.action_call_service(a).await,
            "batch" => return Box::pin(self.action_batch(a)).await,
            _ => {}
        }

        let entity = get("entity_id").to_string();
        let area_arg = get("area");

        // Area-level turn_on / turn_off / toggle without specific entity_id
        if entity.is_empty()
            && !area_arg.is_empty()
            && matches!(action, "turn_on" | "turn_off" | "toggle")
        {
            let area_id = self
                .resolve_area_id(area_arg)
                .ok_or_else(|| format!("Комната «{area_arg}» не найдена в Home Assistant."))?;
            let svc_domain = match get("domain") {
                "" => "light",
                d if valid_entity(&format!("{d}.x")) => d,
                _ => return Err("Неверный domain.".into()),
            };
            if svc_domain == "light" {
                if let Some(done) = self.area_lights(&area_id, area_arg, action).await? {
                    return Ok(done);
                }
            }
            self.service(svc_domain, action, json!({"area_id": area_id}))
                .await
                .map_err(|e| format!("Команда не выполнена: {e}"))?;
            self.cache.lock().unwrap().fetched = None;
            return Ok(format!(
                "Команда для комнаты «{area_arg}» ({svc_domain}.{action}) передана в Home Assistant."
            ));
        }

        let ws_ready = self.ws.state.read().unwrap().connected;
        let entities = self.catalog(action != "status" && !ws_ready).await?;
        let find = |id: &str| entities.iter().find(|e| e.entity_id == id);

        if action == "clean_room" {
            return self.action_clean_room(a, &entities).await;
        }

        if action == "status" {
            let e = find(&entity).ok_or("Устройство Home Assistant не найдено.")?;
            return Ok(format!("{}: {}.", e.name(), e.state_description()));
        }

        if !valid_entity(&entity) {
            return Err("Неверный entity_id".into());
        }
        let e = find(&entity)
            .ok_or("Устройство или сценарий Home Assistant не найден. Обнови подключение.")?;
        // «Недоступно» в HA часто мигает на секунду (потерянный пакет опроса), а само
        // устройство в сети. Команду всё равно отправляем, недоступность называем, только если она не прошла.
        let unavailable = (e.state == "unavailable").then(|| e.name().to_string());
        let domain = entity.split('.').next().unwrap_or("").to_string();

        if action == "set_climate" {
            if domain != "climate" {
                return Err("Действие set_climate поддерживается только для climate.".into());
            }
            return self.action_set_climate(&entity, e.name(), a).await;
        }

        if action == "media_control" {
            if domain != "media_player" {
                return Err("Управление медиа поддерживается только для media_player.".into());
            }
            return self.action_media_control(&entity, e.name(), a).await;
        }

        let mut data = json!({"entity_id": entity});
        let (svc_domain, service): (&str, &str) = match (action, domain.as_str()) {
            (
                "turn_on" | "turn_off",
                "light"
                | "switch"
                | "fan"
                | "climate"
                | "input_boolean"
                | "media_player"
                | "automation"
                | "humidifier"
                | "water_heater",
            ) => (&domain, action),
            (
                "toggle",
                "light" | "switch" | "fan" | "climate" | "cover" | "input_boolean" | "automation",
            ) => (&domain, "toggle"),
            ("open_cover" | "close_cover" | "stop_cover", "cover") => (&domain, action),
            ("set_cover_position", "cover") => {
                let pos = a
                    .get("position")
                    .and_then(Value::as_u64)
                    .ok_or("Укажи позицию штор (0–100).")?;
                data["position"] = json!(pos.min(100));
                ("cover", "set_cover_position")
            }
            ("set_temperature", "climate" | "water_heater") => {
                let temp = a
                    .get("temperature")
                    .and_then(Value::as_f64)
                    .ok_or("Укажи температуру.")?;
                data["temperature"] = json!(temp);
                (&domain, "set_temperature")
            }
            ("lock" | "unlock", "lock") => ("lock", action),
            ("press", "button" | "input_button") => (&domain, "press"),
            ("select_option", "select" | "input_select") => {
                let opt = get("option");
                if opt.is_empty() {
                    return Err("Укажи option.".into());
                }
                data["option"] = json!(opt);
                (&domain, "select_option")
            }
            ("set_value", "number" | "input_number") => {
                let v = a
                    .get("value")
                    .and_then(|v| {
                        v.as_f64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    })
                    .ok_or("Укажи числовое значение value.")?;
                data["value"] = json!(v);
                (&domain, "set_value")
            }
            ("set_value", "text" | "input_text") => {
                let v = a
                    .get("value")
                    .and_then(Value::as_str)
                    .ok_or("Укажи текстовое значение value.")?;
                data["value"] = json!(v);
                (&domain, "set_value")
            }
            ("turn_on", "script") => {
                if let Some(vars) = a.get("data").filter(|v| v.is_object()) {
                    data["variables"] = vars.clone();
                }
                ("script", "turn_on")
            }
            ("turn_on", "scene") => ("scene", "turn_on"),
            ("trigger", "automation") => ("automation", "trigger"),
            ("turn_off", "vacuum") => ("vacuum", "stop"),
            ("turn_on", "vacuum") => ("vacuum", "start"),
            ("start" | "pause" | "stop" | "return_to_base" | "locate", "vacuum") => {
                ("vacuum", action)
            }
            ("start", "timer") => {
                let dur = get("duration");
                if !dur.is_empty() {
                    data["duration"] = json!(dur);
                }
                ("timer", "start")
            }
            ("pause", "timer") => ("timer", "pause"),
            ("stop", "timer") => ("timer", "cancel"),
            _ => return Err("Такое действие для этого устройства не поддерживается.".into()),
        };

        if domain == "light" && service == "turn_on" {
            if let Some(b) = a.get("brightness_pct").and_then(Value::as_u64) {
                data["brightness_pct"] = json!(b.min(100));
            }
            if let Some(rgb) = a
                .get("rgb_color")
                .filter(|v| v.as_array().is_some_and(|arr| arr.len() == 3))
            {
                data["rgb_color"] = rgb.clone();
            } else if let Some((r, g, b)) = a
                .get("color")
                .and_then(Value::as_str)
                .and_then(jarvis_home_common::parser::hex_to_rgb)
            {
                data["rgb_color"] = json!([r, g, b]);
            }
            if let Some(k) = a.get("color_temp_kelvin").and_then(Value::as_u64) {
                data["color_temp_kelvin"] = json!(k);
            }
            if let Some(eff) = a.get("effect").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                data["effect"] = json!(eff);
            }
        } else if domain == "fan" && service == "turn_on" {
            if let Some(p) = a.get("percentage").and_then(Value::as_u64) {
                data["percentage"] = json!(p.min(100));
            }
            if let Some(preset) = a
                .get("preset_mode")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                data["preset_mode"] = json!(preset);
            }
        }

        self.service(svc_domain, service, data).await.map_err(|e| match &unavailable {
            Some(name) => format!("Устройство «{name}» сейчас недоступно: {e}"),
            None => format!("Команда не выполнена: {e}"),
        })?;
        self.cache.lock().unwrap().fetched = None;

        if domain == "vacuum" && service == "stop" {
            let _ = tokio::time::timeout(Duration::from_secs(2), self.stop_base(&entity, &entities)).await;
        }
        if [
            "vacuum",
            "light",
            "switch",
            "cover",
            "lock",
            "fan",
            "humidifier",
            "water_heater",
        ]
        .contains(&domain.as_str())
            && !matches!(action, "locate" | "set_cover_position")
        {
            let prev_state = e.state.clone();
            let wait = async {
                loop {
                    if let Ok(current) = self.state(&entity).await {
                        let matched = match service {
                            "start" => current.state == "cleaning",
                            "pause" => current.state == "paused",
                            "stop" => {
                                ["idle", "docked", "paused"].contains(&current.state.as_str())
                            }
                            "return_to_base" => {
                                ["returning", "docked"].contains(&current.state.as_str())
                            }
                            "turn_on" => {
                                current.state == "on"
                                    || (domain == "water_heater" && current.state != "off")
                            }
                            "turn_off" => current.state == "off",
                            "toggle" => current.state != prev_state,
                            "lock" => ["locked", "locking"].contains(&current.state.as_str()),
                            "unlock" => {
                                ["unlocked", "unlocking"].contains(&current.state.as_str())
                            }
                            "open_cover" => ["open", "opening"].contains(&current.state.as_str()),
                            "close_cover" => {
                                ["closed", "closing"].contains(&current.state.as_str())
                            }
                            "stop_cover" => true,
                            _ => false,
                        };
                        if matched {
                            return format!(
                                "{}: {}.",
                                current.name(),
                                current.state_description()
                            );
                        }
                        if action == "return_to_base" && current.state == "idle" {
                            let prefix = format!(
                                "sensor.{}_charging_state_",
                                entity.trim_start_matches("vacuum.")
                            );
                            if self
                                .catalog(true)
                                .await
                                .unwrap_or_default()
                                .iter()
                                .any(|e| {
                                    e.entity_id.starts_with(&prefix)
                                        && e.state.eq_ignore_ascii_case("charging")
                                })
                            {
                                return format!("{}: на базе, заряжается.", current.name());
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            };
            if let Ok(result) = tokio::time::timeout(Duration::from_secs(3), wait).await {
                return Ok(result);
            }
        }
        Ok(format!(
            "Команда для «{}» передана в Home Assistant.",
            e.name()
        ))
    }

    async fn action_set_climate(
        &self,
        entity: &str,
        name: &str,
        a: &serde_json::Map<String, Value>,
    ) -> Result<String, String> {
        let mut called = false;
        if let Some(mode) = a.get("hvac_mode").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.service(
                "climate",
                "set_hvac_mode",
                json!({"entity_id": entity, "hvac_mode": mode}),
            )
            .await
            .map_err(|e| format!("Команда не выполнена: {e}"))?;
            called = true;
        }
        if let Some(temp) = a.get("temperature").and_then(Value::as_f64) {
            self.service(
                "climate",
                "set_temperature",
                json!({"entity_id": entity, "temperature": temp}),
            )
            .await
            .map_err(|e| format!("Команда не выполнена: {e}"))?;
            called = true;
        }
        if let Some(fan) = a.get("fan_mode").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.service(
                "climate",
                "set_fan_mode",
                json!({"entity_id": entity, "fan_mode": fan}),
            )
            .await
            .map_err(|e| format!("Команда не выполнена: {e}"))?;
            called = true;
        }
        if let Some(swing) = a.get("swing_mode").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.service(
                "climate",
                "set_swing_mode",
                json!({"entity_id": entity, "swing_mode": swing}),
            )
            .await
            .map_err(|e| format!("Команда не выполнена: {e}"))?;
            called = true;
        }
        if let Some(preset) = a.get("preset_mode").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            self.service(
                "climate",
                "set_preset_mode",
                json!({"entity_id": entity, "preset_mode": preset}),
            )
            .await
            .map_err(|e| format!("Команда не выполнена: {e}"))?;
            called = true;
        }
        if !called {
            return Err("Укажи параметр климата (температуру, режим, вентилятор или обдув).".into());
        }
        self.cache.lock().unwrap().fetched = None;
        if let Ok(cur) = self.state(entity).await {
            return Ok(format!("{}: {}.", cur.name(), cur.state_description()));
        }
        Ok(format!("Настройки климата для «{name}» обновлены."))
    }

    async fn action_media_control(
        &self,
        entity: &str,
        name: &str,
        a: &serde_json::Map<String, Value>,
    ) -> Result<String, String> {
        let cmd = a.get("command").and_then(Value::as_str).unwrap_or("").trim();
        let mut data = json!({"entity_id": entity});
        let svc = match cmd {
            "play" => "media_play",
            "pause" => "media_pause",
            "stop" => "media_stop",
            "next" => "media_next_track",
            "previous" | "prev" => "media_previous_track",
            "volume_set" => {
                let lvl = a
                    .get("volume_level")
                    .and_then(Value::as_f64)
                    .ok_or("Укажи громкость volume_level от 0.0 до 1.0.")?;
                data["volume_level"] = json!(lvl.clamp(0.0, 1.0));
                "volume_set"
            }
            "mute" => {
                data["is_volume_muted"] = json!(true);
                "volume_mute"
            }
            "unmute" => {
                data["is_volume_muted"] = json!(false);
                "volume_mute"
            }
            _ => return Err("Неизвестная команда media_control.".into()),
        };
        self.service("media_player", svc, data)
            .await
            .map_err(|e| format!("Команда не выполнена: {e}"))?;
        self.cache.lock().unwrap().fetched = None;
        Ok(format!("{name}: команда {cmd} выполнена."))
    }

    async fn action_clean_room(
        &self,
        a: &serde_json::Map<String, Value>,
        entities: &[Entity],
    ) -> Result<String, String> {
        let entity_filter = a.get("entity_id").and_then(Value::as_str).unwrap_or("").trim();
        let find = |id: &str| entities.iter().find(|e| e.entity_id == id);

        let mut room_queries: Vec<String> = a
            .get("rooms")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if room_queries.is_empty() {
            let single = a.get("room").and_then(Value::as_str).unwrap_or("").trim();
            if single.is_empty() {
                return Err("Какую комнату убрать?".into());
            }
            if single.contains(',') || single.contains(" и ") {
                let split_parts: Vec<String> = single
                    .replace(" и ", ",")
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if split_parts.len() > 1
                    && split_parts.iter().all(|part| {
                        self.cfg
                            .rooms
                            .iter()
                            .any(|r| binding_name(r, part) && (entity_filter.is_empty() || r.vacuum == entity_filter))
                    })
                {
                    room_queries = split_parts;
                } else {
                    room_queries.push(single.to_string());
                }
            } else {
                room_queries.push(single.to_string());
            }
        }

        let mut resolved: Vec<&Room> = Vec::with_capacity(room_queries.len());
        for rq in &room_queries {
            let matches: Vec<&Room> = self
                .cfg
                .rooms
                .iter()
                .filter(|r| {
                    binding_name(r, rq) && (entity_filter.is_empty() || r.vacuum == entity_filter)
                })
                .collect();
            if matches.is_empty() {
                return Err(format!(
                    "Уборка комнаты «{rq}» ещё не настроена для этого пылесоса. Всю квартиру вместо неё не запускаю."
                ));
            }
            if matches.len() != 1 {
                return Err("Для этой комнаты несколько пылесосов. Уточни устройство.".into());
            }
            if !resolved.iter().any(|existing| existing.name == matches[0].name) {
                resolved.push(matches[0]);
            }
        }

        // Single room preserves exact legacy behavior + ack wait
        if resolved.len() == 1 {
            let r = resolved[0];
            let room_label = &room_queries[0];
            let result_entity = r.result_entity.clone();
            let result_vacuum = r.vacuum.clone();
            let mut ids = r.room_ids.clone();
            if !r.info_entity.is_empty() {
                let map = find(&r.info_entity)
                    .and_then(rooms::parse_rooms)
                    .ok_or("Не получилось прочитать актуальную карту комнат пылесоса.")?;
                let mr = map.rooms.iter().find(|v| v.name == r.info_room).ok_or(
                    "Комната на карте пылесоса изменилась. Обнови список комнат в подключении Home Assistant.",
                )?;
                ids = match &mr.id {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => return Err("Неверный номер комнаты на карте пылесоса.".into()),
                };
            }
            let target_entity = r.entity.clone();
            if !valid_entity(&target_entity) {
                return Err("Неверный entity_id".into());
            }
            let e = find(&target_entity)
                .ok_or("Устройство или сценарий Home Assistant не найден. Обнови подключение.")?;
            if e.state == "unavailable" {
                return Err(format!("Устройство «{}» сейчас недоступно.", e.name()));
            }
            let domain = target_entity.split('.').next().unwrap_or("");
            let mut data = json!({"entity_id": target_entity});
            let service = match domain {
                "script" => {
                    if let Some(vars) = r.service_data.as_object()
                        && !vars.is_empty()
                    {
                        data["variables"] = Value::Object(vars.clone());
                    }
                    "turn_on"
                }
                "notify" | "text" => {
                    if ids.is_empty() {
                        return Err("У комнаты не указаны номера зон на карте пылесоса.".into());
                    }
                    let value = format!("'{}'", ids.replace('\'', "''"));
                    if domain == "notify" {
                        data["message"] = value.into();
                        "send_message"
                    } else {
                        data["value"] = value.into();
                        "set_value"
                    }
                }
                _ => {
                    return Err(
                        "Для комнаты нужен сценарий уборки или действие пылесоса из Home Assistant."
                            .into(),
                    );
                }
            };
            let requested = jiff::Timestamp::now();
            self.service(domain, service, data)
                .await
                .map_err(|e| format!("Команда не выполнена: {e}"))?;
            self.cache.lock().unwrap().fetched = None;
            if !result_entity.is_empty() {
                let wait = async {
                    loop {
                        if !result_vacuum.is_empty()
                            && let Ok(robot) = self.state(&result_vacuum).await
                            && robot.state == "cleaning"
                            && robot
                                .last_updated
                                .parse::<jiff::Timestamp>()
                                .is_ok_and(|t| t > requested)
                        {
                            return Some(format!(
                                "Пылесос начал уборку по команде для комнаты «{room_label}»."
                            ));
                        }
                        if let Ok(result) = self.state(&result_entity).await
                            && result.newer_than(requested)
                        {
                            let ack: Value =
                                serde_json::from_str(&result.state).unwrap_or_default();
                            if let Some(code) = ack["code"].as_i64() {
                                return Some(if code == 0 {
                                    format!(
                                        "Пылесос подтвердил команду уборки комнаты «{room_label}»."
                                    )
                                } else {
                                    format!(
                                        "Пылесос отклонил уборку комнаты «{room_label}», код {code}."
                                    )
                                });
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                };
                if let Ok(Some(result)) = tokio::time::timeout(Duration::from_secs(6), wait).await
                {
                    return Ok(result);
                }
            }
            return Ok(format!(
                "Команда уборки комнаты «{room_label}» передана. Жду подтверждения от пылесоса."
            ));
        }

        // Multiple rooms
        let all_same_xiaomi = resolved
            .iter()
            .all(|r| r.entity == resolved[0].entity && matches!(r.entity.split('.').next(), Some("notify" | "text")));
        if all_same_xiaomi {
            let mut combined_ids = Vec::new();
            for r in &resolved {
                let mut id = r.room_ids.clone();
                if !r.info_entity.is_empty()
                    && let Some(map) = find(&r.info_entity).and_then(rooms::parse_rooms)
                    && let Some(mr) = map.rooms.iter().find(|v| v.name == r.info_room)
                {
                    id = match &mr.id {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => id,
                    };
                }
                if id.is_empty() {
                    return Err("У одной из комнат не указан номер зоны на карте пылесоса.".into());
                }
                combined_ids.push(id);
            }
            let target_entity = &resolved[0].entity;
            let domain = target_entity.split('.').next().unwrap_or("");
            let value = format!("'{}'", combined_ids.join(",").replace('\'', "''"));
            let mut data = json!({"entity_id": target_entity});
            let svc = if domain == "notify" {
                data["message"] = value.into();
                "send_message"
            } else {
                data["value"] = value.into();
                "set_value"
            };
            self.service(domain, svc, data)
                .await
                .map_err(|e| format!("Команда не выполнена: {e}"))?;
            self.cache.lock().unwrap().fetched = None;
            let names: Vec<&str> = resolved.iter().map(|r| r.name.as_str()).collect();
            return Ok(format!(
                "Пылесос получил команду уборки комнат: {}.",
                names.join(", ")
            ));
        }

        for r in &resolved {
            let domain = r.entity.split('.').next().unwrap_or("");
            if domain != "script" {
                return Err("Несовместимые типы действий уборки для выбранных комнат.".into());
            }
            let mut data = json!({"entity_id": r.entity});
            if let Some(vars) = r.service_data.as_object()
                && !vars.is_empty()
            {
                data["variables"] = Value::Object(vars.clone());
            }
            self.service("script", "turn_on", data)
                .await
                .map_err(|e| format!("Команда не выполнена: {e}"))?;
        }
        self.cache.lock().unwrap().fetched = None;
        let names: Vec<&str> = resolved.iter().map(|r| r.name.as_str()).collect();
        Ok(format!(
            "Команда уборки комнат ({}) передана в Home Assistant.",
            names.join(", ")
        ))
    }

    /// «Свет в комнате» по нашему пониманию света: настенные клавиши без комнаты в HA,
    /// ручные комнаты и типы со страницы «Умный дом», без дисплеев и подсветок приборов.
    /// None — в комнате нет света, пусть решает сам HA по area_id.
    async fn area_lights(&self, area_id: &str, area_name: &str, action: &str) -> Result<Option<String>, String> {
        let entities = self.catalog(false).await?;
        let targets: Vec<&Entity> = {
            let st = self.ws.state.read().unwrap();
            entities
                .iter()
                .filter(|e| {
                    !self.is_excluded(e)
                        && fast::is_lighting(e)
                        && self.area_of(&st, &e.entity_id).is_some_and(|a| a.area_id == area_id)
                })
                .collect()
        };
        let targets = fast::prefer_main_light(targets, action != "turn_off");
        if targets.is_empty() {
            return Ok(None);
        }
        let mut by_domain: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for e in &targets {
            by_domain.entry(e.domain()).or_default().push(e.entity_id.as_str());
        }
        for (domain, ids) in by_domain {
            self.service(domain, action, json!({"entity_id": ids}))
                .await
                .map_err(|e| format!("Команда не выполнена: {e}"))?;
        }
        self.cache.lock().unwrap().fetched = None;
        let names: Vec<&str> = targets.iter().map(|e| e.name()).collect();
        Ok(Some(format!("Свет в комнате «{area_name}»: {} ({action}).", names.join(", "))))
    }

    async fn action_search(
        &self,
        a: &serde_json::Map<String, Value>,
    ) -> Result<String, String> {
        let query = a.get("query").and_then(Value::as_str).unwrap_or("").trim();
        let domain_filter = a.get("domain").and_then(Value::as_str).unwrap_or("").trim();
        let area_filter = a.get("area").and_then(Value::as_str).unwrap_or("").trim();
        let target_area_id = if !area_filter.is_empty() {
            self.resolve_area_id(area_filter)
        } else {
            None
        };
        let entities = self.catalog(false).await?;
        let q_norm = norm(query);
        let q_stems = stems(query);
        let st = self.ws.state.read().unwrap();

        let mut hits: Vec<String> = Vec::new();
        for e in &entities {
            if self.is_excluded(e) {
                continue;
            }
            if !domain_filter.is_empty() && e.domain() != domain_filter {
                continue;
            }
            let area = self.area_of(&st, &e.entity_id);
            if !area_filter.is_empty() {
                let area_hit = area.is_some_and(|ar| {
                    target_area_id.as_deref() == Some(ar.area_id.as_str())
                        || norm(&ar.name).contains(&norm(area_filter))
                });
                if !area_hit {
                    continue;
                }
            }
            if !q_norm.is_empty() {
                let area_name = area.map(|ar| ar.name.as_str()).unwrap_or("");
                let alias_hit = self.cfg.aliases.iter().any(|al| {
                    al.entity_id == e.entity_id
                        && (norm(&al.name).contains(&q_norm)
                            || (!q_stems.is_empty() && subset_stems(&q_stems, &stems(&al.name))))
                });
                let text_hit = e.entity_id.to_lowercase().contains(&q_norm)
                    || norm(e.name()).contains(&q_norm)
                    || norm(area_name).contains(&q_norm)
                    || (!q_stems.is_empty()
                        && (subset_stems(&q_stems, &stems(e.name()))
                            || (!area_name.is_empty()
                                && subset_stems(&q_stems, &stems(area_name)))));
                if !alias_hit && !text_hit {
                    continue;
                }
            }
            let area_tag = area
                .map(|ar| format!(" [{}]", ar.name))
                .unwrap_or_default();
            hits.push(format!(
                "{} «{}»{area_tag}: {}",
                e.entity_id,
                e.name(),
                e.state_description()
            ));
            if hits.len() >= 25 {
                break;
            }
        }
        if hits.is_empty() {
            Ok("Ничего не найдено в Home Assistant.".into())
        } else {
            Ok(hits.join("\n"))
        }
    }

    async fn action_get_state(&self, entity_id: &str) -> Result<String, String> {
        if !valid_entity(entity_id) {
            return Err("Укажи корректный entity_id.".into());
        }
        let e = self.state(entity_id).await?;
        let area_tag = self
            .area_name_for(entity_id)
            .map(|a| format!(" (комната: {a})"))
            .unwrap_or_default();
        let attrs = serde_json::to_string(&filter_attributes(&e.attributes)).unwrap_or_default();
        Ok(format!(
            "{} «{}»{area_tag}: {} (обновлено: {})\nАтрибуты: {}",
            e.entity_id,
            e.name(),
            e.state_description(),
            e.last_updated,
            clip_str(&attrs, 2800)
        ))
    }

    async fn action_history(
        &self,
        a: &serde_json::Map<String, Value>,
    ) -> Result<String, String> {
        let entity_id = a.get("entity_id").and_then(Value::as_str).unwrap_or("").trim();
        if !valid_entity(entity_id) {
            return Err("Укажи корректный entity_id для history.".into());
        }
        let hours = a
            .get("hours")
            .and_then(Value::as_f64)
            .unwrap_or(24.0)
            .clamp(0.1, 168.0);
        let now_s = jiff::Timestamp::now().as_second();
        let start_s = now_s.saturating_sub((hours * 3600.0).round() as i64);
        let start_ts = jiff::Timestamp::from_second(start_s)
            .unwrap_or_else(|_| jiff::Timestamp::now())
            .to_string();
        let path = format!(
            "history/period/{}?filter_entity_id={entity_id}&minimal_response&no_attributes",
            encode_iso_for_query(&start_ts)
        );
        let val = self.request(reqwest::Method::GET, &path, None).await?;
        let points = val
            .as_array()
            .and_then(|outer| outer.first())
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if points.is_empty() {
            return Ok(format!(
                "За последние {hours:.0} ч записей истории для {entity_id} нет."
            ));
        }
        let nums: Vec<f64> = points
            .iter()
            .filter_map(|p| p["state"].as_str()?.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .collect();
        if nums.len() >= 2 && nums.len() * 2 >= points.len() {
            let min = nums.iter().copied().fold(f64::INFINITY, f64::min);
            let max = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let avg = nums.iter().sum::<f64>() / nums.len() as f64;
            let first = nums.first().copied().unwrap_or(0.0);
            let last = nums.last().copied().unwrap_or(0.0);
            return Ok(format!(
                "История {entity_id} за {hours:.1} ч ({} точек): сейчас {last:.2}, начало {first:.2}, мин {min:.2}, макс {max:.2}, среднее {avg:.2}.",
                nums.len()
            ));
        }
        let mut transitions: Vec<String> = Vec::new();
        let mut prev: Option<&str> = None;
        for p in &points {
            let st = p["state"].as_str().unwrap_or("?");
            if prev != Some(st) {
                let ts = p["last_changed"]
                    .as_str()
                    .or_else(|| p["last_updated"].as_str())
                    .unwrap_or("");
                let short_ts = ts.get(..19).unwrap_or(ts).replace('T', " ");
                transitions.push(format!("{} @ {short_ts}Z", state_text(st)));
                prev = Some(st);
            }
        }
        let total = transitions.len();
        let recent: Vec<String> = transitions.into_iter().rev().take(8).collect();
        Ok(format!(
            "История {entity_id} за {hours:.1} ч (изменений: {total}, от новых к старым): {}",
            recent.join("; ")
        ))
    }

    async fn action_render_template(&self, template: &str) -> Result<String, String> {
        if template.is_empty() {
            return Err("Укажи шаблон template.".into());
        }
        if template.len() > 4096 {
            return Err("Шаблон слишком длинный (максимум 4096 байт).".into());
        }
        let out = self
            .request_text(
                reqwest::Method::POST,
                "template",
                Some(json!({"template": template})),
            )
            .await?;
        let clean = out.trim();
        if clean.is_empty() {
            Ok("Шаблон вернул пустой результат.".into())
        } else {
            Ok(clip_str(clean, 3000))
        }
    }

    fn validate_service_entity_id(&self, raw: &Value) -> Result<(), String> {
        let check_one = |id: &str| -> Result<(), String> {
            let trimmed = id.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("all")
                || !valid_entity(trimmed)
            {
                return Err("Неверный entity_id.".into());
            }
            if self.is_entity_excluded(trimmed) {
                return Err(format!("Сущность {trimmed} исключена из доступа."));
            }
            Ok(())
        };
        match raw {
            Value::String(s) => {
                if s.trim().is_empty() {
                    return Err("Неверный entity_id.".into());
                }
                for part in s.split(',') {
                    check_one(part)?;
                }
                Ok(())
            }
            Value::Array(arr) => {
                if arr.is_empty() {
                    return Err("Неверный entity_id.".into());
                }
                for v in arr {
                    let Some(s) = v.as_str() else {
                        return Err("Неверный entity_id.".into());
                    };
                    check_one(s)?;
                }
                Ok(())
            }
            _ => Err("Неверный entity_id.".into()),
        }
    }

    async fn action_call_service(
        &self,
        a: &serde_json::Map<String, Value>,
    ) -> Result<String, String> {
        let svc_raw = a.get("service").and_then(Value::as_str).unwrap_or("").trim();
        let Some((domain, svc)) = svc_raw.split_once('.') else {
            return Err("Укажи сервис в формате domain.service.".into());
        };
        if !valid_entity(svc_raw) {
            return Err("Неверное имя сервиса Home Assistant.".into());
        }
        if is_blocked_service(domain, svc) {
            return Err(format!("Вызов системного сервиса {svc_raw} запрещён."));
        }
        let mut payload = a
            .get("data")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(eid_val) = a.get("entity_id").filter(|v| !v.is_null()) {
            match eid_val.as_str() {
                Some(s) => {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        payload.insert("entity_id".into(), json!(trimmed));
                    }
                }
                None => {
                    payload.insert("entity_id".into(), eid_val.clone());
                }
            }
        }
        if let Some(eid_val) = payload.get("entity_id") {
            self.validate_service_entity_id(eid_val)?;
        }
        if let Some(area) = a
            .get("area")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some(area_id) = self.resolve_area_id(area) else {
                return Err(format!("Не найдена комната «{area}»."));
            };
            payload.insert("area_id".into(), json!(area_id));
        }
        let wants_resp = a
            .get("return_response")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.cache.lock().unwrap().fetched = None;
        if wants_resp {
            let resp = self
                .service_with_response(domain, svc, Value::Object(payload))
                .await
                .map_err(|e| format!("Команда не выполнена: {e}"))?;
            let txt = serde_json::to_string(&resp).unwrap_or_default();
            Ok(format!("Сервис {svc_raw} ответил: {}", clip_str(&txt, 2800)))
        } else {
            self.service(domain, svc, Value::Object(payload))
                .await
                .map_err(|e| format!("Команда не выполнена: {e}"))?;
            Ok(format!("Сервис {svc_raw} выполнен."))
        }
    }

    async fn action_batch(
        &self,
        a: &serde_json::Map<String, Value>,
    ) -> Result<String, String> {
        let items = a
            .get("actions")
            .and_then(Value::as_array)
            .ok_or("Укажи массив actions для batch.")?;
        if items.is_empty() || items.len() > 10 {
            return Err("В batch можно передать от 1 до 10 действий.".into());
        }
        for item in items {
            if item.get("action").and_then(Value::as_str) == Some("batch") {
                return Err("Вложенный batch не поддерживается.".into());
            }
        }
        let futs = items.iter().map(|item| self.control(item.clone()));
        let results: Vec<String> = futures_util::future::join_all(futs)
            .await
            .into_iter()
            .enumerate()
            .map(|(idx, res)| format!("{}. {res}", idx + 1))
            .collect();
        Ok(clip_str(&results.join("\n"), 3000))
    }
}
