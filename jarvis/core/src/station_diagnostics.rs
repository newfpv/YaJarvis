use crate::{engine::Engine, web::diagnostics};
use serde_json::{Value, json};

const YOUTUBE_ALSA_MESSAGE: &str = "YouTube: воспроизведение ALSA не принимает звук";

pub fn inspect(
    engine: &Engine,
    section: &str,
    source: Option<&str>,
    limit: Option<u32>,
) -> Result<Value, &'static str> {
    let data = match section {
        "status" => json!({
            "station_model": crate::hardware::station_model().name,
            "jarvis_version": crate::version(),
            "system": crate::telemetry::snapshot(&engine.data),
            "mic": {
                "online": engine.mic.online(),
                "muted": engine.mic.is_muted(),
                "why_offline": engine.mic.why(),
                "delivery": engine.mic.delivery(),
                "channels": crate::mic_stats::health(),
            },
            "wake_model_ready": engine.listener.ready.load(std::sync::atomic::Ordering::Relaxed),
            "initial_audio": engine.initial_audio_diag(),
            "dialog_active": engine.talking(),
            "music_playing": engine.music_playing(),
            "plugins": engine.host.summary(),
            "running_plugins": engine.host.running_ids(),
        }),
        "settings" => settings(engine),
        "logs" => {
            let source = source.unwrap_or("jarvis");
            if !matches!(source, "jarvis" | "alice" | "media") {
                return Err("Неизвестный источник журнала");
            }
            let path = diagnostics::log_path(&engine.data, source);
            let lines = diagnostics::tail(&path, 400, "").map_err(|_| "Журнал недоступен")?;
            let last_youtube_alsa_error = if source == "jarvis" {
                diagnostics::tail(&path, 16, &YOUTUBE_ALSA_MESSAGE.to_lowercase())
                    .ok()
                    .into_iter()
                    .flatten()
                    .rev()
                    .filter_map(|line| log_event(&line, source))
                    .find(|event| event["code"] == "youtube_alsa_write_failed")
            } else {
                None
            };
            let limit = limit.unwrap_or(50).clamp(1, 100) as usize;
            let secrets = engine.store.with(diagnostics::collect_secrets);
            let private_words = engine.store.with(diagnostics::private_words);
            let errors = lines
                .iter()
                .rev()
                .filter_map(|line| log_error(line, source, &secrets, &private_words))
                .take(limit)
                .collect::<Vec<_>>();
            json!({
                "source": source,
                "scanned_lines": lines.len(),
                "error_count": errors.len(),
                "errors": errors,
                "last_youtube_alsa_error": last_youtube_alsa_error,
                "events": lines.iter().rev().filter_map(|line| log_event(line, source)).take(limit).collect::<Vec<_>>(),
            })
        }
        _ => return Err("Неизвестный раздел диагностики"),
    };
    Ok(json!({
        "observed_at": jiff::Timestamp::now().to_string(),
        "data": data,
    }))
}

fn settings(engine: &Engine) -> Value {
    let dialog = engine.store.dialog_profile_id();
    engine.store.with(|s| {
        let active = s.active_profile();
        let profile = dialog.as_deref()
            .and_then(|id| s.profiles.iter().find(|p| p.id == id))
            .unwrap_or(&active);
        let classic = profile.is_classic();
        let stt = profile.effective_stt_engine();
        let stt_model = crate::settings::batch_stt_model(stt, &profile.stt_model);
        let secrets = diagnostics::collect_secrets(s);
        let id = |value| identifier(value, &secrets);
        json!({
            "active_profile_number": s.profiles.iter().position(|p| p.id == active.id).map(|i| i + 1),
            "voice_profile_number": s.profiles.iter().position(|p| p.id == profile.id).map(|i| i + 1),
            "engine": id(&profile.engine),
            "voice_mode": if classic { "classic" } else { "live" },
            "live_model": (!classic).then(|| id(&profile.live_model)).flatten(),
            "stt_engine": classic.then(|| id(stt)).flatten(),
            "stt_model": classic.then(|| id(stt_model)).flatten(),
            "stt_silence_s": classic.then(|| profile.effective_stt_silence_s()),
            "llm_engine": id(profile.effective_llm_engine()),
            "llm_model": id(profile.effective_llm_model()),
            "tts_engine": classic.then(|| id(profile.effective_tts_engine())).flatten(),
            "language": id(&s.language),
            "wake_enabled": s.wake_enabled,
            "wake_sensitivity": s.wake_sensitivity,
            "wake_check": s.wake_check,
            "wake_reply_enabled": s.wake_reply_enabled,
            "mic_gain_db": s.mic_gain_db,
            "mic_boost_db": s.mic_boost_db,
            "voice_barge_in": s.voice_barge_in,
            "follow_up_s": s.follow_up_s,
            "idle_s": profile.effective_idle_s(),
            "after_reply": profile.after_reply().as_str(),
            "standalone_no_alice": s.standalone_no_alice,
            "dnd_now": s.dnd(),
            "voice_volume": s.volume,
            "music_volume": s.music_volume,
            "music_source": id(&s.music_source),
        })
    })
}

fn identifier<'a>(value: &'a str, secrets: &[String]) -> Option<&'a str> {
    (!value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
        && !value.contains("://")
        && diagnostics::redact_secrets(value, secrets) == value)
        .then_some(value)
}

// Возвращаем фиксированные коды: даже сообщение об ошибке может содержать реплику или токен.
fn log_error(
    line: &str,
    source: &str,
    secrets: &[String],
    private_words: &[String],
) -> Option<Value> {
    let lower = line.to_lowercase();
    if ![
        "error",
        "failed",
        "failure",
        "panic",
        "exception",
        "timeout",
        "timed out",
        "ошиб",
        "не принимает",
        "не удалось",
        "сбой",
        "underrun",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return None;
    }
    let time_local = line
        .get(..19)
        .and_then(|time| jiff::civil::DateTime::strptime("%Y/%m/%d %H:%M:%S", time).ok());
    let message = if time_local.is_some() {
        line.get(20..)?
    } else {
        line
    };
    let known = log_event(line, source);
    let code = known
        .as_ref()
        .and_then(|event| event["code"].as_str())
        .unwrap_or("unknown");
    let mut result = json!({
        "source": source,
        "time_local": time_local.map(|t| t.to_string()),
        "code": code,
    });
    if code == "youtube_alsa_write_failed" {
        result["message"] = YOUTUBE_ALSA_MESSAGE.into();
    }
    let _ = (message, secrets, private_words);
    Some(result)
}

fn log_event(line: &str, source: &str) -> Option<Value> {
    let local_time = line
        .get(..19)
        .and_then(|time| jiff::civil::DateTime::strptime("%Y/%m/%d %H:%M:%S", time).ok());
    let message = if local_time.is_some() {
        line.get(20..)?
    } else {
        line
    };
    if source == "jarvis" && message == YOUTUBE_ALSA_MESSAGE {
        return Some(json!({
            "time_local": local_time.map(|t| t.to_string()),
            "code": "youtube_alsa_write_failed",
            "message": YOUTUBE_ALSA_MESSAGE,
        }));
    }
    let code = if source == "jarvis" {
        local_time?;
        if let Some(fields) = message.strip_prefix("диагностика голоса: ") {
            let code = fields
                .split_ascii_whitespace()
                .nth(2)?
                .strip_prefix("code=")?;
            match code {
                "missing_config" => "voice_missing_config",
                "auth_invalid" | "access_denied" => "voice_auth",
                "policy_blocked" | "region_blocked" => "voice_provider_restricted",
                "quota_minute" | "quota_daily" | "quota_exceeded" | "chatgpt_voice_limit" => {
                    "voice_quota"
                }
                "billing_required" => "voice_billing",
                "model_unavailable" | "provider_busy" => "voice_provider_unavailable",
                "vpn_blocked" | "rtc_connect" | "network_error" | "stream_dropped" => {
                    "voice_connection"
                }
                "audio_error" => "voice_audio_error",
                _ => "voice_error",
            }
        } else if let Some((_, detail)) = message
            .strip_prefix("классический STT (")
            .and_then(|s| s.split_once("): "))
        {
            match detail {
                "пустой результат" => "stt_empty",
                "речь распознана" => "stt_recognized",
                _ => "stt_error",
            }
        } else if message.starts_with("Джарвис: активация (") {
            "wake_detected"
        } else if message.starts_with("Джарвис: активация отменена контрактивацией")
        {
            "wake_cancelled"
        } else if message.starts_with("микрофон") && message.ends_with(" — повтор через 3 с")
        {
            "mic_reconnecting"
        } else if message == "слово активации: распознаватель получает сигнал микрофона"
        {
            "wake_receiving_audio"
        } else if message == "слово активации: при запуске микрофон выключен"
        {
            "mic_muted_at_start"
        } else if message == "слово активации: при запуске голосовая активация выключена"
        {
            "wake_disabled_at_start"
        } else {
            let message = message.to_lowercase();
            if message.starts_with("вызов инструмента") || message.starts_with("инструмент плагина")
            {
                return None;
            }
            if message.starts_with("плагины: ") && message.contains("процесс завершился")
            {
                "plugin_exited"
            } else if message.starts_with("плагины: ") && message.contains("перезапуск не удался")
            {
                "plugin_restart_failed"
            } else if message.contains("таймаут")
                || message.contains("timeout")
                || message.contains("timed out")
            {
                "timeout"
            } else if message.contains("ошибка") || message.contains("failed") {
                "error"
            } else {
                return None;
            }
        }
    } else {
        let message = message.to_ascii_lowercase();
        if message.contains("underrun") {
            "audio_underrun"
        } else if message.contains("timeout") || message.contains("timed out") {
            "timeout"
        } else if message.contains("error") || message.contains("failed") {
            "error"
        } else {
            return None;
        }
    };
    Some(json!({
        "time_local": local_time.map(|t| t.to_string()),
        "code": code,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_youtube_alsa_error_from_stderr_without_a_timestamp() {
        let line = "YouTube: воспроизведение ALSA не принимает звук";
        let event = log_event(line, "jarvis").unwrap();
        assert_eq!(event["code"], "youtube_alsa_write_failed");
        assert_eq!(event["message"], line);
        assert!(event["time_local"].is_null());
        let dated = log_event(&format!("2026/12/26 15:04:05 {line}"), "jarvis").unwrap();
        assert_eq!(dated["time_local"], "2026-12-26T15:04:05");
        assert!(log_event(&format!("{line}: private payload"), "jarvis").is_none());
    }

    #[test]
    fn returns_unclassified_error_lines_with_scrubbed_text() {
        let line = "2026/12/26 15:04:05 YouTube: неизвестный сбой, token=secret";
        let error = log_error(line, "jarvis", &["secret".into()], &[]).unwrap();
        assert_eq!(error["source"], "jarvis");
        assert_eq!(error["time_local"], "2026-12-26T15:04:05");
        assert_eq!(error["code"], "unknown");
        assert!(error.get("message").is_none());
        assert!(log_error("обычная строка", "jarvis", &[], &[]).is_none());
    }

    #[test]
    fn logs_only_expose_time_and_known_codes() {
        let at = "2026/12/26 15:04:05";
        assert_eq!(
            log_event(
                &format!("{at} классический STT (vosk): текст и Bearer secret"),
                "jarvis"
            ),
            Some(json!({"time_local": "2026-12-26T15:04:05", "code": "stt_error"})),
        );
        assert_eq!(
            log_event(
                &format!("{at} классический STT (vosk): пустой результат"),
                "jarvis"
            )
            .unwrap()["code"],
            "stt_empty",
        );
        assert_eq!(
            log_event(&format!("{at} диагностика голоса: provider=voice stage=connect code=auth_invalid detail=secret"), "jarvis")
                .unwrap()["code"],
            "voice_auth",
        );
        assert!(log_event(&format!("{at} инструмент плагина → timeout"), "jarvis").is_none());
        assert!(log_event("multiline private text with error", "jarvis").is_none());
        assert_eq!(
            log_event(
                &format!("{at} Джарвис: активация (слово «личное» )"),
                "jarvis"
            )
            .unwrap()["code"],
            "wake_detected",
        );
        assert_eq!(
            identifier("gpt-4o-mini-transcribe", &[]),
            Some("gpt-4o-mini-transcribe")
        );
        assert_eq!(identifier("private-key", &["private-key".into()]), None);
        assert_eq!(
            log_event("ALSA underrun with secret", "media"),
            Some(json!({"time_local": null, "code": "audio_underrun"})),
        );
    }
}
