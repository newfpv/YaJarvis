use super::*;

pub(super) fn merge(base: &Settings, patch: &Value) -> Result<Settings, String> {
    let mut v = json!(base);
    for (key, value) in patch.as_object().ok_or("Укажите настройки")? {
        if v.get(key).is_none() {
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
        json!({"enabled":true,"running":true,"values":*self.snapshot()})
    }
    pub(crate) fn update(&self, patch: &Value) -> Result<Value, String> {
        let store = self.store.lock().map_err(|_| "Хранилище недоступно")?;
        let saved = merge(&self.snapshot(), patch)?;
        store.save(&saved)?;
        let response = json!({"values":saved});
        self.publish(Arc::new(saved));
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
        Err("Неизвестное действие".into())
    }

    fn button(&self, op: &str) -> Result<Value, String> {
        if op == "status" {
            return Ok(json!({"message":self.status()}));
        }
        self.update(&json!({"enabled":op=="on"}))?;
        Ok(json!({"message":"Настройки применены. Аппаратный вывод ещё не подтверждён."}))
    }
    fn status(&self) -> String {
        let s = self.snapshot();
        if !s.enabled || s.scene == "off" {
            return "Подсветка выключена.".into();
        }
        let sample = self
            .sample
            .lock()
            .unwrap()
            .as_ref()
            .filter(|f| f.at.elapsed() <= SAMPLE_TTL && Arc::ptr_eq(&f.settings, &s))
            .cloned();
        let mut text = if sample.as_ref().is_some_and(|f| f.output) {
            format!(
                "Подсветка включена · {}\nЯркость {}%",
                scene_name(&s.scene),
                (s.brightness * 100.).round()
            )
        } else {
            "Подсветка включена, но ядро пока не подтверждает вывод кадров.".into()
        };
        if let Some(reason) = sample.as_ref().and_then(|f| f.error.as_deref()) {
            text.push_str(&format!("\nПричина: {reason}"));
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
        "music" => "переливы под музыку",
        "spectrum" => "спектр",
        "aurora" => "сияние",
        "sunset" => "закат",
        "warm" => "тёплый",
        _ => "выключено",
    }
}
