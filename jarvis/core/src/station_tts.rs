//! «Голос станции»: озвучка тем же облачным синтезом Яндекса (SpeechKit/uniproxy), которым говорит штатная Алиса.
//! Без ключей и подключений: колонка и так ходит на `uniproxy.alice.yandex.net`, а выбор голоса — поле `voice`
//! события `TTS.Generate` (то же, что `TVocalizeDirective.Voice` у Алисы). По умолчанию голос «Захар».
//!
//! Обмен (JSON по WebSocket, бинарные кадры — аудио):
//!   → `{"event":{"header":{"namespace":"TTS","name":"Generate","messageId":ID},"payload":{"text","voice","lang","format"}}}`
//!   ← `{"directive":{"header":{"name":"Speak","refMessageId":ID,"streamId":N,...}}}`
//!   ← бинарные кадры: 4 байта номера потока (big-endian) + PCM s16le 24 кГц (формат `audio/x-pcm;bit=16;rate=24000`)
//!   ← `{"streamcontrol":{"streamId":N,"action":0,...}}` — конец потока.
//! Ошибка (например, неизвестный голос) приходит как `System.EventException`.
//!
//! Запасной путь: если прямой синтез недоступен (нет сети, отказ, таймаут), фразу произносит сама Алиса через локальный
//! IPC (`START_VOCALIZE` с полем `Voice`). Звук тогда играет она, а не наш плеер; эмоции и скорость в этом пути не работают.
//! После сбоя прямой путь пропускается на `RETRY_AFTER`, потом пробуется снова — на запасном не залипаем.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};

pub const ID: &str = "station";
pub const NAME: &str = "Голос станции (Яндекс)";
pub const DEFAULT_VOICE: &str = "zahar";
/// Частота PCM, который отдаёт синтез.
pub const RATE: u32 = 24000;

pub(crate) const URL: &str = "https://uniproxy.alice.yandex.net/uni.ws";
const FORMAT: &str = "audio/x-pcm;bit=16;rate=24000";
/// Длинный текст режем по предложениям: сервер не принимает очень большие запросы.
const CHUNK_CHARS: usize = 700;
const MAX_TEXT_CHARS: usize = 8000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CHUNK_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_PCM_BYTES: usize = 24000 * 2 * 600;

/// Голоса, проверенные на `TTS.Generate` (id, имя, заметка).
pub const VOICES: &[(&str, &str, &str)] = &[
    ("zahar", "Захар", "мужской, голос по умолчанию"),
    ("ermil", "Ермил", "мужской, низкий"),
    ("kolya", "Коля", "мужской"),
    ("kostya", "Костя", "мужской"),
    ("valtz", "Вальц", "мужской, низкий"),
    ("shitova.us", "Алиса", "женский, голос штатной Алисы"),
    ("oksana", "Оксана", "женский"),
    ("jane", "Джейн", "женский"),
    ("omazh", "Омаж", "женский"),
    ("alyss", "Алисс", "женский"),
    ("nastya", "Настя", "женский"),
    ("sasha", "Саша", "женский"),
    ("good_oksana", "Оксана (мягкая)", "женский"),
];

/// Эмоции голосов Яндекса. Пусто у всех: поле `emotion` у `TTS.Generate` принимается, но звук не меняет
/// (замер на 7 голосах: длительность, высота тона и громкость в пределах шума). Если у какого-то голоса
/// эмоции появятся, достаточно вписать сюда его id и список id эмоций из `voice_caps`.
const VOICE_EMOTIONS: &[(&str, &[&str])] = &[];

/// Эмоции голоса: пустой список — «эмоций нет».
pub fn emotions(voice: &str) -> Vec<crate::voice_caps::Emotion> {
    let voice = if voice.is_empty() { DEFAULT_VOICE } else { voice };
    VOICE_EMOTIONS
        .iter()
        .find(|(id, _)| *id == voice)
        .map(|(_, list)| {
            list.iter()
                .map(|id| crate::voice_caps::Emotion { id: (*id).into(), name: crate::voice_caps::display_name(id) })
                .collect()
        })
        .unwrap_or_default()
}

pub fn voices() -> Value {
    Value::Array(
        VOICES
            .iter()
            .map(|(id, name, note)| {
                let list = emotions(id);
                json!({"id": id, "name": name, "note": note,
                       "emotion_support": !list.is_empty(), "emotions": crate::voice_caps::emotions_json(&list)})
            })
            .collect(),
    )
}

/// Допустимое имя голоса: так оно попадёт в запрос серверу.
pub fn valid_voice(voice: &str) -> bool {
    (1..=48).contains(&voice.len())
        && voice.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

fn lang_tag(language: &str) -> &'static str {
    match language.trim().to_ascii_lowercase().split(['-', '_']).next().unwrap_or("") {
        "en" => "en-US",
        "tr" => "tr-TR",
        "uk" => "uk-UA",
        "kk" => "kk-KZ",
        _ => "ru-RU",
    }
}

/// Режет текст на части не длиннее `max` символов по концам предложений, затем по запятым и пробелам.
pub fn split_text(text: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        let t = cur.trim();
        if !t.is_empty() {
            out.push(t.to_string());
        }
        cur.clear();
    };
    let mut sentence = String::new();
    let mut sentences: Vec<String> = Vec::new();
    for ch in text.chars() {
        sentence.push(ch);
        if matches!(ch, '.' | '!' | '?' | '…' | '\n') {
            sentences.push(std::mem::take(&mut sentence));
        }
    }
    if !sentence.trim().is_empty() {
        sentences.push(sentence);
    }
    for s in sentences {
        let n = s.chars().count();
        if n > max {
            flush(&mut cur, &mut out);
            let mut piece = String::new();
            for word in s.split_inclusive([' ', ',', ';']) {
                if piece.chars().count() + word.chars().count() > max && !piece.is_empty() {
                    flush(&mut piece, &mut out);
                }
                // слово длиннее лимита (адрес, мусор) — режем по символам
                if word.chars().count() > max {
                    let chars: Vec<char> = word.chars().collect();
                    for part in chars.chunks(max) {
                        piece.extend(part);
                        flush(&mut piece, &mut out);
                    }
                } else {
                    piece.push_str(word);
                }
            }
            flush(&mut piece, &mut out);
        } else if cur.chars().count() + n > max {
            flush(&mut cur, &mut out);
            cur.push_str(&s);
        } else {
            cur.push_str(&s);
        }
    }
    flush(&mut cur, &mut out);
    out
}

pub(crate) fn message_id() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    let h = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn generate_event(message_id: &str, text: &str, voice: &str, lang: &str, speed: f64, emotion: Option<&str>) -> String {
    let mut payload = json!({"text": text, "voice": voice, "lang": lang, "format": FORMAT, "speed": speed});
    if let Some(emotion) = emotion {
        payload["emotion"] = json!(emotion);
    }
    json!({"event": {
        "header": {"namespace": "TTS", "name": "Generate", "messageId": message_id},
        "payload": payload,
    }})
    .to_string()
}

/// Что сервер сообщил текстовым кадром.
#[derive(Debug, PartialEq)]
enum Note {
    /// Синтез начался, аудио придёт в потоке `stream`.
    Speak { stream: u32 },
    /// Поток закончился (`action` 0 — закрытие).
    StreamEnd { stream: u32 },
    Error(String),
    Other,
}

fn parse_note(text: &str, message_id: &str) -> Note {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Note::Other };
    if let Some(sc) = v.get("streamcontrol") {
        let stream = sc["streamId"].as_u64().unwrap_or(u64::MAX);
        if sc["action"].as_u64() == Some(0) && stream <= u32::MAX as u64 {
            return Note::StreamEnd { stream: stream as u32 };
        }
        return Note::Other;
    }
    let Some(d) = v.get("directive") else { return Note::Other };
    match d["header"]["name"].as_str() {
        Some("Speak") if d["header"]["refMessageId"].as_str() == Some(message_id) => {
            match d["header"]["streamId"].as_u64() {
                Some(s) if s <= u32::MAX as u64 => Note::Speak { stream: s as u32 },
                _ => Note::Other,
            }
        }
        Some("EventException") | Some("Error") => {
            let msg = d["payload"]["error"]["message"].as_str().unwrap_or("ошибка синтеза");
            Note::Error(msg.to_string())
        }
        _ => Note::Other,
    }
}

fn friendly_error(raw: &str, voice: &str) -> String {
    if raw.contains("Unsupported voice") {
        return format!("Яндекс не знает голос «{voice}»");
    }
    let clipped: String = raw.chars().take(200).collect();
    format!("Синтез Яндекса отклонил запрос: {clipped}")
}

pub(crate) async fn connect(url: &str) -> Result<WebSocketStream<reqwest::Upgraded>, String> {
    let client = reqwest::Client::builder()
        .http1_only()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent("YaJarvis")
        .build()
        .map_err(|e| e.to_string())?;
    let nonce = generate_key();
    let expected = derive_accept_key(nonce.as_bytes());
    let response = client
        .get(url)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", nonce)
        .send()
        .await
        .map_err(|e| format!("Нет связи с синтезом Яндекса: {}", clip_err(&e)))?;
    if response.status() != 101
        || response.headers().get("Sec-WebSocket-Accept").and_then(|h| h.to_str().ok()) != Some(expected.as_str())
    {
        return Err(format!("Синтез Яндекса недоступен (HTTP {})", response.status().as_u16()));
    }
    let upgraded = response.upgrade().await.map_err(|_| "Обрыв соединения с синтезом Яндекса".to_string())?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(4 * 1024 * 1024))
        .max_frame_size(Some(4 * 1024 * 1024));
    Ok(WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await)
}

fn clip_err(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(inner) = src {
        s = format!("{s}: {inner}");
        src = inner.source();
    }
    s.chars().take(240).collect()
}

/// Одна часть текста → PCM s16le 24 кГц, на уже открытом соединении.
async fn synthesize_chunk(
    ws: &mut WebSocketStream<reqwest::Upgraded>,
    text: &str,
    voice: &str,
    lang: &str,
    speed: f64,
    emotion: Option<&str>,
) -> Result<Vec<u8>, String> {
    let id = message_id();
    ws.send(Message::text(generate_event(&id, text, voice, lang, speed, emotion)))
        .await
        .map_err(|_| "Обрыв соединения с синтезом Яндекса".to_string())?;
    let mut stream: Option<u32> = None;
    let mut pcm: Vec<u8> = Vec::new();
    loop {
        let next = tokio::time::timeout(CHUNK_TIMEOUT, ws.next())
            .await
            .map_err(|_| "Синтез Яндекса не ответил вовремя".to_string())?;
        let msg = match next {
            Some(Ok(m)) => m,
            Some(Err(_)) | None => return Err("Синтез Яндекса закрыл соединение".into()),
        };
        match msg {
            Message::Text(t) => match parse_note(t.as_str(), &id) {
                Note::Speak { stream: s } => stream = Some(s),
                Note::StreamEnd { stream: s } if Some(s) == stream => return Ok(pcm),
                Note::Error(raw) => return Err(friendly_error(&raw, voice)),
                _ => {}
            },
            Message::Binary(b) => {
                if b.len() >= 4 && stream == Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]])) {
                    pcm.extend_from_slice(&b[4..]);
                    if pcm.len() > MAX_PCM_BYTES {
                        return Err("Синтез Яндекса вернул слишком длинную речь".into());
                    }
                }
            }
            Message::Close(_) => return Err("Синтез Яндекса закрыл соединение".into()),
            _ => {}
        }
    }
}

/// Озвучить `text`: PCM s16le моно на `RATE` Гц.
pub async fn synthesize(text: &str, voice: &str, language: &str, speed: f64, emotion: &str) -> Result<Vec<u8>, String> {
    synthesize_at(URL, text, voice, language, speed, emotion).await
}

async fn synthesize_at(
    url: &str,
    text: &str,
    voice: &str,
    language: &str,
    speed: f64,
    emotion: &str,
) -> Result<Vec<u8>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Нечего озвучивать".into());
    }
    let voice = if voice.trim().is_empty() { DEFAULT_VOICE } else { voice.trim() };
    if !valid_voice(voice) {
        return Err("Некорректное имя голоса".into());
    }
    let text: String = text.chars().take(MAX_TEXT_CHARS).collect();
    let speed = if speed.is_finite() { speed.clamp(0.5, 2.0) } else { 1.0 };
    let lang = lang_tag(language);
    // эмоция уходит на сервер только если она есть в списке голоса
    let emotion = emotions(voice).into_iter().find(|e| e.id == emotion).map(|e| e.id);
    let mut ws = connect(url).await?;
    let mut pcm = Vec::new();
    for part in split_text(&text, CHUNK_CHARS) {
        pcm.extend(synthesize_chunk(&mut ws, &part, voice, lang, speed, emotion.as_deref()).await?);
    }
    let _ = ws.close(None).await;
    if pcm.len() < 2 {
        return Err("Синтез Яндекса вернул пустой звук".into());
    }
    pcm.truncate(pcm.len() & !1);
    Ok(pcm)
}

/// Сколько после сбоя прямого синтеза идти сразу через Алису, не трогая недоступный сервер.
pub const RETRY_AFTER: Duration = Duration::from_secs(45);

const INPUT_ERRORS: &[&str] = &["Нечего озвучивать", "Некорректное имя голоса"];

/// Отказ из-за самого запроса или голоса — запасной путь не поможет, показываем ошибку как есть.
fn is_request_error(err: &str) -> bool {
    err.starts_with("Яндекс не знает голос") || INPUT_ERRORS.contains(&err)
}

/// Состояние запасного пути: до какого момента прямой синтез не трогаем.
#[derive(Default)]
pub struct Cooldown {
    state: Mutex<CooldownState>,
}

#[derive(Default)]
struct CooldownState {
    until: Option<Instant>,
    fell_back: bool,
}

impl Cooldown {
    fn direct_blocked(&self, now: Instant) -> bool {
        self.state.lock().unwrap().until.is_some_and(|until| until > now)
    }

    fn failed(&self, now: Instant) {
        let mut st = self.state.lock().unwrap();
        st.until = Some(now + RETRY_AFTER);
        st.fell_back = true;
    }

    /// true, если до этого говорили через Алису (для записи о возврате).
    fn recovered(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        st.until = None;
        std::mem::take(&mut st.fell_back)
    }
}

static COOLDOWN: std::sync::LazyLock<Cooldown> = std::sync::LazyLock::new(Cooldown::default);

/// Что получилось: звук для нашего плеера или реплика уже произнесена Алисой.
#[derive(Debug, PartialEq, Eq)]
pub enum Spoken {
    Pcm(Vec<u8>),
    ByAlice,
}

/// Настройки запасного пути для одной реплики.
#[derive(Clone)]
pub struct Fallback {
    /// Говорить через Алису, если Яндекс недоступен.
    pub enabled: bool,
    /// Поднят, пока говорит Алиса: движок закрывает микрофон от эха и не считает диалог простаивающим.
    pub speaking: Arc<AtomicBool>,
}

/// Сколько примерно говорит Алиса, если события озвучки не пришли: ~13 знаков в секунду плюс запас.
fn speech_estimate(text: &str) -> Duration {
    Duration::from_millis(1500 + text.chars().count() as u64 * 80).min(Duration::from_secs(120))
}

/// Пока реплику говорит Алиса: поднимает флаг, а при обрыве (перебили, «стоп», закрыли разговор) останавливает её.
struct AliceSpeech {
    addr: SocketAddr,
    speaking: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    needs_stop: AtomicBool,
}

impl Drop for AliceSpeech {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.speaking.store(false, Ordering::SeqCst);
        if self.needs_stop.load(Ordering::SeqCst) {
            let addr = self.addr;
            std::thread::spawn(move || crate::alice::cancel_vocalize_at(addr));
        }
    }
}

async fn via_alice(addr: SocketAddr, text: &str, voice: &str, fb: &Fallback) -> Result<(), String> {
    let guard = AliceSpeech {
        addr,
        speaking: fb.speaking.clone(),
        cancel: Arc::new(AtomicBool::new(false)),
        needs_stop: AtomicBool::new(false),
    };
    fb.speaking.store(true, Ordering::SeqCst);
    let estimate = speech_estimate(text);
    let (t, v, cancel) = (text.to_string(), voice.to_string(), guard.cancel.clone());
    // Первое событие озвучки Алиса присылает после синтеза по сети: ждём его не меньше 8 секунд.
    let outcome = tokio::task::spawn_blocking(move || {
        crate::alice::vocalize_on_voice(
            addr,
            &t,
            Some(&v),
            estimate * 2 + Duration::from_secs(10),
            Duration::from_secs(8),
            || cancel.load(Ordering::SeqCst),
        )
    })
    .await
    .map_err(|_| "Озвучка через Алису прервана".to_string())?;
    match outcome {
        Ok(crate::alice::Vocalized::Completed | crate::alice::Vocalized::Cancelled) => Ok(()),
        Ok(crate::alice::Vocalized::Unobserved) => {
            // событий нет: Алиса, скорее всего, говорит — ждём по оценке длительности
            guard.needs_stop.store(true, Ordering::SeqCst);
            tokio::time::sleep(estimate).await;
            guard.needs_stop.store(false, Ordering::SeqCst);
            Ok(())
        }
        Err(e) if e == crate::alice::TTS_ERROR && !VOICES.iter().any(|(id, _, _)| *id == voice) => {
            Err(format!("Яндекс не знает голос «{voice}»"))
        }
        Err(e) if e == crate::alice::TTS_ERROR => Err("Алиса не смогла озвучить фразу".to_string()),
        Err(e) => Err(format!("Алиса не смогла озвучить фразу: {e}")),
    }
}

/// Озвучить реплику: прямой синтез, а если он недоступен — через Алису (если `fb.enabled`).
pub async fn say(text: &str, voice: &str, language: &str, speed: f64, emotion: &str, fb: Fallback) -> Result<Spoken, String> {
    say_at(URL, crate::alice::IPC_ADDR.parse().unwrap(), &COOLDOWN, text, voice, language, speed, emotion, fb).await
}

#[allow(clippy::too_many_arguments)]
async fn say_at(
    url: &str,
    alice: SocketAddr,
    cooldown: &Cooldown,
    text: &str,
    voice: &str,
    language: &str,
    speed: f64,
    emotion: &str,
    fb: Fallback,
) -> Result<Spoken, String> {
    let voice = if voice.trim().is_empty() { DEFAULT_VOICE } else { voice.trim() };
    if !fb.enabled {
        return synthesize_at(url, text, voice, language, speed, emotion).await.map(Spoken::Pcm);
    }
    if !cooldown.direct_blocked(Instant::now()) {
        match synthesize_at(url, text, voice, language, speed, emotion).await {
            Ok(pcm) => {
                if cooldown.recovered() {
                    log::info!("Голос станции: прямой синтез Яндекса снова доступен");
                }
                return Ok(Spoken::Pcm(pcm));
            }
            Err(e) if is_request_error(&e) => return Err(e),
            Err(e) => {
                cooldown.failed(Instant::now());
                log::warn!("Голос станции: прямой синтез недоступен ({e}), говорю через Алису");
            }
        }
    }
    if text.trim().is_empty() {
        return Err("Нечего озвучивать".into());
    }
    if !valid_voice(voice) {
        return Err("Некорректное имя голоса".into());
    }
    via_alice(alice, text, voice, &fb).await.map(|()| Spoken::ByAlice)
}

/// Запрос в формате озвучивающих плагинов (`text`, `voice`, `language`, `speed`, `emotion`) → `{audio, rate}` в base64.
pub async fn speak(request: &Value) -> Result<Value, String> {
    let text = request["text"].as_str().unwrap_or("");
    let voice = request["voice"].as_str().unwrap_or("");
    let language = request["language"].as_str().unwrap_or("ru");
    let speed = request["speed"].as_f64().unwrap_or(1.0);
    let emotion = request["emotion"].as_str().unwrap_or("");
    let pcm = synthesize(text, voice, language, speed, emotion).await?;
    Ok(json!({"audio": B64.encode(pcm), "rate": RATE}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn default_voice_is_zahar_and_listed_first() {
        assert_eq!(DEFAULT_VOICE, "zahar");
        assert_eq!(VOICES[0].0, "zahar");
        assert!(VOICES.iter().all(|(id, _, _)| valid_voice(id)));
        assert_eq!(voices().as_array().unwrap().len(), VOICES.len());
    }

    #[test]
    fn yandex_voices_report_no_emotions_explicitly() {
        assert!(emotions("zahar").is_empty());
        assert!(emotions("").is_empty());
        for v in voices().as_array().unwrap() {
            assert_eq!(v["emotion_support"], false);
            assert_eq!(v["emotions"], json!([]));
        }
    }

    #[test]
    fn emotion_goes_into_the_request_only_when_given() {
        let with: Value = serde_json::from_str(&generate_event("i", "т", "zahar", "ru-RU", 1.0, Some("good"))).unwrap();
        assert_eq!(with["event"]["payload"]["emotion"], "good");
        let without: Value = serde_json::from_str(&generate_event("i", "т", "zahar", "ru-RU", 1.0, None)).unwrap();
        assert!(without["event"]["payload"].get("emotion").is_none());
    }

    #[test]
    fn voice_names_are_checked_before_leaving_the_device() {
        assert!(valid_voice("zahar"));
        assert!(valid_voice("shitova.us"));
        assert!(!valid_voice(""));
        assert!(!valid_voice("Zahar"));
        assert!(!valid_voice("za har"));
        assert!(!valid_voice("zahar\"}"));
        assert!(!valid_voice(&"a".repeat(49)));
    }

    #[test]
    fn language_maps_to_tag() {
        assert_eq!(lang_tag("ru"), "ru-RU");
        assert_eq!(lang_tag("en"), "en-US");
        assert_eq!(lang_tag("EN_us"), "en-US");
        assert_eq!(lang_tag(""), "ru-RU");
    }

    #[test]
    fn short_text_is_one_chunk() {
        assert_eq!(split_text("  Привет, я Джарвис.  ", 700), vec!["Привет, я Джарвис."]);
        assert!(split_text("   ", 700).is_empty());
    }

    #[test]
    fn long_text_splits_on_sentences_within_limit() {
        let text = "Раз два три. Четыре пять шесть! Семь восемь девять? Десять.";
        let parts = split_text(text, 25);
        assert!(parts.len() >= 2);
        assert!(parts.iter().all(|p| p.chars().count() <= 25), "{parts:?}");
        assert_eq!(parts.join(" "), text);
    }

    #[test]
    fn oversized_sentence_and_word_are_cut() {
        let long_sentence = "слово ".repeat(40);
        let parts = split_text(&long_sentence, 50);
        assert!(parts.len() > 3);
        assert!(parts.iter().all(|p| p.chars().count() <= 50));
        let glued = "я".repeat(130);
        let parts = split_text(&glued, 50);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.concat(), glued);
    }

    #[test]
    fn parses_server_notes() {
        let speak = r#"{"directive":{"payload":{},"header":{"name":"Speak","refMessageId":"m1","namespace":"TTS","streamId":4}}}"#;
        assert_eq!(parse_note(speak, "m1"), Note::Speak { stream: 4 });
        assert_eq!(parse_note(speak, "other"), Note::Other);
        let end = r#"{"streamcontrol":{"messageId":"x","reason":0,"action":0,"streamId":4}}"#;
        assert_eq!(parse_note(end, "m1"), Note::StreamEnd { stream: 4 });
        let err = r#"{"directive":{"payload":{"error":{"type":"Error","message":"x Unsupported voice 'alena'"}},"header":{"name":"EventException","namespace":"System"}}}"#;
        assert!(matches!(parse_note(err, "m1"), Note::Error(m) if m.contains("alena")));
        assert_eq!(parse_note("not json", "m1"), Note::Other);
    }

    #[test]
    fn unsupported_voice_error_is_human() {
        assert_eq!(friendly_error("code=tts_backend_error Unsupported voice 'alena'", "alena"), "Яндекс не знает голос «alena»");
        assert!(friendly_error("boom", "zahar").starts_with("Синтез Яндекса отклонил запрос"));
    }

    #[test]
    fn generate_event_carries_voice_and_pcm_format() {
        let v: Value = serde_json::from_str(&generate_event("id1", "Привет", "zahar", "ru-RU", 1.0, None)).unwrap();
        assert_eq!(v["event"]["header"]["namespace"], "TTS");
        assert_eq!(v["event"]["header"]["name"], "Generate");
        assert_eq!(v["event"]["header"]["messageId"], "id1");
        assert_eq!(v["event"]["payload"]["voice"], "zahar");
        assert_eq!(v["event"]["payload"]["text"], "Привет");
        assert_eq!(v["event"]["payload"]["format"], FORMAT);
    }

    /// Поддельный uniproxy: на каждый `TTS.Generate` отвечает Speak, двумя кусками PCM и закрытием потока.
    async fn fake_uniproxy(listener: TcpListener) {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let mut stream_id = 0u32;
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(t) = msg else { continue };
            let v: Value = serde_json::from_str(t.as_str()).unwrap();
            let id = v["event"]["header"]["messageId"].as_str().unwrap().to_string();
            let voice = v["event"]["payload"]["voice"].as_str().unwrap().to_string();
            if voice != "zahar" && voice != "ermil" {
                let e = json!({"directive":{"payload":{"error":{"type":"Error","message":"Unsupported voice 'x'"}},"header":{"name":"EventException","namespace":"System"}}});
                ws.send(Message::text(e.to_string())).await.unwrap();
                continue;
            }
            stream_id += 2;
            let speak = json!({"directive":{"payload":{},"header":{"name":"Speak","refMessageId":id,"namespace":"TTS","streamId":stream_id}}});
            ws.send(Message::text(speak.to_string())).await.unwrap();
            // чужой поток не должен попасть в ответ
            let mut stray = 999u32.to_be_bytes().to_vec();
            stray.extend_from_slice(&[9, 9]);
            ws.send(Message::binary(stray)).await.unwrap();
            for part in [[1i16, 2, 3], [4, 5, 6]] {
                let mut b = stream_id.to_be_bytes().to_vec();
                for s in part {
                    b.extend_from_slice(&s.to_le_bytes());
                }
                ws.send(Message::binary(b)).await.unwrap();
            }
            let end = json!({"streamcontrol":{"streamId":stream_id,"action":0,"reason":0}});
            ws.send(Message::text(end.to_string())).await.unwrap();
        }
    }

    #[tokio::test]
    async fn synthesizes_pcm_over_websocket_in_several_chunks() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/uni.ws", listener.local_addr().unwrap());
        tokio::spawn(fake_uniproxy(listener));
        // два предложения по 30 символов при лимите 700 — одна часть; поэтому режем явно длинным текстом
        let text = format!("{} {}", "а".repeat(600) + ".", "б".repeat(600) + ".");
        let pcm = synthesize_at(&url, &text, "zahar", "ru", 1.0, "").await.unwrap();
        // две части × 12 байт; чужой поток отброшен
        assert_eq!(pcm.len(), 24);
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 1);
        assert_eq!(i16::from_le_bytes([pcm[10], pcm[11]]), 6);
    }

    #[tokio::test]
    async fn empty_voice_means_zahar() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/uni.ws", listener.local_addr().unwrap());
        tokio::spawn(fake_uniproxy(listener));
        let pcm = synthesize_at(&url, "Привет", "", "ru", 1.0, "").await.unwrap();
        assert_eq!(pcm.len(), 12);
    }

    #[tokio::test]
    async fn server_error_becomes_readable_message() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/uni.ws", listener.local_addr().unwrap());
        tokio::spawn(fake_uniproxy(listener));
        let err = synthesize_at(&url, "Привет", "alena", "ru", 1.0, "").await.unwrap_err();
        assert_eq!(err, "Яндекс не знает голос «alena»");
    }

    #[tokio::test]
    async fn rejects_empty_text_and_bad_voice_without_network() {
        assert!(synthesize_at("http://127.0.0.1:9/", "  ", "zahar", "ru", 1.0, "").await.is_err());
        assert_eq!(
            synthesize_at("http://127.0.0.1:9/", "да", "bad voice", "ru", 1.0, "").await.unwrap_err(),
            "Некорректное имя голоса"
        );
    }

    /// Поддельный канал Алисы: после запроса шлёт события с задержками, запоминает всё, что получил.
    fn fake_alice(events: Vec<(u64, u64)>) -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let Ok((mut sock, _)) = listener.accept() else { return };
            let _ = sock.set_read_timeout(Some(Duration::from_millis(40)));
            let mut buf = [0u8; 2048];
            let mut pending = events.into_iter();
            let mut next = pending.next();
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(4) {
                match sock.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => log.lock().unwrap().extend_from_slice(&buf[..n]),
                    Err(_) => {}
                }
                if let Some((code, after_ms)) = next
                    && started.elapsed() >= Duration::from_millis(after_ms)
                {
                    let _ = sock.write_all(&crate::alice::test_event_frame(code));
                    next = pending.next();
                }
            }
        });
        (addr, seen)
    }

    fn fallback_on() -> Fallback {
        Fallback { enabled: true, speaking: Arc::new(AtomicBool::new(false)) }
    }

    const DEAD: &str = "http://127.0.0.1:9/uni.ws";

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[tokio::test]
    async fn falls_back_to_alice_with_the_voice_and_then_skips_the_dead_server() {
        let cooldown = Cooldown::default();
        let (alice, seen) = fake_alice(vec![(6, 50), (1, 150)]);
        let got = say_at(DEAD, alice, &cooldown, "Привет, мир", "zahar", "ru", 1.0, "", fallback_on()).await;
        assert_eq!(got, Ok(Spoken::ByAlice));
        let sent = seen.lock().unwrap().clone();
        assert!(contains(&sent, b"zahar"), "голос ушёл Алисе");
        assert!(contains(&sent, "Привет, мир".as_bytes()));
        assert!(cooldown.direct_blocked(Instant::now()), "после сбоя пауза без обращений к серверу");
        // пока пауза идёт, прямой путь даже не пробуем: адрес-пустышка ответил бы сразу ошибкой, а Алиса говорит
        let (alice2, _) = fake_alice(vec![(6, 20), (1, 60)]);
        let again = say_at(DEAD, alice2, &cooldown, "Ещё раз", "zahar", "ru", 1.0, "", fallback_on()).await;
        assert_eq!(again, Ok(Spoken::ByAlice));
    }

    #[tokio::test]
    async fn returns_to_the_direct_path_when_the_server_is_back() {
        let cooldown = Cooldown::default();
        let (alice, _) = fake_alice(vec![(6, 20), (1, 60)]);
        say_at(DEAD, alice, &cooldown, "раз", "zahar", "ru", 1.0, "", fallback_on()).await.unwrap();
        // пауза кончилась (сдвигаем её в прошлое), сервер снова работает
        cooldown.state.lock().unwrap().until = Some(Instant::now() - Duration::from_secs(1));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/uni.ws", listener.local_addr().unwrap());
        tokio::spawn(fake_uniproxy(listener));
        let (never, seen) = fake_alice(vec![]);
        let got = say_at(&url, never, &cooldown, "два", "zahar", "ru", 1.0, "", fallback_on()).await.unwrap();
        assert!(matches!(got, Spoken::Pcm(ref p) if p.len() == 12));
        assert!(!cooldown.direct_blocked(Instant::now()));
        assert!(!cooldown.state.lock().unwrap().fell_back, "возврат на прямой путь отмечен");
        assert!(seen.lock().unwrap().is_empty(), "Алису не трогали");
    }

    #[tokio::test]
    async fn unknown_voice_is_an_error_not_a_reason_to_fall_back() {
        let cooldown = Cooldown::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/uni.ws", listener.local_addr().unwrap());
        tokio::spawn(fake_uniproxy(listener));
        let (alice, seen) = fake_alice(vec![(6, 10), (1, 20)]);
        let err = say_at(&url, alice, &cooldown, "Привет", "alena", "ru", 1.0, "", fallback_on()).await.unwrap_err();
        assert_eq!(err, "Яндекс не знает голос «alena»");
        assert!(!cooldown.direct_blocked(Instant::now()));
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn alice_error_for_an_unknown_voice_is_a_voice_error() {
        let cooldown = Cooldown::default();
        let (alice, _) = fake_alice(vec![(4, 10)]);
        let err = say_at(DEAD, alice, &cooldown, "Привет", "alena", "ru", 1.0, "", fallback_on()).await.unwrap_err();
        assert_eq!(err, "Яндекс не знает голос «alena»");
        let (alice, _) = fake_alice(vec![(4, 10)]);
        let err = say_at(DEAD, alice, &Cooldown::default(), "Привет", "zahar", "ru", 1.0, "", fallback_on()).await.unwrap_err();
        assert_eq!(err, "Алиса не смогла озвучить фразу");
    }

    #[tokio::test]
    async fn fallback_can_be_switched_off() {
        let (alice, seen) = fake_alice(vec![(6, 10), (1, 20)]);
        let fb = Fallback { enabled: false, speaking: Arc::new(AtomicBool::new(false)) };
        let err = say_at(DEAD, alice, &Cooldown::default(), "Привет", "zahar", "ru", 1.0, "", fb).await.unwrap_err();
        assert!(err.starts_with("Нет связи с синтезом Яндекса"), "{err}");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn speaking_flag_is_up_while_alice_talks_and_down_after() {
        let (alice, _) = fake_alice(vec![(6, 20), (1, 400)]);
        let fb = fallback_on();
        let flag = fb.speaking.clone();
        let task = tokio::spawn(async move { say_at(DEAD, alice, &Cooldown::default(), "Привет", "zahar", "ru", 1.0, "", fb).await });
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(flag.load(Ordering::SeqCst), "микрофон должен быть закрыт, пока говорит Алиса");
        assert_eq!(task.await.unwrap(), Ok(Spoken::ByAlice));
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn dropping_the_reply_stops_alice() {
        let (alice, seen) = fake_alice(vec![(6, 20)]);
        let fb = fallback_on();
        let flag = fb.speaking.clone();
        let spoken = tokio::time::timeout(
            Duration::from_millis(400),
            say_at(DEAD, alice, &Cooldown::default(), "Длинная фраза", "zahar", "ru", 1.0, "", fb),
        )
        .await;
        assert!(spoken.is_err(), "реплику оборвали (перебили или «стоп»)");
        assert!(!flag.load(Ordering::SeqCst));
        let cancel = crate::alice::test_cancel_frame();
        let mut got = false;
        for _ in 0..40 {
            if contains(&seen.lock().unwrap(), &cancel) {
                got = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(got, "Алисе ушла команда остановки");
    }

    #[test]
    fn estimate_grows_with_text_and_is_capped() {
        assert!(speech_estimate("да") < speech_estimate(&"слово ".repeat(40)));
        assert_eq!(speech_estimate(&"а".repeat(100_000)), Duration::from_secs(120));
    }

    /// Живая проверка на настоящем сервере Яндекса (нужен интернет): `cargo test -- --ignored station_live`.
    #[tokio::test]
    #[ignore]
    async fn station_live_zahar_says_hello() {
        let pcm = synthesize("Привет, я Джарвис", "zahar", "ru", 1.0, "").await.unwrap();
        assert!(pcm.len() > 24000 * 2 / 2, "слишком короткий звук: {} байт", pcm.len());
        let samples: Vec<i16> = pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak > 1000, "тишина, пик {peak}");
    }
}
