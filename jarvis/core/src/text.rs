use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};

impl Engine {
    pub async fn text_turn(self: Arc<Self>, text: String, speak: bool) {
        let _ = self.text_turn_reply(text, speak, None).await;
    }

    pub async fn text_turn_reply(
        self: Arc<Self>,
        text: String,
        speak: bool,
        skip_plugin: Option<String>,
    ) -> Result<String, String> {
        let started = std::time::Instant::now();
        let source = skip_plugin.as_deref().unwrap_or("панель").to_string();
        let text = text.trim();
        if text.is_empty() {
            return Err("Пустой запрос".into());
        }
        let phrase = self.listener.phrase();
        let command = if phrase == crate::wake_profiles::DEFAULT_PHRASE {
            text.to_owned()
        } else {
            fastcmd::command_for_phrase(text, &phrase)
        };
        let command = command.as_str();
        if let Some(answer) = self.stopwatch_short_command(command, None) {
            return Ok(answer);
        }
        if !crate::multiroom::house::matches(command) && fastcmd::is_stop(command) {
            let e = self.clone();
            let all = fastcmd::stop_pauses_music(command, self.store.with(|s| s.stop_pauses_music));
            let _ = tokio::task::spawn_blocking(move || {
                if all {
                    e.stop_voice("написали стоп")
                } else {
                    e.end_chat("написали стоп")
                }
            })
            .await;
            self.journal.note("стоп", text, "");
            return Ok("Остановил.".into());
        }
        let s = self.store.get();
        // The text chat follows the selection in the assistant picker.
        // Saying a different wake word only overrides the spoken conversation.
        let p = s.active_profile();
        let p = crate::llm::subscription_profile(&self.host, &p).unwrap_or(p);
        let llm_engine = p.effective_llm_engine();
        let llm_model = p.effective_llm_model();
        let model = if !llm_model.is_empty() {
            llm_model
        } else if !llm_engine.is_empty() {
            llm_engine
        } else if !p.backend_model.is_empty() {
            &p.backend_model
        } else {
            &p.engine
        };
        let id = self.journal.new_turn("текст", model);
        self.journal.update(id, |t| {
            t.memory_scope = s.memory.separate.then(|| p.id.clone());
            t.profile = p.id.clone();
            t.text = text.into();
            t.live = true;
        });
        let epoch = self.speech_epoch.load(Ordering::SeqCst);
        let iot_sound = Arc::new(std::sync::Mutex::new(None::<String>));
        let alice_answers = AtomicBool::new(false);
        let work = async {
            if crate::hardware::has_battery() && crate::hardware::asks_battery(command) {
                return tokio::task::spawn_blocking(crate::hardware::battery_status).await.map_err(|e| e.to_string());
            }
            if let Some(action) = self.timers.stopwatch.command(command) {
                return Ok(self.timers.stopwatch.apply(action));
            }
            if fastcmd::resets_theme(command) {
                return Ok(self.store.reset_panel_theme().into());
            }
            if fastcmd::only_no_schedule_action(command) {
                return Ok("Ничего не менял.".into());
            }
            if fastcmd::restarts_self(command) {
                return Ok(self.restart_soon().into());
            }
            if crate::bluetooth::asks_status(command) {
                return Ok(crate::bluetooth::status_reply().await);
            }
            let ambilight_command = crate::engine::ambilight_command(text, &phrase);
            if let Some(answer) = crate::ambilight::voice(ambilight_command) {
                *iot_sound.lock().unwrap() = Some(command.to_string());
                return Ok(answer);
            }
            // Вслух — как голосом: Алиса ответит сама, пустой ответ это и значит.
            let answer = if speak { crate::multiroom::house::command_with_transcript(command, text).await }
                else { crate::multiroom::house::typed_command(command, text).await };
            if let Some(answer) = answer {
                if !answer.is_empty() { return Ok(answer); }
                alice_answers.store(true, Ordering::SeqCst);
                return Ok(crate::multiroom::house::ASKED_ALICE.into());
            }
            if let Some(answer) = crate::delayed::handle(command, &s.now()) {
                return Ok(answer);
            }
            if let Some(answer) = self.tools.timers.as_ref().and_then(|tm| tm.missed_reply(command, &s.now())) {
                return Ok(answer);
            }
            if crate::music::is_set_current_track_as_alarm(command) {
                return Ok(crate::music::set_current_track_as_default_alarm(
                    &self.music,
                    &self.host,
                    &self.store,
                    &self.data,
                )
                .await);
            }
            if (s.native_timers || s.standalone_no_alice)
                && let Some(answer) = self.tools.timers.as_ref().and_then(|tm| {
                    let now = s.now();
                    let default_dismiss = if s.alarm_button_only {
                        crate::timers::DismissMode::Button
                    } else {
                        crate::timers::DismissMode::Both
                    };
                    tm.handle_voice_with(command, &now, default_dismiss)
                })
            {
                return Ok(answer);
            }
            if let Some(answer)=crate::led::lamp_voice(command) {
                *iot_sound.lock().unwrap() = Some(command.to_string());
                return Ok(answer)
            }
            if let Some(question) = fastcmd::clarification(command) {
                return Ok(question.into());
            }
            match self.host.command_outcome_detail(command, skip_plugin.as_deref()).await {
                (crate::plugins::CommandOutcome::Handled(answer), by) => {
                    // Музыкальный плагин мог сам включить музыку быстрой командой: как и в голосовом
                    // пути, ядро должно подхватить его состояние, иначе spectrum и управление плеером
                    // не видят воспроизведение.
                    if let Some((id, state)) = by
                        && self.host.music_provider(&id).is_some()
                    {
                        let music = self.music.clone();
                        let host = self.host.clone();
                        tokio::spawn(async move { music.adopt_from_command(&host, &id, state).await });
                    }
                    return Ok(answer);
                }
                (crate::plugins::CommandOutcome::Passthrough, _) => {
                    if p.is_classic() && p.effective_llm_engine() == "local" {
                        return Ok("Локальный режим: команда не распознана.".into());
                    }
                    // Чат и Telegram детским режимом не ограничены, даже если рядом идёт голосовой разговор.
                    let (context, defs) = crate::tools::ASKED.scope(text.to_string(), self.tools.prepare_except(skip_plugin.as_deref())).await;
                    let instructions = format!(
                        "{}{}{}\n{context}",
                        self.instructions(&s, &p),
                        rules::TEXT_RULES,
                        rules::BACKEND_RULES
                    );
                    return crate::tools::ASKED.scope(text.to_string(), crate::llm::ask_with_pool(
                        &self.host,
                        &s,
                        &p,
                        &instructions,
                        text,
                        &self.tools,
                        defs,
                        Some(&self.gemini_pool),
                    ))
                    .await;
                }
                (crate::plugins::CommandOutcome::None, _) => {}
            }
            if let Some(answer) = self.music.control(&self.host, command).await {
                return Ok(answer);
            }
            if let Some(answer) = self.music.play_intent(&self.host, command).await {
                return Ok(answer);
            }
            if let Some(on) = crate::bluetooth::parse_bt_command(command) {
                return Ok(if on {
                    crate::bluetooth::enable_pairing(None).unwrap_or_else(|e| format!("Bluetooth: {e}"))
                } else {
                    crate::bluetooth::disable().unwrap_or_else(|e| format!("Bluetooth: {e}"))
                });
            }
            if !text.trim_end().ends_with('?') && let Some(va) = self.music.volume_action(command) {
                return Ok(match va {
                    crate::speakervol::VolumeAction::Channel(change) => change.reply(change.apply(&self.store)),
                    crate::speakervol::VolumeAction::Mute(m) => {
                        if crate::speakervol::set_mute(m).is_err() {
                            "Не удалось переключить звук.".into()
                        } else if m { "Звук выключен.".into() } else { "Звук включён.".into() }
                    }
                    crate::speakervol::VolumeAction::Set(lvl) => {
                        let _ = crate::speakervol::set_alice_volume(lvl);
                        self.leds.flash_volume(lvl);
                        format!("Громкость {lvl}.")
                    }
                    crate::speakervol::VolumeAction::Step(d) | crate::speakervol::VolumeAction::StationStep(d) => {
                        if matches!(va, crate::speakervol::VolumeAction::Step(_))
                            && let Some(step) = self.music.phone.volume_step(d).await {
                            step.flash(&self.leds);
                            return Ok(step.reply());
                        }
                        let next = crate::speakervol::step_volume(d);
                        self.leds.flash_volume(next);
                        format!("Громкость {next}.")
                    }
                });
            }
            if let Some(answer) = self.tools.ha_vacuum(command).await {
                return Ok(answer);
            }
            if let Some(r) = self.tools.fast_smart_home(command).await {
                if r.ok && r.silent {
                    *iot_sound.lock().unwrap() = Some(command.to_string());
                }
                return Ok(r.answer);
            }
            if !s.standalone_no_alice
                && let Some(command) = fastcmd::alice_skill_for_opts(
                    command,
                    crate::music::allow_alice_music(&self.host.music_providers(), s.alice_music_enabled(), command),
                    !s.native_timers,
                )
            {
                let answer = format!("Передал Алисе: {command}");
                tokio::task::spawn_blocking(move || alice::text(&command, false))
                    .await
                    .map_err(|e| e.to_string())??;
                return Ok(answer);
            }
            if p.is_classic() && p.effective_llm_engine() == "local" {
                return Ok("Локальный режим: команда не распознана.".into());
            }
            let (context, defs) = crate::tools::ASKED.scope(text.to_string(), self.tools.prepare_except(skip_plugin.as_deref())).await;
            let instructions = format!(
                "{}{}{}\n{context}",
                self.instructions(&s, &p),
                rules::TEXT_RULES,
                rules::BACKEND_RULES
            );
            crate::tools::ASKED.scope(text.to_string(), crate::llm::ask_with_pool(
                &self.host,
                &s,
                &p,
                &instructions,
                text,
                &self.tools,
                defs,
                Some(&self.gemini_pool),
            ))
            .await
        };
        let result = tokio::select! {
            value = tokio::time::timeout(Duration::from_secs(90), work) => {
                value.unwrap_or_else(|_| Err("Запрос не завершился за 90 с".into()))
            }
            _ = async {
                loop {
                    let wait = self.speech_notify.notified();
                    if self.speech_epoch.load(Ordering::SeqCst) != epoch { break; }
                    wait.await;
                }
            } => Err("Запрос отменён".into()),
        };
        self.journal.update(id, |t| {
            t.live = false;
            match &result {
                Ok(answer) => t.answer = answer.clone(),
                Err(error) => t.error = error.clone(),
            }
        });
        self.journal.remember(id);
        match &result {
            Ok(answer) => log::info!(
                "текст ({source}): ответ за {:.2} с ({} симв.)",
                started.elapsed().as_secs_f64(),
                answer.chars().count()
            ),
            Err(error) => log::warn!(
                "текст ({source}): ошибка за {:.2} с: {error}",
                started.elapsed().as_secs_f64()
            ),
        }
        if speak
            && !alice_answers.load(Ordering::SeqCst)
            && self.speech_epoch.load(Ordering::SeqCst) == epoch
            && let Ok(answer) = &result
        {
            let e = self.clone();
            let cmd = iot_sound.lock().unwrap().take();
            let text = answer.clone();
            let _ = tokio::task::spawn_blocking(move || match cmd {
                Some(cmd) => e.iot_earcon(&cmd, true),
                None => e.say_text(&text),
            })
            .await;
        }
        result
    }

    pub async fn transcribe_audio(
        &self,
        audio_b64: &str,
        format: &str,
        language: Option<&str>,
    ) -> Result<String, String> {
        let started = std::time::Instant::now();
        let fmt = format.trim().to_ascii_lowercase();
        let fmt = if fmt.is_empty() { "ogg" } else { fmt.as_str() };
        let mime = match fmt {
            "ogg" => "audio/ogg",
            "wav" => "audio/wav",
            "mp3" => "audio/mpeg",
            "m4a" => "audio/mp4",
            "webm" => "audio/webm",
            _ => return Err("Неподдерживаемый формат аудио (нужны ogg, wav, mp3, m4a или webm)".into()),
        };
        let clean_b64 = audio_b64.trim();
        let raw = B64
            .decode(clean_b64)
            .map_err(|_| "Некорректные данные аудио base64".to_string())?;
        if raw.is_empty() || raw.len() > 4 * 1024 * 1024 {
            return Err("Размер голосового сообщения: от 1 байта до 4 МБ".into());
        }

        let s = self.store.get();
        let p = s.active_profile();
        let keyterms = crate::settings::parse_stt_vocabulary(&p.stt_vocabulary);
        let lang = language
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .or_else(|| (!s.language.trim().is_empty()).then_some(s.language.trim()));

        #[derive(Clone, PartialEq, Eq)]
        enum SttProvider {
            ChatGpt,
            OpenAi,
            ElevenLabs,
            Gemini,
            CustomPlugin(String),
        }

        let classic_stt = p.effective_stt_engine();
        let has_chatgpt = matches!(fmt, "ogg" | "wav")
            && crate::chatgpt::signed_in(&s.chatgpt)
            && self.host.provider("chatgpt").is_ok();
        let has_openai = !s.openai_key.trim().is_empty() && self.host.provider("openai").is_ok();
        let has_eleven = !s.elevenlabs_key.trim().is_empty() && self.host.provider("elevenlabs").is_ok();
        let gemini_keys = crate::gemini_pool::effective_keys(&s.gemini_keys, &s.gemini_key);
        let has_gemini = !gemini_keys.is_empty() && self.host.provider("gemini").is_ok();
        let custom_stt = (!matches!(classic_stt, "" | "openai" | "elevenlabs" | "gemini")
            && fmt == "wav"
            && self.host.supports_stt(classic_stt))
        .then(|| SttProvider::CustomPlugin(classic_stt.to_string()));

        let mut candidates = Vec::new();
        let mut push_unique = |cand: SttProvider| {
            if !candidates.contains(&cand) {
                candidates.push(cand);
            }
        };

        if p.is_classic() {
            match classic_stt {
                "openai" if has_openai => push_unique(SttProvider::OpenAi),
                "elevenlabs" if has_eleven => push_unique(SttProvider::ElevenLabs),
                "gemini" if has_gemini => push_unique(SttProvider::Gemini),
                _ => {
                    if let Some(custom) = &custom_stt {
                        push_unique(custom.clone());
                    }
                }
            }
        } else {
            match p.engine.as_str() {
                "chatgpt" if has_chatgpt => push_unique(SttProvider::ChatGpt),
                "openai" | "live" | "" if has_openai => push_unique(SttProvider::OpenAi),
                "eleven_realtime" | "elevenlabs" if has_eleven => push_unique(SttProvider::ElevenLabs),
                "gemini" if has_gemini => push_unique(SttProvider::Gemini),
                _ => {}
            }
        }

        if has_chatgpt {
            push_unique(SttProvider::ChatGpt);
        }
        if has_openai {
            push_unique(SttProvider::OpenAi);
        }
        if has_eleven {
            push_unique(SttProvider::ElevenLabs);
        }
        if has_gemini {
            push_unique(SttProvider::Gemini);
        }
        if let Some(custom) = custom_stt {
            push_unique(custom);
        }

        if candidates.is_empty() {
            return Err("Для расшифровки голосовых подключите ChatGPT по подписке, OpenAI, ElevenLabs или Gemini в «Подключениях».".into());
        }

        let mut primary_err: Option<String> = None;
        for (idx, cand) in candidates.iter().enumerate() {
            let is_primary = idx == 0;
            let (name, res): (&str, Result<String, String>) = match cand {
                SttProvider::ChatGpt => {
                    let model_res = match self.host.provider("chatgpt") {
                        Ok(provider) => {
                            let res = provider
                                .request(
                                    "voice.transcribe",
                                    json!({
                                        "audio": clean_b64,
                                        "format": fmt,
                                        "language": lang.unwrap_or(""),
                                        "voice": p.voice
                                    }),
                                    Duration::from_secs(85),
                                )
                                .await;
                            let warm = provider.clone();
                            tokio::spawn(async move {
                                let _ = warm.request("voice.warm", json!({}), Duration::from_secs(5)).await;
                            });
                            res.and_then(|v| {
                                let t = v.as_str().or_else(|| v["text"].as_str()).unwrap_or("").trim();
                                if t.is_empty() {
                                    Err("Речь не распознана".into())
                                } else {
                                    Ok(t.to_string())
                                }
                            })
                        }
                        Err(err) => Err(err),
                    };
                    ("chatgpt", model_res)
                }
                SttProvider::OpenAi => {
                    let m = if is_primary && p.is_classic() { p.stt_model.as_str() } else { "" };
                    ("openai", stt_cloud(&self.host, "openai", &s.openai_key, clean_b64, fmt, m, lang, &keyterms).await)
                }
                SttProvider::ElevenLabs => {
                    let m = if is_primary && p.is_classic() { p.stt_model.as_str() } else { "" };
                    ("elevenlabs", stt_cloud(&self.host, "elevenlabs", &s.elevenlabs_key, clean_b64, fmt, m, lang, &keyterms).await)
                }
                SttProvider::Gemini => {
                    let configured = if is_primary && p.is_classic() {
                        crate::settings::batch_stt_model("gemini", &p.stt_model)
                    } else {
                        ""
                    };
                    (
                        "gemini",
                        stt_gemini(&self.host, &self.gemini_pool, &s, &gemini_keys, clean_b64, mime, lang, configured, &keyterms).await,
                    )
                }
                SttProvider::CustomPlugin(id) => {
                    let mut req = json!({
                        "audio_b64": clean_b64,
                        "format": "wav",
                        "rate": 16000,
                        "model": p.stt_model,
                        "language": lang.unwrap_or("")
                    });
                    if !keyterms.is_empty() {
                        req["keyterms"] = json!(keyterms);
                    }
                    let r = self
                        .host
                        .plugin_stt(id, req)
                        .await
                        .and_then(|v| {
                            let text = v.as_str().or_else(|| v["text"].as_str()).unwrap_or("").trim();
                            if text.is_empty() {
                                Err("Речь не распознана".into())
                            } else {
                                Ok(text.to_string())
                            }
                        });
                    (id.as_str(), r)
                }
            };

            match res {
                Ok(text) => {
                    log::info!("STT ({name}): распознано за {:.2} с", started.elapsed().as_secs_f64());
                    return Ok(text);
                }
                Err(err) => {
                    log::warn!("STT ({name}): ошибка: {err}");
                    if primary_err.is_none() {
                        primary_err = Some(err);
                    }
                }
            }
        }

        Err(primary_err.unwrap_or_else(|| {
            "Для расшифровки голосовых подключите ChatGPT по подписке, OpenAI, ElevenLabs или Gemini в «Подключениях».".into()
        }))
    }
}

async fn stt_cloud(
    host: &crate::plugins::Host,
    id: &str,
    key: &str,
    audio_b64: &str,
    format: &str,
    configured_model: &str,
    language: Option<&str>,
    keyterms: &[String],
) -> Result<String, String> {
    let model = crate::settings::batch_stt_model(id, configured_model);
    let mut req = json!({
        "op": "stt",
        "key": key,
        "model": model,
        "format": format,
        "language": language.unwrap_or(""),
        "audio": audio_b64
    });
    if !keyterms.is_empty() {
        req["keyterms"] = json!(keyterms);
    }
    let response = host
        .provider(id)?
        .request(id, req, Duration::from_secs(45))
        .await?;
    let text = response
        .as_str()
        .or_else(|| response["text"].as_str())
        .unwrap_or("")
        .trim();
    if text.is_empty() {
        Err("Речь не распознана".into())
    } else {
        Ok(text.to_string())
    }
}

/// Чем расшифровать запись. Модель не выбрана — та же, что в своём пайплайне, а за ней текстовые: прежние
/// 2.5 новым ключам уже не отвечают (#423).
fn stt_gemini_models(configured: &str) -> Vec<String> {
    use crate::{llm::{GEMINI_TEXT_FALLBACK, GEMINI_TEXT_MODEL}, settings::GEMINI_STT_DEFAULT_MODEL};
    let mut models: Vec<String> = match configured.trim() {
        "" => [GEMINI_STT_DEFAULT_MODEL, GEMINI_TEXT_FALLBACK, GEMINI_TEXT_MODEL].map(String::from).into(),
        chosen => [chosen, GEMINI_STT_DEFAULT_MODEL, "gemini-transcribe-1"].map(String::from).into(),
    };
    let mut seen = std::collections::HashSet::new();
    models.retain(|m| seen.insert(m.clone()));
    models
}

#[test]
fn voice_messages_use_models_that_still_answer() {
    let models = stt_gemini_models("");
    assert_eq!(models[0], crate::settings::GEMINI_STT_DEFAULT_MODEL);
    assert!(models.len() == 3 && models.iter().all(|m| !m.contains("2.5")), "{models:?}");
    assert_eq!(stt_gemini_models(" my-model ")[0], "my-model");
    assert_eq!(stt_gemini_models(crate::settings::GEMINI_STT_DEFAULT_MODEL).len(), 2, "без повторов");
    assert_eq!(stt_gemini_models("gemini-transcribe-1").len(), 2);
}

#[tokio::test]
async fn a_silent_model_passes_the_voice_message_to_the_next_one() {
    let path = std::env::temp_dir().join(format!("jarvis-stt-{}.json", crate::settings::rand_hex(6)));
    let pool = crate::gemini_pool::GeminiPool::load(path.clone());
    let s = Settings { gemini_key: "first-key-123456".into(), ..Default::default() };
    let keys = vec![s.gemini_key.clone(), "second-key-123456".into()];
    let models = ["new", "steady", "old"].map(String::from);
    let says = |text: &str| Ok(json!({"candidates": [{"content": {"parts": [{"text": text}]}}]}));
    let asked = std::sync::Mutex::new(vec![]);
    let heard = first_transcript(&pool, &s, &keys, &models, |_, model| {
        asked.lock().unwrap().push(model.clone());
        std::future::ready(if model == "new" { says(" \n") } else { says("включи свет") })
    }).await;
    assert_eq!(heard.as_deref(), Ok("включи свет"));
    assert_eq!(*asked.lock().unwrap(), ["new", "steady"], "ту же модель на втором ключе не спрашиваем");
    // Все промолчали: так и говорим, а не «лимит» или «сервис недоступен».
    asked.lock().unwrap().clear();
    let heard = first_transcript(&pool, &s, &keys, &models, |_, model| {
        asked.lock().unwrap().push(model.clone());
        std::future::ready(if model == "old" { Err("503 UNAVAILABLE".into()) } else { says("") })
    }).await;
    assert_eq!(heard, Err("Речь не распознана".into()));
    assert_eq!(*asked.lock().unwrap(), ["new", "steady", "old"], "каждую модель спрашиваем один раз");
    let _ = std::fs::remove_file(path);
}

async fn stt_gemini(
    host: &crate::plugins::Host,
    pool: &crate::gemini_pool::GeminiPool,
    s: &Settings,
    all_keys: &[String],
    audio_b64: &str,
    mime: &str,
    language: Option<&str>,
    configured_model: &str,
    keyterms: &[String],
) -> Result<String, String> {
    let mut prompt = match language {
        Some(lang) => format!(
            "Дословно расшифруй речь из этого аудио (подсказка языка: {lang}, но сохраняй язык оригинала). Верни ТОЛЬКО расшифрованный текст без кавычек и пояснений."
        ),
        None => "Дословно расшифруй речь из этого аудио. Верни ТОЛЬКО расшифрованный текст без кавычек и пояснений.".into(),
    };
    if !keyterms.is_empty() {
        prompt.push_str(&format!("\nУчитывай словарь редких слов, имён и терминов: {}.", keyterms.join(", ")));
    }
    let body = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": prompt },
                { "inlineData": { "mimeType": mime, "data": audio_b64 } }
            ]
        }]
    });
    let provider = host.provider("gemini")?;
    first_transcript(pool, s, all_keys, &stt_gemini_models(configured_model), |key, model| {
        provider.request("gemini", json!({"op": "text", "key": key, "model": model, "body": body}), Duration::from_secs(25))
    })
    .await
}

/// Спросить модели по очереди, пока одна не вернёт текст. Новые модели иногда отвечают пустотой там,
/// где соседняя слышит речь (#423).
async fn first_transcript<F: Future<Output = Result<Value, String>>>(
    pool: &crate::gemini_pool::GeminiPool,
    s: &Settings,
    all_keys: &[String],
    models: &[String],
    ask: impl Fn(String, String) -> F,
) -> Result<String, String> {
    const SILENCE: &str = "Речь не распознана";
    let tz = jiff::tz::TimeZone::get(&s.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
    let cands = pool.candidates(all_keys, &s.gemini_key, models, crate::gemini_pool::now_unix());
    if cands.is_empty() {
        let f = pool.all_exhausted_failure(all_keys, models, crate::gemini_pool::now_unix(), &tz);
        return Err(f.detail);
    }
    let mut silent = false;
    let mut overloaded_models = std::collections::HashSet::new();
    let mut last_err: Option<String> = None;
    for (i, cand) in cands.iter().enumerate() {
        if overloaded_models.contains(&cand.model) {
            continue;
        }
        match ask(cand.key.clone(), cand.model.clone()).await {
            Ok(val) => {
                pool.record_success(&cand.key, &cand.model);
                let mut answer = String::new();
                if let Some(parts) = val["candidates"][0]["content"]["parts"].as_array() {
                    for part in parts {
                        if let Some(text) = part["text"].as_str().filter(|_| part["thought"] != true) {
                            answer.push_str(text);
                        }
                    }
                }
                let clean = answer.trim();
                if !clean.is_empty() {
                    return Ok(clean.to_string());
                }
                log::info!("STT (gemini): {} речи не услышала", cand.model);
                silent = true;
                overloaded_models.insert(cand.model.clone()); // с другим ключом услышит то же
            }
            Err(err) => {
                log::warn!("STT (gemini): {} — {err}", cand.model);
                last_err = Some(err.clone());
                let overloaded = err.contains("503")
                    || err.contains("UNAVAILABLE")
                    || err.contains("overloaded")
                    || err.contains("не ответил вовремя");
                if overloaded {
                    overloaded_models.insert(cand.model.clone());
                    continue;
                }
                let failure = crate::voice_error::classify(
                    "gemini",
                    crate::voice_error::Stage::Connect,
                    &err,
                    None,
                    false,
                );
                if pool
                    .record_failure(
                        &cand.key,
                        cand.key_index,
                        &cand.model,
                        &failure,
                        crate::gemini_pool::now_unix(),
                        &tz,
                    )
                    .is_some()
                {
                    if i + 1 < cands.len() {
                        continue;
                    }
                    if silent {
                        break;
                    }
                    let final_f = pool.all_exhausted_failure(
                        all_keys,
                        models,
                        crate::gemini_pool::now_unix(),
                        &tz,
                    );
                    return Err(final_f.detail);
                }
                return Err(err);
            }
        }
    }
    if silent {
        return Err(SILENCE.into());
    }
    Err(last_err.unwrap_or_else(|| "Все ключи Gemini в лимите".into()))
}
