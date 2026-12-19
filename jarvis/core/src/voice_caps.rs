//! Возможности голоса: какие эмоции он умеет и как их передать синтезу.
//!
//! У каждого голоса явный список эмоций (`Vec<Emotion>`); пустой список — «эмоций нет». Эмоция передаётся
//! на каждую реплику отдельно (по умолчанию нейтральная — её нет в списке и не передаётся вовсе).
//!
//! Что умеют движки (проверено/по документации):
//! * Яндекс (`station`): параметр `emotion` у `TTS.Generate` принимается, но на слух ничего не меняет (замерено на
//!   Захаре, Ермиле, Коле, Джейн, Оксане, Омар, Алисе: длительность, высота и громкость в пределах шума). Эмоций нет.
//!   Зато работает `speed`.
//! * OpenAI `gpt-4o-mini-tts`: поле `instructions` («говори радостно»). `tts-1`/`tts-1-hd` его не знают.
//! * ElevenLabs `eleven_v3*`: теги в тексте (`[excited]`, `[sad]`, `[whispers]`…). Остальные модели эмоций не выбирают
//!   (только общая выразительность через voice_settings).
//! * TTS-плагины: сами перечисляют эмоции голоса в ответе `tts.voices` (поле `emotions`); на реплику получают `emotion`.
//! * Живые движки (Gemini Live, ChatGPT, Grok, OpenAI Live, ElevenLabs Live): отдельного параметра нет, модель сама
//!   подстраивает интонацию по инструкции («Подстраивай интонацию под тон собеседника», `Engine::instructions`).

use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Emotion {
    pub id: String,
    pub name: String,
}

/// Общий словарь эмоций: id, название по-русски, подсказка для OpenAI `instructions`, тег ElevenLabs v3.
const VOCAB: &[(&str, &str, &str, &str)] = &[
    ("cheerful", "радостно", "Speak in a cheerful, warm, upbeat tone.", "[happily]"),
    ("calm", "спокойно", "Speak calmly, softly and reassuringly.", "[calmly]"),
    ("sad", "грустно", "Speak in a sad, subdued tone.", "[sad]"),
    ("excited", "взволнованно", "Speak with excitement and energy.", "[excited]"),
    ("angry", "сердито", "Speak in a stern, firm, irritated tone.", "[angry]"),
    ("whisper", "шёпотом", "Speak in a quiet whisper.", "[whispers]"),
];

pub const OPENAI_MODEL: &str = "gpt-4o-mini-tts";
pub const ELEVEN_TAG_MODEL_PREFIX: &str = "eleven_v3";

#[cfg(test)]
fn from_vocab(ids: &[&str]) -> Vec<Emotion> {
    ids.iter()
        .filter_map(|id| VOCAB.iter().find(|v| v.0 == *id))
        .map(|v| Emotion { id: v.0.into(), name: v.1.into() })
        .collect()
}

fn all_vocab() -> Vec<Emotion> {
    VOCAB.iter().map(|v| Emotion { id: v.0.into(), name: v.1.into() }).collect()
}

/// Эмоции встроенных озвучек, зависящие только от движка и модели (не от голоса).
pub fn builtin_emotions(engine: &str, model: &str) -> Vec<Emotion> {
    match engine {
        "openai" if model.is_empty() || model == OPENAI_MODEL => all_vocab(),
        "elevenlabs" if model.starts_with(ELEVEN_TAG_MODEL_PREFIX) => all_vocab(),
        _ => Vec::new(),
    }
}

pub fn openai_instruction(emotion: &str) -> Option<&'static str> {
    VOCAB.iter().find(|v| v.0 == emotion).map(|v| v.2)
}

pub fn eleven_tag(emotion: &str) -> Option<&'static str> {
    VOCAB.iter().find(|v| v.0 == emotion).map(|v| v.3)
}

/// Название по-русски для известного id; иначе сам id.
pub fn display_name(id: &str) -> String {
    VOCAB.iter().find(|v| v.0 == id).map_or_else(|| id.to_string(), |v| v.1.to_string())
}

pub fn emotions_json(list: &[Emotion]) -> Value {
    Value::Array(list.iter().map(|e| json!({"id": e.id, "name": e.name})).collect())
}

/// Эмоции из описания голоса плагина: `["cheerful"]` или `[{"id":"cheerful","name":"радостно"}]`.
pub fn parse_emotions(value: &Value) -> Vec<Emotion> {
    let mut out: Vec<Emotion> = Vec::new();
    for item in value.as_array().map(Vec::as_slice).unwrap_or(&[]).iter().take(16) {
        let (id, name) = match item {
            Value::String(s) => (s.trim().to_string(), String::new()),
            Value::Object(o) => (
                o.get("id").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                o.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string(),
            ),
            _ => continue,
        };
        let id_ok = (1..=32).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if !id_ok || id.eq_ignore_ascii_case("neutral") || out.iter().any(|e| e.id == id) {
            continue;
        }
        let name = if name.is_empty() || name.chars().count() > 40 { display_name(&id) } else { name };
        out.push(Emotion { id, name });
    }
    out
}

/// Дописывает каждой записи из ответа `tts.voices` явные поля `emotions` и `emotion_support`.
pub fn normalize_voice_items(voices: Value) -> Value {
    let Value::Array(items) = voices else { return voices };
    Value::Array(
        items
            .into_iter()
            .map(|mut item| {
                if let Some(o) = item.as_object_mut() {
                    let list = parse_emotions(o.get("emotions").unwrap_or(&Value::Null));
                    o.insert("emotion_support".into(), json!(!list.is_empty()));
                    o.insert("emotions".into(), emotions_json(&list));
                }
                item
            })
            .collect(),
    )
}

/// Эмоции голоса озвучки для классического конвейера.
pub async fn resolve(host: &crate::plugins::Host, provider: &str, voice: &str, model: &str) -> Vec<Emotion> {
    match provider {
        "none" => Vec::new(),
        "openai" | "elevenlabs" => builtin_emotions(provider, model),
        id if id == crate::station_tts::ID => crate::station_tts::emotions(voice),
        id => match host.plugin_tts_voices(id).await {
            Ok(Value::Array(items)) => items
                .iter()
                .find(|v| ["id", "voice_id", "ID"].iter().any(|k| v[*k].as_str() == Some(voice)))
                .map(|v| parse_emotions(&v["emotions"]))
                .unwrap_or_default(),
            _ => Vec::new(),
        },
    }
}

/// Таблица для панели: какие эмоции у встроенных движков и при каких моделях.
pub fn engine_table() -> Value {
    json!({
        "openai": {"models": [OPENAI_MODEL], "emotions": emotions_json(&all_vocab())},
        "elevenlabs": {"model_prefix": ELEVEN_TAG_MODEL_PREFIX, "emotions": emotions_json(&all_vocab())},
    })
}

/// Фраза пробы: честно о возможностях голоса. Без эмоций — «Эмоций у этого голоса нет.».
pub fn preview_phrase(emotions: &[Emotion]) -> String {
    if emotions.is_empty() {
        "Привет, я Джарвис. Эмоций у этого голоса нет.".to_string()
    } else {
        let examples: Vec<&str> = emotions.iter().take(2).map(|e| e.name.as_str()).collect();
        format!("Привет, я Джарвис. Я умею говорить с эмоциями: {}.", examples.join(", "))
    }
}

/// Правило для LLM классического конвейера. Пустая строка, если у голоса нет эмоций.
pub fn instruction_rule(emotions: &[Emotion]) -> String {
    if emotions.is_empty() {
        return String::new();
    }
    let list: Vec<String> = emotions.iter().map(|e| format!("{} ({})", e.id, e.name)).collect();
    format!(
        "\n\nТон голоса: начинай ответ тегом эмоции в квадратных скобках, например [эмоция: {}]. Допустимые эмоции: {}. \
         Выбирай по тону собеседника и смыслу ответа. Если не уверен или эмоция не нужна — тег не ставь (нейтрально). \
         Тег должен стоять самым первым в ответе и больше нигде не повторяться.",
        emotions[0].id,
        list.join(", ")
    )
}

/// Сколько символов от начала ждём закрывающую скобку тега.
const TAG_LOOKAHEAD: usize = 40;

#[derive(Debug, PartialEq, Eq)]
pub enum Scan {
    /// Пока непонятно, есть ли тег: слушаем дальше.
    Pending,
    /// Решено. `text` — то, что можно озвучивать (после вырезанного тега). После первого `Ready` каждый новый кусок
    /// возвращается как есть с `emotion: None`.
    Ready { emotion: Option<String>, text: String },
}

/// Потоковый разбор тега эмоции в начале ответа: `[эмоция: X]`, `[emotion: X]` или `[X]` (регистр и пробелы не важны,
/// X — id или русское название из списка голоса). Явный тег с неизвестным значением вырезается и считается нейтральным;
/// компактный `[слово]` не из списка остаётся обычным текстом. Тег не в начале ответа тегом не считается.
pub struct TagScanner {
    allowed: Vec<Emotion>,
    buf: String,
    done: bool,
}

impl TagScanner {
    pub fn new(allowed: &[Emotion]) -> Self {
        Self { allowed: allowed.to_vec(), buf: String::new(), done: false }
    }

    pub fn push(&mut self, chunk: &str) -> Scan {
        if self.done {
            return Scan::Ready { emotion: None, text: chunk.to_string() };
        }
        self.buf.push_str(chunk);
        match self.decide() {
            Some((emotion, text)) => {
                self.done = true;
                self.buf.clear();
                Scan::Ready { emotion, text }
            }
            None => Scan::Pending,
        }
    }

    /// Конец потока: что накопилось, отдаём как есть.
    pub fn finish(&mut self) -> Scan {
        if self.done {
            return Scan::Ready { emotion: None, text: String::new() };
        }
        self.done = true;
        Scan::Ready { emotion: None, text: std::mem::take(&mut self.buf) }
    }

    fn decide(&self) -> Option<(Option<String>, String)> {
        let trimmed = self.buf.trim_start();
        if trimmed.is_empty() {
            return None;
        }
        if !trimmed.starts_with('[') {
            return Some((None, self.buf.clone()));
        }
        let Some(close) = trimmed.find(']') else {
            return if trimmed.chars().count() > TAG_LOOKAHEAD { Some((None, self.buf.clone())) } else { None };
        };
        let inner = trimmed[1..close].trim();
        if inner.chars().count() > TAG_LOOKAHEAD {
            return Some((None, self.buf.clone()));
        }
        let rest = trimmed[close + 1..].trim_start().to_string();
        let lower = inner.to_lowercase();
        let (explicit, value) = ["эмоция", "emotion"]
            .iter()
            .find_map(|key| {
                let after = lower.strip_prefix(*key)?.trim_start().strip_prefix([':', '='])?;
                Some(after.trim().to_string())
            })
            .map_or((false, lower.clone()), |v| (true, v));
        let value = value.trim_matches(|c: char| c == '"' || c == '«' || c == '»' || c.is_whitespace());
        if matches!(value, "neutral" | "нейтрально" | "нейтральная" | "нейтральный") {
            return Some((None, rest));
        }
        if let Some(e) = self.allowed.iter().find(|e| e.id.to_lowercase() == value || e.name.to_lowercase() == value) {
            return Some((Some(e.id.clone()), rest));
        }
        if explicit { Some((None, rest)) } else { Some((None, self.buf.clone())) }
    }
}

/// Разбор целого ответа: (эмоция, текст без тега).
pub fn split_tag(allowed: &[Emotion], text: &str) -> (Option<String>, String) {
    let mut scanner = TagScanner::new(allowed);
    let first = scanner.push(text);
    match first {
        Scan::Ready { emotion, text } => (emotion, text),
        Scan::Pending => match scanner.finish() {
            Scan::Ready { text, .. } => (None, text),
            Scan::Pending => (None, String::new()),
        },
    }
}

/// Убирает явный тег `[эмоция: …]` из начала текста (для истории диалога); остальное не трогает.
pub fn strip_explicit_tag(text: &str) -> String {
    let trimmed = text.trim_start();
    let lower = trimmed.to_lowercase();
    if (lower.starts_with("[эмоция") || lower.starts_with("[emotion"))
        && let Some(close) = trimmed.find(']')
        && trimmed[..close].chars().count() <= TAG_LOOKAHEAD
    {
        return trimmed[close + 1..].trim_start().to_string();
    }
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<Emotion> {
        from_vocab(&["cheerful", "calm", "sad"])
    }

    #[test]
    fn valid_tags_are_cut_and_emotion_is_returned() {
        let l = list();
        assert_eq!(split_tag(&l, "[эмоция: cheerful] Привет!"), (Some("cheerful".into()), "Привет!".into()));
        assert_eq!(split_tag(&l, "[emotion: calm]Ладно."), (Some("calm".into()), "Ладно.".into()));
        assert_eq!(split_tag(&l, "[sad] Жаль."), (Some("sad".into()), "Жаль.".into()));
        assert_eq!(split_tag(&l, "[эмоция: радостно] Ура"), (Some("cheerful".into()), "Ура".into()));
    }

    #[test]
    fn extra_spaces_and_case_are_tolerated() {
        let l = list();
        assert_eq!(split_tag(&l, "   [ ЭМОЦИЯ :  Cheerful  ]   Привет"), (Some("cheerful".into()), "Привет".into()));
        assert_eq!(split_tag(&l, "[ CALM ]\nТише."), (Some("calm".into()), "Тише.".into()));
        assert_eq!(split_tag(&l, "[эмоция=Грустно] Жаль"), (Some("sad".into()), "Жаль".into()));
    }

    #[test]
    fn neutral_tag_is_cut_without_emotion() {
        let l = list();
        assert_eq!(split_tag(&l, "[эмоция: neutral] Время 12:00."), (None, "Время 12:00.".into()));
        assert_eq!(split_tag(&l, "[нейтрально] Время."), (None, "Время.".into()));
    }

    #[test]
    fn invalid_tags_are_ignored() {
        let l = list();
        // явный тег с неизвестной эмоцией вырезается, голос нейтральный
        assert_eq!(split_tag(&l, "[эмоция: furious] Хм."), (None, "Хм.".into()));
        // компактный «не наш» тег остаётся текстом
        assert_eq!(split_tag(&l, "[вздох] Хм."), (None, "[вздох] Хм.".into()));
        // эмоции нет в списке этого голоса
        assert_eq!(split_tag(&from_vocab(&["calm"]), "[cheerful] Хм."), (None, "[cheerful] Хм.".into()));
    }

    #[test]
    fn tag_in_the_middle_or_unclosed_is_not_a_tag() {
        let l = list();
        assert_eq!(split_tag(&l, "Привет [эмоция: sad] мир"), (None, "Привет [эмоция: sad] мир".into()));
        assert_eq!(split_tag(&l, "[эмоция: sad без закрытия"), (None, "[эмоция: sad без закрытия".into()));
        let long = format!("[{}", "а".repeat(60));
        assert_eq!(split_tag(&l, &long), (None, long.clone()));
    }

    #[test]
    fn empty_answer_is_empty() {
        let l = list();
        assert_eq!(split_tag(&l, ""), (None, String::new()));
        assert_eq!(split_tag(&l, "   "), (None, "   ".into()));
        assert_eq!(split_tag(&l, "[sad]"), (Some("sad".into()), String::new()));
    }

    #[test]
    fn streaming_chunks_wait_for_the_closing_bracket() {
        let l = list();
        let mut s = TagScanner::new(&l);
        assert_eq!(s.push("[эмо"), Scan::Pending);
        assert_eq!(s.push("ция: cheer"), Scan::Pending);
        assert_eq!(s.push("ful] При"), Scan::Ready { emotion: Some("cheerful".into()), text: "При".into() });
        assert_eq!(s.push("вет"), Scan::Ready { emotion: None, text: "вет".into() });
    }

    #[test]
    fn streaming_plain_text_starts_immediately() {
        let l = list();
        let mut s = TagScanner::new(&l);
        assert_eq!(s.push(" "), Scan::Pending);
        assert_eq!(s.push("Привет"), Scan::Ready { emotion: None, text: " Привет".into() });
        assert_eq!(s.push(", мир"), Scan::Ready { emotion: None, text: ", мир".into() });
    }

    #[test]
    fn streaming_gives_up_after_the_lookahead() {
        let l = list();
        let mut s = TagScanner::new(&l);
        assert_eq!(s.push("[слишком длинное начало без закрытия"), Scan::Pending);
        let got = s.push(" ещё немного текста");
        assert!(matches!(got, Scan::Ready { emotion: None, .. }));
    }

    #[test]
    fn stream_end_flushes_pending_text() {
        let l = list();
        let mut s = TagScanner::new(&l);
        assert_eq!(s.push("[эмоция: ca"), Scan::Pending);
        assert_eq!(s.finish(), Scan::Ready { emotion: None, text: "[эмоция: ca".into() });
    }

    #[test]
    fn rule_is_added_only_for_voices_with_emotions() {
        assert_eq!(instruction_rule(&[]), "");
        let rule = instruction_rule(&list());
        assert!(rule.contains("[эмоция: cheerful]"));
        assert!(rule.contains("calm (спокойно)"));
        assert!(rule.contains("не ставь"));
    }

    #[test]
    fn preview_phrase_is_honest_about_capabilities() {
        assert_eq!(preview_phrase(&[]), "Привет, я Джарвис. Эмоций у этого голоса нет.");
        assert_eq!(preview_phrase(&list()), "Привет, я Джарвис. Я умею говорить с эмоциями: радостно, спокойно.");
        assert_eq!(preview_phrase(&from_vocab(&["sad"])), "Привет, я Джарвис. Я умею говорить с эмоциями: грустно.");
    }

    #[test]
    fn builtin_capabilities_depend_on_model() {
        assert!(!builtin_emotions("openai", "gpt-4o-mini-tts").is_empty());
        assert!(!builtin_emotions("openai", "").is_empty());
        assert!(builtin_emotions("openai", "tts-1").is_empty());
        assert!(!builtin_emotions("elevenlabs", "eleven_v3").is_empty());
        assert!(!builtin_emotions("elevenlabs", "eleven_v3_conversational").is_empty());
        assert!(builtin_emotions("elevenlabs", "eleven_flash_v2_5").is_empty());
        assert!(builtin_emotions("station", "").is_empty());
    }

    #[test]
    fn every_vocab_entry_has_openai_and_eleven_mapping() {
        for e in all_vocab() {
            assert!(openai_instruction(&e.id).is_some());
            assert!(eleven_tag(&e.id).is_some_and(|t| t.starts_with('[') && t.ends_with(']')));
        }
        assert!(openai_instruction("neutral").is_none());
    }

    #[test]
    fn plugin_voice_items_get_explicit_emotion_fields() {
        let voices = json!([
            {"id": "a", "emotions": ["cheerful", {"id": "calm", "name": "тихо"}, "neutral", "bad id!", "cheerful"]},
            {"id": "b"},
            {"id": "c", "emotions": "oops"},
        ]);
        let out = normalize_voice_items(voices);
        assert_eq!(out[0]["emotion_support"], true);
        assert_eq!(out[0]["emotions"], json!([{"id": "cheerful", "name": "радостно"}, {"id": "calm", "name": "тихо"}]));
        assert_eq!(out[1]["emotion_support"], false);
        assert_eq!(out[1]["emotions"], json!([]));
        assert_eq!(out[2]["emotions"], json!([]));
    }

    #[test]
    fn strip_explicit_tag_keeps_other_text() {
        assert_eq!(strip_explicit_tag("[эмоция: sad] Жаль"), "Жаль");
        assert_eq!(strip_explicit_tag("[вздох] Жаль"), "[вздох] Жаль");
        assert_eq!(strip_explicit_tag("Просто текст"), "Просто текст");
    }
}
