use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// Модели, у которых поиск Google не пускают на этом тарифе. На бесплатном ключе новые живые
/// модели (3.8 Live, 3.1 Flash Live) с googleSearch сразу отвечают «exceeded your current quota»,
/// а без поиска работают. Тогда разговор открываем без поиска и не считаем ключ исчерпанным.
static SEARCH_BLOCKED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
const SEARCH_RETRY: Duration = Duration::from_secs(12 * 3600);

pub(crate) fn search_blocked(model: &str) -> bool {
    SEARCH_BLOCKED.lock().unwrap().get(model).is_some_and(|at| at.elapsed() < SEARCH_RETRY)
}

pub(crate) fn block_search(model: &str) {
    SEARCH_BLOCKED.lock().unwrap().insert(model.to_string(), Instant::now());
    log::info!("Gemini: на {model} поиск в интернете недоступен по квоте — отвечаю без него (YouTube, музыка и дом работают)");
}

/// Сколько подсказок языка убрать из setup для модели: 0 — ни одной, 1 — язык голоса, 2 — и язык расшифровки.
/// Список кодов у Gemini Live не описан: незнакомый код закрывает сессию, и тогда разговор открываем без него.
static LANGUAGE_RELAXED: LazyLock<Mutex<HashMap<String, u8>>> = LazyLock::new(Mutex::default);

/// Отказ из-за кода языка (а не ключа, квоты или сети).
pub(crate) fn is_language_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    !m.contains("api key") && (m.contains("language") || m.contains("invalid argument"))
}

/// Убрать следующую подсказку языка для модели. `false` — убирать больше нечего.
pub(crate) fn relax_language(model: &str, language: &str) -> bool {
    if language_code(language).is_none() {
        return false;
    }
    let mut relaxed = LANGUAGE_RELAXED.lock().unwrap();
    let level = relaxed.entry(format!("{model}/{language}")).or_default();
    // У моделей без каталога голосов язык голоса и так не передаём.
    let next = if *level == 0 && has_voice_catalog(model) { 1 } else { 2 };
    if *level >= next {
        return false;
    }
    *level = next;
    log::warn!(
        "Gemini: {model} не принял код языка «{language}» — открываю разговор без {}",
        if next == 1 { "языка голоса" } else { "подсказки языка" }
    );
    true
}

fn language_code(language: &str) -> Option<&'static str> {
    match language {
        "ru" => Some("ru-RU"),
        "en" => Some("en-US"),
        "uk" => Some("uk-UA"),
        "kk" => Some("kk-KZ"),
        _ => None,
    }
}

/// Отказ по квоте/тарифу (а не сеть или ключ).
pub(crate) fn is_quota_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("exceeded your current quota") || m.contains("resource_exhausted") || m.contains("check your plan")
}

pub(crate) fn text_body(contents: &[Value], instructions: &str, defs: &[Value], web_search: bool) -> Value {
    let mut body = json!({"contents": contents, "systemInstruction": {"parts": [{"text": instructions}]}});
    let functions = declarations(defs);
    // generateContent требует этот флаг только при совмещении поиска с вызовами функций.
    if web_search && !functions.is_empty() {
        body["toolConfig"] = json!({"includeServerSideToolInvocations": true});
    }
    let mut tools = Vec::new();
    if !functions.is_empty() {
        tools.push(json!({"functionDeclarations": functions}));
    }
    if web_search {
        tools.push(json!({"googleSearch": {}}));
    }
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    body
}

/// Настройка глубины размышлений для `generateContent` с учётом ограничений конкретной модели Gemini.
/// Для моделей без поддержки `minimal` (например `gemini-3.8-flash` и Gemini 4) опускаем до `LOW`.
pub(crate) fn thinking_config_for_model(model: &str, configured: &str) -> Option<Value> {
    let raw = configured.trim().to_ascii_lowercase();
    if raw == "auto" {
        return None;
    }
    let level = if raw.is_empty() { "minimal" } else { raw.as_str() };
    if !matches!(level, "minimal" | "low" | "medium" | "high" | "xhigh") {
        return None;
    }
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("gemini-3.6-flash")
        || m.starts_with("gemini-3.5-flash")
        || m.starts_with("gemini-3.1-flash-lite")
        || m.starts_with("gemini-3-flash")
        || m.starts_with("gemini-robotics-er-2")
    {
        let mapped = match level {
            "minimal" => "MINIMAL",
            "low" => "LOW",
            "medium" => "MEDIUM",
            _ => "HIGH",
        };
        return Some(json!({ "thinkingLevel": mapped }));
    }
    if m.starts_with("gemini-4-neon") || m.starts_with("gemini-4-hydrogen") {
        let mapped = match level {
            "minimal" | "low" => "LOW",
            "medium" => "MEDIUM",
            "high" => "HIGH",
            _ => "XHIGH",
        };
        return Some(json!({ "thinkingLevel": mapped }));
    }
    if m.starts_with("gemini-3-pro") {
        let mapped = match level {
            "minimal" | "low" => "LOW",
            _ => "HIGH",
        };
        return Some(json!({ "thinkingLevel": mapped }));
    }
    if m.starts_with("gemini-3") || m.starts_with("gemini-4") {
        let mapped = match level {
            "minimal" | "low" => "LOW",
            "medium" => "MEDIUM",
            _ => "HIGH",
        };
        return Some(json!({ "thinkingLevel": mapped }));
    }
    if m.starts_with("gemini-2.5-flash") {
        let budget = match level {
            "minimal" => 0,
            "low" => 1024,
            "medium" => 8192,
            _ => 24576,
        };
        return Some(json!({ "thinkingBudget": budget }));
    }
    if m.starts_with("gemini-2.5-pro") {
        let budget = match level {
            "minimal" | "low" => 1024,
            "medium" => 8192,
            _ => 24576,
        };
        return Some(json!({ "thinkingBudget": budget }));
    }
    None
}

/// Устанавливает или снимает `generationConfig.thinkingConfig` под конкретную модель,
/// чтобы при переходе на резервную модель в `llm.rs` не оставался чужой параметр.
pub(crate) fn apply_thinking(body: &mut Value, model: &str, configured: &str) {
    let Some(obj) = body.as_object_mut() else { return };
    if let Some(gen_cfg) = obj.get_mut("generationConfig").and_then(Value::as_object_mut) {
        gen_cfg.remove("thinkingConfig");
        if gen_cfg.is_empty() {
            obj.remove("generationConfig");
        }
    }
    if let Some(cfg) = thinking_config_for_model(model, configured) {
        let gen_cfg = obj
            .entry("generationConfig")
            .or_insert_with(|| json!({}));
        if let Some(gen_obj) = gen_cfg.as_object_mut() {
            gen_obj.insert("thinkingConfig".into(), cfg);
        }
    }
}

/// Убрать googleSearch из списка инструментов запроса, оставив функции (YouTube, дом и т. д.).
pub(crate) fn strip_search(body: &mut Value) -> bool {
    let Some(body) = body.as_object_mut() else { return false };
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else { return false };
    let before = tools.len();
    tools.retain(|t| t.get("googleSearch").is_none());
    if tools.len() == before {
        return false;
    }
    if tools.is_empty() {
        body.remove("tools");
    }
    if let Some(config) = body.get_mut("toolConfig").and_then(Value::as_object_mut) {
        config.remove("includeServerSideToolInvocations");
        if config.is_empty() {
            body.remove("toolConfig");
        }
    }
    true
}

pub(crate) fn declarations(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .filter(|tool| tool["type"] == "function")
        .map(|tool| {
            let mut declaration = json!({"name": tool["name"], "description": tool["description"]});
            if let Some(schema) = tool.get("parameters").filter(|schema| schema.is_object()) {
                // Gemini's typed `parameters` field rejects JSON Schema keywords such as
                // additionalProperties. Keep the original schemas in its JSON Schema field.
                declaration["parametersJsonSchema"] = schema.clone();
            }
            declaration
        })
        .collect()
}

/// Модели с большим каталогом голосов (в том числе русскими «ru-ru-…»). Старые живые модели
/// знают только 30 классических голосов, а незнакомое имя молча меняют на свой голос по умолчанию.
pub(crate) fn has_voice_catalog(model: &str) -> bool {
    model == "gemini-live-1" || model.starts_with("gemini-4")
}

/// Голос из каталога Gemini (у классических в имени нет дефиса).
pub(crate) fn is_catalog_voice(voice: &str) -> bool {
    voice.contains('-')
}

/// Голос для модели. На старых моделях — запасной голос профиля, а без него голос каталога
/// заменяем похожим классическим.
pub(crate) fn voice_for_model<'a>(model: &str, voice: &'a str, fallback: &'a str) -> &'a str {
    if has_voice_catalog(model) {
        voice
    } else if !fallback.trim().is_empty() && !is_catalog_voice(fallback) {
        fallback.trim()
    } else if !is_catalog_voice(voice) {
        voice
    } else if voice.contains("podcaster") {
        "Sulafat"
    } else {
        "Charon"
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn live_setup(model: &str, voice: &str, fallback_voice: &str, instructions: &str, language: &str, tools: &[Value], web_search: bool) -> Value {
    let voice = voice_for_model(model, voice, fallback_voice);
    let mut setup = json!({
        "model": format!("models/{model}"),
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice}}}
        },
        "systemInstruction": {"parts": [{"text": instructions}]},
        "realtimeInputConfig": {
            "automaticActivityDetection": {
                // Короткие ответы («да», «нет», «стоп») иначе не засчитываются как речь.
                "startOfSpeechSensitivity": "START_SENSITIVITY_HIGH",
                // Сохраняем начало вопроса, когда VAD слышит голос только после остановки динамика.
                "prefixPaddingMs": 300,
                "endOfSpeechSensitivity": "END_SENSITIVITY_LOW",
                "silenceDurationMs": 750
            }
        },
        "inputAudioTranscription": {},
        "outputAudioTranscription": {}
    });
    let relaxed = LANGUAGE_RELAXED.lock().unwrap().get(&format!("{model}/{language}")).copied().unwrap_or(0);
    if let Some(code) = language_code(language).filter(|_| relaxed < 2) {
        setup["inputAudioTranscription"]["languageCodes"] = json!([code]);
        // Gemini 4 без кода языка настраивает голос на американский английский и даёт акцент.
        if has_voice_catalog(model) && relaxed < 1 {
            setup["generationConfig"]["speechConfig"]["languageCode"] = json!(code);
        }
    }
    let functions = declarations(tools);
    let mut enabled = Vec::new();
    if !functions.is_empty() {
        enabled.push(json!({"functionDeclarations": functions}));
    }
    if web_search {
        enabled.push(json!({"googleSearch": {}}));
    }
    if !enabled.is_empty() {
        setup["tools"] = json!(enabled);
    }
    json!({"setup": setup})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_combines_search_and_functions_and_can_retry_without_search() {
        let defs = [json!({"type": "function", "name": "get_time", "description": "Time"})];
        let mut body = text_body(&[], "test", &defs, true);
        assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "get_time");
        assert_eq!(body["tools"][1], json!({"googleSearch": {}}));
        assert_eq!(body["toolConfig"]["includeServerSideToolInvocations"], true);

        assert!(strip_search(&mut body));
        assert_eq!(body, text_body(&[], "test", &defs, false));
        assert!(body.get("toolConfig").is_none());
        assert!(!strip_search(&mut body));
    }

    #[test]
    fn text_omits_tool_config_without_functions() {
        let mut body = text_body(&[], "test", &[json!({"type": "web_search"})], true);
        assert_eq!(body["tools"], json!([{"googleSearch": {}}]));
        assert!(body.get("toolConfig").is_none());
        assert!(strip_search(&mut body));
        assert!(body.get("tools").is_none());
        assert_eq!(body, text_body(&[], "test", &[], false));
    }

    #[test]
    fn stripping_search_preserves_function_calling_config() {
        let mut body = text_body(&[], "test", &[json!({"type": "function", "name": "get_time"})], true);
        body["toolConfig"]["functionCallingConfig"] = json!({"mode": "AUTO"});
        assert!(strip_search(&mut body));
        assert_eq!(body["toolConfig"], json!({"functionCallingConfig": {"mode": "AUTO"}}));
    }

    #[test]
    fn live_setup_keeps_nested_json_schema_constraints() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "aliases": {"type": "object", "additionalProperties": {"type": "string"}}
            },
            "required": ["aliases"]
        });
        let setup = live_setup(
            "model",
            "voice",
            "",
            "instructions",
            "ru",
            &[
                json!({"type": "function", "name": "edit_memory", "description": "Edit", "parameters": schema}),
                json!({"type": "web_search"}),
            ],
            true,
        );
        let functions = setup["setup"]["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap();
        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0]["parametersJsonSchema"], schema);
        assert!(functions[0].get("parameters").is_none());
        assert_eq!(setup["setup"]["tools"][1], json!({"googleSearch": {}}));
        let mut body = json!({"tools": [{"functionDeclarations": []}, {"googleSearch": {}}]});
        assert!(strip_search(&mut body));
        assert_eq!(body["tools"], json!([{"functionDeclarations": []}]));
        assert!(is_quota_error("You exceeded your current quota, please check your plan and billing details"));
        assert!(!is_quota_error("API key not valid"));
        assert_eq!(setup["setup"]["inputAudioTranscription"], json!({"languageCodes": ["ru-RU"]}));
        assert_eq!(setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"], 750);
        assert_eq!(setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["prefixPaddingMs"], 300);
        assert!(
            live_setup("model", "voice", "", "instructions", "", &[], false)["setup"]
                .get("tools")
                .is_none()
        );
        assert_eq!(
            live_setup("model", "voice", "", "instructions", "", &[], false)["setup"]["inputAudioTranscription"],
            json!({}),
        );
    }

    #[test]
    fn kazakh_hints_are_sent_and_dropped_one_by_one() {
        let setup = |model: &str| live_setup(model, "Charon", "", "i", "kk", &[], false)["setup"].clone();
        let voice_code = |s: &Value| s["generationConfig"]["speechConfig"].get("languageCode").cloned();
        let model = "gemini-4-test-kk";
        let first = setup(model);
        assert_eq!(first["inputAudioTranscription"], json!({"languageCodes": ["kk-KZ"]}));
        assert_eq!(voice_code(&first), Some(json!("kk-KZ")));
        assert!(relax_language(model, "kk"));
        let second = setup(model);
        assert_eq!(second["inputAudioTranscription"], json!({"languageCodes": ["kk-KZ"]}));
        assert_eq!(voice_code(&second), None);
        assert!(relax_language(model, "kk"));
        let third = setup(model);
        assert_eq!(third["inputAudioTranscription"], json!({}));
        assert_eq!(voice_code(&third), None);
        assert!(!relax_language(model, "kk"), "a third refusal is a real error");
        // Без каталога голосов убирать нужно только язык расшифровки.
        assert!(relax_language("gemini-3.8-test-kk", "kk"));
        assert!(!relax_language("gemini-3.8-test-kk", "kk"));
        assert!(!relax_language(model, ""));
        // Другие языки не затронуты.
        assert_eq!(live_setup(model, "Charon", "", "i", "ru", &[], false)["setup"]["inputAudioTranscription"], json!({"languageCodes": ["ru-RU"]}));
        assert!(is_language_error("gemini: Unsupported language code 'kk-KZ' for model"));
        assert!(is_language_error("gemini: Request contains an invalid argument."));
        assert!(!is_language_error("API key not valid. Please pass a valid API key."));
        assert!(!is_language_error("You exceeded your current quota"));
    }

    #[test]
    fn gemini_live_1_catalog_and_setup() {
        let model = "gemini-live-1";
        let catalog: Value = serde_json::from_str(include_str!("catalog.json")).unwrap();
        let ids = catalog["gemini_models"].as_array().unwrap();
        let info = catalog["gemini_model_info"].as_array().unwrap();
        assert_eq!(ids.iter().filter(|id| *id == model).count(), 1);
        assert!(ids.iter().eq(info.iter().map(|m| &m["id"])));
        assert_eq!(ids[0], crate::gemini_pool::DEFAULT_LIVE_MODEL);
        assert!(crate::gemini_pool::is_live_model(model));
        let request = live_setup(model, "ru-ru-concierge-1", "Kore", "i", "ru", &[], false);
        let setup = &request["setup"];
        assert_eq!(setup["model"], "models/gemini-live-1");
        assert_eq!(setup["generationConfig"]["responseModalities"], json!(["AUDIO"]));
        let speech = &setup["generationConfig"]["speechConfig"];
        assert_eq!(speech["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"], "ru-ru-concierge-1");
        assert_eq!(speech["languageCode"], "ru-RU");
        assert_eq!(setup["inputAudioTranscription"]["languageCodes"], json!(["ru-RU"]));
    }

    #[test]
    fn russian_catalog_voices_and_legacy_fallback() {
        let v4 = live_setup("gemini-4-live", "ru-ru-concierge-1", "Kore", "i", "ru", &[], false);
        let speech = &v4["setup"]["generationConfig"]["speechConfig"];
        assert_eq!(speech["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"], "ru-ru-concierge-1");
        assert_eq!(speech["languageCode"], "ru-RU");
        let old = live_setup("gemini-3.8-live", "ru-ru-concierge-1", "", "i", "ru", &[], false);
        let speech = &old["setup"]["generationConfig"]["speechConfig"];
        assert_eq!(speech["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"], "Charon");
        assert!(speech.get("languageCode").is_none());
        assert_eq!(voice_for_model("gemini-3.1-flash-live-preview", "ru-ru-podcaster-1", ""), "Sulafat");
        assert_eq!(voice_for_model("gemini-3.8-live", "Kore", ""), "Kore");
        assert_eq!(voice_for_model("gemini-3.8-live", "ru-ru-podcaster-1", "Puck"), "Puck");
        assert_eq!(voice_for_model("gemini-3.8-live", "Kore", "Puck"), "Puck");
        assert_eq!(voice_for_model("gemini-4-live", "Kore", "Puck"), "Kore");
    }

    #[test]
    fn thinking_config_clamps_per_model_and_clears_on_fallback() {
        assert_eq!(thinking_config_for_model("gemini-3.5-flash", "auto"), None);
        assert_eq!(
            thinking_config_for_model("gemini-3.5-flash", ""),
            Some(json!({ "thinkingLevel": "MINIMAL" }))
        );
        assert_eq!(
            thinking_config_for_model("gemini-3.8-flash", ""),
            Some(json!({ "thinkingLevel": "LOW" }))
        );
        assert_eq!(
            thinking_config_for_model("gemini-3.5-flash", "minimal"),
            Some(json!({ "thinkingLevel": "MINIMAL" }))
        );
        assert_eq!(
            thinking_config_for_model("gemini-3.6-flash", "minimal"),
            Some(json!({ "thinkingLevel": "MINIMAL" }))
        );
        assert_eq!(
            thinking_config_for_model("gemini-3.8-flash", "minimal"),
            Some(json!({ "thinkingLevel": "LOW" }))
        );
        assert_eq!(
            thinking_config_for_model("gemini-4-neon", "xhigh"),
            Some(json!({ "thinkingLevel": "XHIGH" }))
        );
        assert_eq!(
            thinking_config_for_model("gemini-4-neon", "minimal"),
            Some(json!({ "thinkingLevel": "LOW" }))
        );
        assert_eq!(
            thinking_config_for_model("gemini-2.5-flash", "minimal"),
            Some(json!({ "thinkingBudget": 0 }))
        );
        assert_eq!(thinking_config_for_model("gemini-2.0-flash", "minimal"), None);

        let mut body = text_body(&[], "test", &[], false);
        apply_thinking(&mut body, "gemini-3.5-flash", "minimal");
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "MINIMAL" })
        );
        apply_thinking(&mut body, "gemini-3.8-flash", "minimal");
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "LOW" })
        );
        apply_thinking(&mut body, "gemini-2.0-flash", "minimal");
        assert!(body.get("generationConfig").is_none());
    }
}
