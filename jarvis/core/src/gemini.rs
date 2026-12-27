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

/// Отказ по квоте/тарифу (а не сеть или ключ).
pub(crate) fn is_quota_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("exceeded your current quota") || m.contains("resource_exhausted") || m.contains("check your plan")
}

/// Убрать googleSearch из списка инструментов запроса, оставив функции (YouTube, дом и т. д.).
pub(crate) fn strip_search(body: &mut Value) -> bool {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else { return false };
    let before = tools.len();
    tools.retain(|t| t.get("googleSearch").is_none());
    let removed = tools.len() != before;
    if tools.is_empty()
        && let Some(obj) = body.as_object_mut()
    {
        obj.remove("tools");
    }
    removed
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
    model.starts_with("gemini-4")
}

/// Голос из каталога Gemini 4 (у классических в имени нет дефиса).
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
    let language_code = match language {
        "ru" => Some("ru-RU"),
        "en" => Some("en-US"),
        "uk" => Some("uk-UA"),
        _ => None,
    };
    if let Some(code) = language_code {
        setup["inputAudioTranscription"]["languageCodes"] = json!([code]);
        // Gemini 4 без кода языка настраивает голос на американский английский и даёт акцент.
        if has_voice_catalog(model) {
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
    fn russian_catalog_voices_only_on_gemini_4() {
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
}
