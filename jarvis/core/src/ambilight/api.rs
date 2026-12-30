use super::*;

pub(super) fn merge(base: &Settings, patch: &Value, music_only: bool) -> Result<Settings, String> {
    let mut v = json!(base);
    for (key, value) in patch.as_object().ok_or("Укажите настройки")? {
        if v.get(key).is_none()
            || music_only
                && !matches!(
                    key.as_str(),
                    "music_shape"
                        | "music_motion"
                        | "music_anim_colors"
                        | "music_speed"
                        | "music_sensitivity"
                        | "music_sync"
                        | "music_react"
                        | "music_smooth"
                        | "brightness"
                )
        {
            return Err("Неизвестный параметр".into());
        }
        v[key] = value.clone();
    }
    // Power-on resumes the saved scene, except when it has no light to resume.
    // An explicitly supplied scene (including "off") always wins.
    if base.scene == "off"
        && patch.get("scene").is_none()
        && patch.get("enabled").and_then(Value::as_bool) == Some(true)
    {
        v["scene"] = json!("candle");
    }
    Settings::parse(&v)
}
impl Runtime {
    pub(crate) fn values(&self) -> Value {
        json!({"enabled":true,"running":true,"values":*self.snapshot().saved})
    }
    pub(crate) fn update(&self, patch: &Value) -> Result<Value, String> {
        let store = self.store.lock().map_err(|_| "Хранилище недоступно")?;
        let mut state = (*self.snapshot()).clone();
        let saved = merge(&state.saved, patch, false)?;
        store.save(&saved)?;
        if !saved.enabled || saved.scene == "off" {
            state.preview = None;
        }
        let response = json!({"values":saved});
        state.saved = Arc::new(saved);
        self.publish(state);
        Ok(response)
    }
    pub(crate) fn action(&self, op: &str, params: &Value) -> Result<Value, String> {
        // The old power/status buttons also sent an empty action envelope.
        if matches!(op, "status" | "on" | "off") && params == &json!({}) {
            return self.button(op);
        }
        if params["step"] != "data" {
            return Err("Ожидается step=data".into());
        }
        let text = params["value"]
            .as_str()
            .filter(|s| s.len() <= 1024)
            .ok_or("Некорректные данные")?;
        let data: Value = serde_json::from_str(text).map_err(|_| "Некорректный JSON")?;
        if !data.is_object() {
            return Err("Ожидается объект".into());
        }
        if matches!(op, "status" | "on" | "off") {
            return self.button(op);
        }
        if op == "music-meter" {
            if data != json!({}) {
                return Err("Ожидается пустой объект".into());
            }
            let state = self.snapshot();
            let sample = self.fresh(&state);
            let audio = sample.map(|s| s.audio).unwrap_or_default();
            let playing = audio.available && audio.playing;
            let signal = if playing {
                &audio
            } else {
                &Spectrum::default()
            };
            let mut meter = json!({"available":audio.available,"playing":playing,"kick":signal.kick,"level":signal.level});
            if !signal.missing_beat_count {
                meter["beat_count"] = signal.beat_count.into();
            }
            return Ok(json!({"message":meter.to_string()}));
        }
        let store = self.store.lock().map_err(|_| "Хранилище недоступно")?;
        let mut state = (*self.snapshot()).clone();
        if op.starts_with("preset-") {
            return preset(&store, &state.saved, op, &data)
                .map(|message| json!({"message":message}));
        }
        let id = data["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or("Укажите id")?;
        if !state.saved.enabled || state.saved.scene == "off" {
            return Err("Подсветка выключена".into());
        }
        if state.active().is_some_and(|p| p.id != id) {
            return Err("Предпросмотр уже занят".into());
        }
        let msg = match op {
            "preview-start" => {
                let silent = match data["mode"].as_str() {
                    Some("silent") => true,
                    Some("music") => false,
                    _ => return Err("Некорректный режим".into()),
                };
                let mut settings = merge(&state.saved, &data["settings"], true)?;
                settings.scene = "music".into();
                settings.auto_music = false;
                if silent {
                    settings.music_react = 0.;
                    settings.idle_scene = "music".into();
                    if settings.music_shape == "legacy" {
                        settings.music_shape = "gradient".into();
                    }
                }
                state.preview = Some(Preview {
                    id: id.into(),
                    silent,
                    settings: Arc::new(settings),
                    deadline: Instant::now() + TTL,
                });
                "Предпросмотр принят; вывод не подтверждён. Проверьте статус."
            }
            "preview-stop" | "preview-heartbeat" => {
                let mut p = state.active().cloned().ok_or("Предпросмотр не найден")?;
                p.deadline = Instant::now() + TTL;
                state.preview = (op != "preview-stop").then_some(p);
                "OK"
            }
            _ => return Err("Неизвестное действие".into()),
        };
        self.publish(state);
        Ok(json!({"message":msg}))
    }
}
pub(super) fn preset_name(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .filter(|s| {
            !s.trim().is_empty()
                && s.len() <= 80
                && !matches!(*s, "." | "..")
                && !s.contains(['/', '\\'])
                && !s.chars().any(char::is_control)
        })
        .ok_or_else(|| "Некорректное имя".into())
}
fn preset(
    store: &store::Store,
    settings: &Settings,
    op: &str,
    data: &Value,
) -> Result<String, String> {
    let mut all = store.presets()?;
    let map = all.as_object_mut().ok_or("Повреждён файл пресетов")?;
    if op == "preset-list" && data.get("name").is_none() {
        let offset = match data.get("offset") {
            None => 0,
            Some(n) => n
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or("Некорректное смещение")?,
        };
        let mut names: Vec<_> = map.keys().skip(offset).take(4).collect();
        loop {
            let next = offset.saturating_add(names.len());
            let more = next < map.len();
            let page=json!({"names":names,"next_offset":more.then_some(next),"status":if more{"more"}else{"complete"}}).to_string();
            if page.len() <= 500 {
                return Ok(page);
            }
            names.pop();
        }
    }
    let name = preset_name(&data["name"])?;
    let message = match op {
        "preset-list" => {
            let selected = map.get(name).ok_or("Пресет не найден")?;
            merge(settings, selected, true)?;
            return Ok(selected.to_string());
        }
        "preset-save" => {
            if map.contains_key(name) {
                return Err("Пресет уже существует".into());
            }
            let fields = &data["settings"];
            merge(settings, fields, true)?;
            if fields.to_string().chars().count() > 500 {
                return Err("Пресет слишком велик для панели".into());
            }
            map.insert(name.into(), fields.clone());
            "Пресет сохранён"
        }
        "preset-delete" => {
            map.remove(name).ok_or("Пресет не найден")?;
            "Пресет удалён"
        }
        "preset-rename" => {
            let new = preset_name(&data["new_name"])?;
            if map.contains_key(new) {
                return Err("Пресет уже существует".into());
            }
            let selected = map.remove(name).ok_or("Пресет не найден")?;
            map.insert(new.into(), selected);
            "Пресет переименован"
        }
        _ => return Err("Неизвестное действие".into()),
    };
    store.save_presets(&all)?;
    Ok(message.into())
}
impl Runtime {
    fn fresh(&self, state: &Snapshot) -> Option<Sample> {
        self.sample
            .lock()
            .unwrap()
            .as_ref()
            .filter(|s| {
                s.at.elapsed() <= Duration::from_millis(200)
                    && !state
                        .preview
                        .as_ref()
                        .is_some_and(|p| p.deadline <= Instant::now() && s.at <= p.deadline)
            })
            .cloned()
    }
    fn button(&self, op: &str) -> Result<Value, String> {
        if op == "status" {
            return Ok(json!({"message":self.status()}));
        }
        self.update(&json!({"enabled":op=="on"}))?;
        Ok(
            json!({"message":"Настройки применены; предпросмотр доступен. Аппаратный вывод ещё не подтверждён."}),
        )
    }
    fn status(&self) -> String {
        let state = self.snapshot();
        let (s, _) = state.current();
        if !s.enabled || s.scene == "off" {
            return "Подсветка выключена.".into();
        }
        let sample = self.fresh(&state);
        let mut text = if let Some(frame) = sample.as_ref().filter(|f| f.output) {
            let scene = s.effective_scene(&frame.audio);
            let mut text = format!("Подсветка включена · {}", scene_name(scene));
            if scene == "music" && s.scene != "music" && s.auto_music {
                text.push_str(" (сама включилась под музыку)");
            }
            let idle = if s.scene == "music" {
                &s.idle_scene
            } else {
                &s.scene
            };
            text.push_str(&format!(
                "\nПосле паузы или остановки: {}\nЯркость {}% · {} кадров/с",
                scene_name(idle),
                (s.brightness * 100.).round(),
                s.fps
            ));
            text
        } else {
            "Подсветка включена, но ядро пока не подтверждает вывод кадров.".into()
        };
        if let Some(reason) = sample.as_ref().and_then(|f| f.error.as_deref()) {
            text.push_str(&format!("\nПричина: {reason}"));
        }
        if state.active().is_some_and(|p| !p.silent)
            && !sample.is_some_and(|f| f.audio.available && f.audio.playing)
        {
            text.push_str("\nПредпросмотр ожидает воспроизведения музыки.");
        }
        text.chars().take(480).collect()
    }
}
fn scene_name(name: &str) -> &'static str {
    match name {
        "static" => "свой цвет",
        "palette" => "палитра",
        "candle" => "свеча",
        "breathe" => "дыхание",
        "flow" => "поток цветов",
        "night" => "ночник",
        "music" => "светомузыка",
        _ => "выключено",
    }
}
