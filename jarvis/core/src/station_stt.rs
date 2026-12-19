//! «Распознавание станции»: речь в текст тем же облачным распознаванием Яндекса (ASR на uniproxy), которым пользуется
//! штатная Алиса. Без ключей и подключений: колонка и так ходит на `uniproxy.alice.yandex.net`.
//!
//! Обмен (JSON по WebSocket, бинарные кадры — звук):
//!   → `{"event":{"header":{"namespace":"ASR","name":"Recognize","messageId":ID,"streamId":1},"payload":{"lang","topic",
//!     "format":"audio/x-pcm;bit=16;rate=16000","punctuation":true,"advancedASROptions":{"partial_results":true}}}}`
//!   → бинарные кадры: 4 байта номера потока (big-endian, 1) + PCM s16le 16 кГц моно
//!   → `{"streamcontrol":{"messageId","streamId":1,"action":0,"reason":0}}` — звук закончился
//!   ← `{"directive":{"header":{"namespace":"ASR","name":"Result"},"payload":{"recognition":[{"normalized":"…"}],"endOfUtt":true,
//!     "responseCode":"OK"}}}`; промежуточные результаты идут с `endOfUtt:false`.
//! Ошибка (например, неизвестная модель) приходит как `System.EventException`.
//!
//! Модель `quasar-general` — та, что указана в конфиге станции (`shortRecognizerModel`); она лучше `general` на коротких командах
//! (у `general` в начале фразы появляется «алиса»). Целая реплика уходит быстрее реального времени: 20 секунд речи
//! распознаются примерно за 3 секунды.

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

pub const ID: &str = "station";
pub const RATE: usize = 16000;

const TOPIC: &str = "quasar-general";
const FORMAT: &str = "audio/x-pcm;bit=16;rate=16000";
const STREAM_ID: u32 = 1;
/// Кадр звука: 100 мс.
const FRAME_BYTES: usize = RATE / 10 * 2;
/// Дольше одной реплики Алиса не слушает; защита от случайно огромного звука.
const MAX_SECONDS: usize = 120;
/// Сколько ждать итог после конца звука.
const RESULT_TIMEOUT: Duration = Duration::from_secs(20);

fn lang_tag(language: &str) -> &'static str {
    match language.trim().to_ascii_lowercase().split(['-', '_']).next().unwrap_or("") {
        "en" => "en-US",
        "tr" => "tr-TR",
        "uk" => "uk-UA",
        "kk" => "kk-KZ",
        _ => "ru-RU",
    }
}

fn recognize_event(message_id: &str, lang: &str) -> String {
    json!({"event": {
        "header": {"namespace": "ASR", "name": "Recognize", "messageId": message_id, "streamId": STREAM_ID},
        "payload": {
            "lang": lang,
            "topic": TOPIC,
            "format": FORMAT,
            "punctuation": true,
            // без промежуточных результатов сервер на длинных репликах возвращает пустой итог
            "advancedASROptions": {"partial_results": true},
        },
    }})
    .to_string()
}

fn end_event() -> String {
    json!({"streamcontrol": {"messageId": crate::station_tts::message_id(), "streamId": STREAM_ID, "action": 0, "reason": 0}}).to_string()
}

/// Что сервер сообщил текстовым кадром.
#[derive(Debug, PartialEq)]
enum Note {
    /// Итог распознавания (`endOfUtt`): лучшая гипотеза (может быть пустой — тишина).
    Final(String),
    /// Промежуточный результат или не относящееся к делу.
    Other,
    Error(String),
}

fn parse_note(text: &str) -> Note {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return Note::Other };
    let Some(d) = v.get("directive") else { return Note::Other };
    match d["header"]["name"].as_str() {
        Some("Result") => {
            let p = &d["payload"];
            match p["responseCode"].as_str() {
                Some("OK") | None => {}
                Some(code) => return Note::Error(format!("код {code}")),
            }
            if p["endOfUtt"].as_bool() == Some(true) {
                let best = p["recognition"][0]["normalized"].as_str().unwrap_or("").trim().to_string();
                Note::Final(best)
            } else {
                Note::Other
            }
        }
        Some("EventException") | Some("Error") => {
            Note::Error(d["payload"]["error"]["message"].as_str().unwrap_or("ошибка распознавания").to_string())
        }
        _ => Note::Other,
    }
}

fn friendly_error(raw: &str) -> String {
    if raw.contains("Unknown asr backend") {
        return "Яндекс не знает такую модель распознавания".to_string();
    }
    let clipped: String = raw.chars().take(200).collect();
    format!("Распознавание Яндекса отклонило запрос: {clipped}")
}

/// Реплика (PCM s16le 16 кГц моно) → текст на настоящем сервере; нужна живой проверке.
#[cfg(test)]
async fn transcribe(pcm: &[i16], language: &str) -> Result<String, String> {
    transcribe_at(crate::station_tts::URL, pcm, language, RESULT_TIMEOUT).await
}

async fn transcribe_at(url: &str, pcm: &[i16], language: &str, result_timeout: Duration) -> Result<String, String> {
    if pcm.is_empty() {
        return Ok(String::new());
    }
    if pcm.len() > RATE * MAX_SECONDS {
        return Err("Реплика слишком длинная для распознавания".into());
    }
    let mut ws = crate::station_tts::connect(url).await.map_err(|e| e.replace("синтезом", "распознаванием"))?;
    let closed = || "Распознавание Яндекса закрыло соединение".to_string();
    ws.send(Message::text(recognize_event(&crate::station_tts::message_id(), lang_tag(language))))
        .await
        .map_err(|_| closed())?;
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    for chunk in bytes.chunks(FRAME_BYTES) {
        let mut frame = STREAM_ID.to_be_bytes().to_vec();
        frame.extend_from_slice(chunk);
        ws.send(Message::binary(frame)).await.map_err(|_| closed())?;
    }
    ws.send(Message::text(end_event())).await.map_err(|_| closed())?;
    loop {
        let next = tokio::time::timeout(result_timeout, ws.next())
            .await
            .map_err(|_| "Распознавание Яндекса не ответило вовремя".to_string())?;
        match next {
            Some(Ok(Message::Text(t))) => match parse_note(t.as_str()) {
                Note::Final(text) => {
                    let _ = ws.close(None).await;
                    return Ok(text);
                }
                Note::Error(raw) => return Err(friendly_error(&raw)),
                Note::Other => {}
            },
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Err(closed()),
            Some(Ok(_)) => {}
        }
    }
}

/// Звук из WAV: 16 бит, моно или стерео; частота приводится к 16 кГц.
pub fn pcm_from_wav(wav: &[u8]) -> Result<Vec<i16>, String> {
    const BAD: &str = "Нужен WAV 16 бит";
    if wav.len() < 44 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(BAD.into());
    }
    let (mut channels, mut rate, mut bits, mut format) = (0u16, 0u32, 0u16, 0u16);
    let mut pos = 12;
    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size = u32::from_le_bytes(wav[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 16 <= wav.len() {
            format = u16::from_le_bytes([wav[body], wav[body + 1]]);
            channels = u16::from_le_bytes([wav[body + 2], wav[body + 3]]);
            rate = u32::from_le_bytes(wav[body + 4..body + 8].try_into().unwrap());
            bits = u16::from_le_bytes([wav[body + 14], wav[body + 15]]);
        } else if id == b"data" {
            if format != 1 || bits != 16 || !(1..=2).contains(&channels) || rate == 0 {
                return Err(BAD.into());
            }
            // длина в заголовке потокового WAV может быть нулевой или завышенной
            let end = if size == 0 || body + size > wav.len() { wav.len() } else { body + size };
            let samples: Vec<i16> = wav[body..end].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            let mono: Vec<i16> = if channels == 2 {
                samples.chunks_exact(2).map(|c| ((c[0] as i32 + c[1] as i32) / 2) as i16).collect()
            } else {
                samples
            };
            return Ok(resample(&mono, rate as usize));
        }
        pos = body + size + (size & 1);
    }
    Err(BAD.into())
}

fn resample(pcm: &[i16], from: usize) -> Vec<i16> {
    if from == RATE || pcm.is_empty() {
        return pcm.to_vec();
    }
    let out_len = pcm.len() * RATE / from;
    let last = pcm.len() - 1;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * from as f64 / RATE as f64;
            let idx = (pos as usize).min(last);
            let next = (idx + 1).min(last);
            let frac = pos - idx as f64;
            (pcm[idx] as f64 * (1.0 - frac) + pcm[next] as f64 * frac).round() as i16
        })
        .collect()
}

/// Запрос в формате распознающих плагинов (`audio_b64` — WAV, `language`) → `{"text"}`.
pub async fn recognize(request: &Value) -> Result<Value, String> {
    recognize_at(crate::station_tts::URL, request).await
}

async fn recognize_at(url: &str, request: &Value) -> Result<Value, String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    let wav = B64
        .decode(request["audio_b64"].as_str().unwrap_or(""))
        .map_err(|_| "Неверный звук для распознавания".to_string())?;
    let pcm = pcm_from_wav(&wav)?;
    let text = transcribe_at(url, &pcm, request["language"].as_str().unwrap_or("ru"), RESULT_TIMEOUT).await?;
    Ok(json!({"text": text}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn wav_of(pcm: &[i16], rate: u32, channels: u16) -> Vec<u8> {
        let size = (pcm.len() * 2) as u32;
        let mut w = b"RIFF".to_vec();
        w.extend((size + 36).to_le_bytes());
        w.extend(b"WAVEfmt ");
        w.extend(16u32.to_le_bytes());
        w.extend(1u16.to_le_bytes());
        w.extend(channels.to_le_bytes());
        w.extend(rate.to_le_bytes());
        w.extend((rate * 2 * channels as u32).to_le_bytes());
        w.extend((2 * channels).to_le_bytes());
        w.extend(16u16.to_le_bytes());
        w.extend(b"data");
        w.extend(size.to_le_bytes());
        w.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
        w
    }

    #[test]
    fn languages_map_to_tags() {
        assert_eq!(lang_tag("ru"), "ru-RU");
        assert_eq!(lang_tag("en"), "en-US");
        assert_eq!(lang_tag("EN_us"), "en-US");
        assert_eq!(lang_tag(""), "ru-RU");
    }

    #[test]
    fn recognize_event_has_the_documented_fields() {
        let v: Value = serde_json::from_str(&recognize_event("id1", "ru-RU")).unwrap();
        let h = &v["event"]["header"];
        assert_eq!((h["namespace"].as_str(), h["name"].as_str(), h["streamId"].as_u64()), (Some("ASR"), Some("Recognize"), Some(1)));
        let p = &v["event"]["payload"];
        assert_eq!(p["topic"], "quasar-general");
        assert_eq!(p["format"], "audio/x-pcm;bit=16;rate=16000");
        assert_eq!(p["lang"], "ru-RU");
        assert_eq!(p["advancedASROptions"]["partial_results"], true, "иначе длинные реплики приходят пустыми");
        let end: Value = serde_json::from_str(&end_event()).unwrap();
        assert_eq!((end["streamcontrol"]["streamId"].as_u64(), end["streamcontrol"]["action"].as_u64()), (Some(1), Some(0)));
    }

    #[test]
    fn parses_partial_final_and_errors() {
        let partial = r#"{"directive":{"payload":{"recognition":[{"normalized":"приве"}],"endOfUtt":false,"responseCode":"OK"},"header":{"name":"Result","namespace":"ASR"}}}"#;
        assert_eq!(parse_note(partial), Note::Other);
        let fin = r#"{"directive":{"payload":{"recognition":[{"normalized":"  Привет, Джарвис  "},{"normalized":"другое"}],"endOfUtt":true,"responseCode":"OK"},"header":{"name":"Result","namespace":"ASR"}}}"#;
        assert_eq!(parse_note(fin), Note::Final("Привет, Джарвис".into()));
        let silence = r#"{"directive":{"payload":{"recognition":[{"normalized":""}],"endOfUtt":true,"responseCode":"OK"},"header":{"name":"Result"}}}"#;
        assert_eq!(parse_note(silence), Note::Final(String::new()));
        let bad = r#"{"directive":{"payload":{"recognition":[],"endOfUtt":true,"responseCode":"BadAudio"},"header":{"name":"Result"}}}"#;
        assert!(matches!(parse_note(bad), Note::Error(m) if m.contains("BadAudio")));
        let exc = r#"{"directive":{"payload":{"error":{"message":"x Unknown asr backend: asr_ru-ru_foo"}},"header":{"name":"EventException"}}}"#;
        assert!(matches!(parse_note(exc), Note::Error(m) if m.contains("Unknown asr backend")));
        assert_eq!(parse_note("не json"), Note::Other);
        assert_eq!(friendly_error("Unknown asr backend: x"), "Яндекс не знает такую модель распознавания");
    }

    #[test]
    fn wav_is_decoded_downmixed_and_resampled() {
        let mono16 = wav_of(&[1, 2, 3, 4], 16000, 1);
        assert_eq!(pcm_from_wav(&mono16).unwrap(), [1, 2, 3, 4]);
        let stereo = wav_of(&[10, 30, 20, 40], 16000, 2);
        assert_eq!(pcm_from_wav(&stereo).unwrap(), [20, 30]);
        let up = pcm_from_wav(&wav_of(&vec![100; 480], 48000, 1)).unwrap();
        assert_eq!(up.len(), 160);
        // потоковый WAV с нулевой длиной данных
        let mut streamed = wav_of(&[5, 6, 7], 16000, 1);
        streamed[40..44].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(pcm_from_wav(&streamed).unwrap(), [5, 6, 7]);
        assert!(pcm_from_wav(b"not a wav at all, not a wav at all, not a wav at all!").is_err());
        let mut eight_bit = wav_of(&[1, 2], 16000, 1);
        eight_bit[34..36].copy_from_slice(&8u16.to_le_bytes());
        assert!(pcm_from_wav(&eight_bit).is_err());
    }

    /// Поддельный uniproxy: принимает Recognize и звук, после streamcontrol отвечает промежуточным и итоговым результатом.
    async fn fake_asr(listener: TcpListener, script: &'static str) {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let (mut frames, mut bytes, mut lang) = (0usize, 0usize, String::new());
        while let Some(Ok(msg)) = ws.next().await {
            match msg {
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    if v["event"]["header"]["name"] == "Recognize" {
                        lang = v["event"]["payload"]["lang"].as_str().unwrap().to_string();
                    } else if v.get("streamcontrol").is_some() {
                        match script {
                            "ok" => {
                                let partial = json!({"directive":{"payload":{"recognition":[{"normalized":"прив"}],"endOfUtt":false,"responseCode":"OK"},"header":{"name":"Result"}}});
                                ws.send(Message::text(partial.to_string())).await.unwrap();
                                let text = format!("кадров {frames}, байт {bytes}, язык {lang}");
                                let fin = json!({"directive":{"payload":{"recognition":[{"normalized":text}],"endOfUtt":true,"responseCode":"OK"},"header":{"name":"Result"}}});
                                ws.send(Message::text(fin.to_string())).await.unwrap();
                            }
                            "error" => {
                                let e = json!({"directive":{"payload":{"error":{"message":"scope=ASR_ROUTER Unknown asr backend: asr_ru-ru_x"}},"header":{"name":"EventException"}}});
                                ws.send(Message::text(e.to_string())).await.unwrap();
                            }
                            _ => {} // молчим: проверка таймаута
                        }
                    }
                }
                Message::Binary(b) => {
                    assert_eq!(&b[..4], &1u32.to_be_bytes(), "номер потока в начале кадра");
                    frames += 1;
                    bytes += b.len() - 4;
                }
                _ => {}
            }
        }
    }

    async fn serve(script: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/uni.ws", listener.local_addr().unwrap());
        tokio::spawn(fake_asr(listener, script));
        url
    }

    #[tokio::test]
    async fn sends_audio_in_frames_and_returns_the_final_text() {
        let url = serve("ok").await;
        // 0,35 с звука: 3 полных кадра по 100 мс и неполный
        let pcm = vec![1000i16; 5600];
        let text = transcribe_at(&url, &pcm, "ru", Duration::from_secs(5)).await.unwrap();
        assert_eq!(text, "кадров 4, байт 11200, язык ru-RU");
        let url = serve("ok").await;
        let text = transcribe_at(&url, &vec![5i16; 1600], "en", Duration::from_secs(5)).await.unwrap();
        assert!(text.ends_with("язык en-US"), "{text}");
    }

    #[tokio::test]
    async fn server_error_becomes_readable_message() {
        let url = serve("error").await;
        let err = transcribe_at(&url, &vec![5i16; 1600], "ru", Duration::from_secs(5)).await.unwrap_err();
        assert_eq!(err, "Яндекс не знает такую модель распознавания");
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        let url = serve("silent").await;
        let err = transcribe_at(&url, &vec![5i16; 1600], "ru", Duration::from_millis(300)).await.unwrap_err();
        assert_eq!(err, "Распознавание Яндекса не ответило вовремя");
    }

    #[tokio::test]
    async fn unreachable_server_and_empty_audio() {
        let err = transcribe_at("http://127.0.0.1:9/uni.ws", &vec![5i16; 1600], "ru", Duration::from_secs(1)).await.unwrap_err();
        assert!(err.starts_with("Нет связи с распознаванием Яндекса"), "{err}");
        assert_eq!(transcribe_at("http://127.0.0.1:9/uni.ws", &[], "ru", Duration::from_secs(1)).await.unwrap(), "");
        let long = vec![0i16; RATE * MAX_SECONDS + 1];
        assert!(transcribe_at("http://127.0.0.1:9/uni.ws", &long, "ru", Duration::from_secs(1)).await.is_err());
    }

    #[tokio::test]
    async fn recognize_takes_a_wav_request_like_a_plugin() {
        use base64::Engine as _;
        let url = serve("ok").await;
        let wav = wav_of(&vec![7i16; 3200], 16000, 1);
        let request = json!({"audio_b64": base64::engine::general_purpose::STANDARD.encode(wav), "language": "en"});
        let got = recognize_at(&url, &request).await.unwrap();
        assert_eq!(got["text"], "кадров 2, байт 6400, язык en-US");
        assert!(recognize_at(&url, &json!({"audio_b64": "###"})).await.is_err());
        let not_wav = base64::engine::general_purpose::STANDARD.encode(b"hello hello hello hello hello hello hello hello");
        assert_eq!(recognize_at(&url, &json!({"audio_b64": not_wav})).await.unwrap_err(), "Нужен WAV 16 бит");
    }

    /// Живая проверка на настоящем сервере Яндекса: `cargo test -- --ignored station_stt_live`.
    #[tokio::test]
    #[ignore]
    async fn station_stt_live_silence_does_not_crash() {
        let text = transcribe(&vec![0i16; 16000], "ru").await.unwrap();
        assert!(text.chars().count() < 30);
    }
}
