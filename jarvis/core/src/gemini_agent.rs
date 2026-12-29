//! Поддержка Gemini Agents / Interactions API («дотс от гемини»): вызов агентов Google Gemini
//! (например, Deep Research) с хранением `previous_interaction_id` на профиль, опросом фоновых задач
//! и интеграцией с пулом ключей Gemini.

use crate::{
    gemini_pool::{self, GeminiPool},
    plugins::Host,
    settings::{Profile, Settings},
    voice_error,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub const PRESETS: &[(&str, &str, &str)] = &[
    (
        "gemini-3.8-flash",
        "Gemini 3.8 Flash (Interactions)",
        "Агент через Interactions API с серверной памятью (работает на бесплатных ключах; при лимите поиска Google отвечает без поиска)",
    ),
    (
        "deep-research-preview-04-2026",
        "Deep Research (нужен Billing)",
        "Глубокое исследование с отчётом (недоступен на бесплатном API — нужен биллинг Google Cloud)",
    ),
];

const INTERACTION_REQ_TIMEOUT: Duration = Duration::from_secs(60);
const SYNC_INTERACTION_REQ_TIMEOUT: Duration = Duration::from_secs(25);
const POLL_INTERVAL: Duration = Duration::from_millis(1500);
const POLL_DEADLINE: Duration = Duration::from_secs(90);

static SESSIONS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static FALLBACK_HISTORY: LazyLock<Mutex<HashMap<String, Vec<Value>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Проверить ID агента Gemini: без пробелов, слэшей и спецсимволов URL.
pub fn valid_agent_id(id: &str) -> bool {
    let id = id.trim();
    !id.is_empty()
        && id.len() <= 128
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub fn reset_session(profile_id: &str) {
    if !profile_id.is_empty() {
        SESSIONS.lock().unwrap().remove(profile_id);
        FALLBACK_HISTORY.lock().unwrap().remove(profile_id);
    }
}

pub fn reset_all_sessions() {
    SESSIONS.lock().unwrap().clear();
    FALLBACK_HISTORY.lock().unwrap().clear();
}

fn store_session(profile_id: &str, interaction_id: &str) {
    let profile_id = profile_id.trim();
    let interaction_id = interaction_id.trim();
    if !profile_id.is_empty() && !interaction_id.is_empty() {
        SESSIONS
            .lock()
            .unwrap()
            .insert(profile_id.to_string(), interaction_id.to_string());
    }
}

/// Извлечь текстовый ответ из объекта Interaction API.
pub fn extract_interaction_text(val: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(outputs) = val["outputs"].as_array() {
        for item in outputs {
            let ty = item["type"].as_str().unwrap_or("");
            if ty.is_empty() || ty == "text" {
                if let Some(t) = item["text"].as_str() {
                    let t = t.trim();
                    if !t.is_empty() {
                        parts.push(t.to_string());
                    }
                } else if let Some(t) = item["content"].as_str() {
                    let t = t.trim();
                    if !t.is_empty() {
                        parts.push(t.to_string());
                    }
                }
            }
        }
    }
    if parts.is_empty()
        && let Some(steps) = val["steps"].as_array()
    {
        for step in steps.iter().rev() {
            let mut step_parts = Vec::new();
            if let Some(items) = step["content"].as_array() {
                for item in items {
                    let ty = item["type"].as_str().unwrap_or("");
                    if ty.is_empty() || ty == "text" {
                        if let Some(t) = item["text"].as_str().or_else(|| item["content"].as_str()) {
                            let t = t.trim();
                            if !t.is_empty() {
                                step_parts.push(t.to_string());
                            }
                        }
                    }
                }
            } else if let Some(t) = step["content"].as_str().or_else(|| step["text"].as_str()) {
                let t = t.trim();
                if !t.is_empty() {
                    step_parts.push(t.to_string());
                }
            }
            if !step_parts.is_empty() {
                parts = step_parts;
                break;
            }
        }
    }
    if parts.is_empty() {
        if let Some(t) = val["text"].as_str() {
            return t.trim().to_string();
        }
        if let Some(t) = val["content"].as_str() {
            return t.trim().to_string();
        }
    }
    parts.join("\n\n")
}

fn is_invalid_session_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    (lower.contains("400") || lower.contains("404") || lower.contains("not found"))
        && (lower.contains("previous_interaction")
            || lower.contains("interaction")
            || lower.contains("expired"))
}

fn is_search_tool_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    (lower.contains("429") || lower.contains("400") || lower.contains("quota") || lower.contains("limit"))
        && (lower.contains("google_search")
            || lower.contains("googlesearch")
            || lower.contains("grounding")
            || lower.contains("search")
            || lower.contains("tool"))
}

fn is_interactions_unsupported(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("404")
        || lower.contains("403")
        || lower.contains("501")
        || lower.contains("not found")
        || lower.contains("not supported")
        || lower.contains("permission_denied")
        || lower.contains("permission denied")
        || (lower.contains("400") && (lower.contains("interaction") || lower.contains("unknown field") || lower.contains("invalid")))
}

fn should_strip_search(err: &str) -> bool {
    is_search_tool_error(err) || crate::gemini::is_quota_error(err)
}

fn generate_content_models(primary: &str) -> Vec<String> {
    let mut out = Vec::new();
    for candidate in [
        primary.trim(),
        crate::llm::GEMINI_TEXT_MODEL,
        crate::llm::GEMINI_TEXT_FALLBACK,
        "gemini-2.5-flash",
    ] {
        if !candidate.is_empty() && !out.iter().any(|m| m == candidate) {
            out.push(candidate.to_string());
        }
    }
    out
}

pub fn extract_generate_content_text(val: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = val["candidates"][0]["content"]["parts"].as_array() {
        for p in arr {
            if let Some(t) = p["text"].as_str() {
                let t = t.trim();
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
        }
    }
    parts.join("\n\n")
}

fn build_body(
    agent_id: &str,
    instructions: &str,
    text: &str,
    prev_id: Option<&str>,
    web_search: bool,
) -> Value {
    let mut body = if agent_id.starts_with("gemini-") {
        let mut b = json!({
            "model": agent_id,
            "input": text,
            "store": true,
        });
        if web_search {
            b["tools"] = json!([{"type": "google_search"}]);
        }
        b
    } else {
        let mut b = json!({
            "agent": agent_id,
            "input": text,
            "store": true,
        });
        if agent_id.starts_with("deep-research-") {
            b["background"] = json!(true);
        }
        b
    };
    if prev_id.is_none_or(|s| s.trim().is_empty()) && !instructions.trim().is_empty() {
        body["system_instruction"] = json!(instructions.trim());
    }
    if let Some(prev) = prev_id.filter(|s| !s.trim().is_empty()) {
        body["previous_interaction_id"] = json!(prev.trim());
    }
    body
}

async fn run_interaction_once(
    provider: &crate::plugins::Runtime,
    key: &str,
    body: &Value,
    req_timeout: Duration,
) -> Result<Value, String> {
    let mut val = provider
        .request(
            "gemini",
            json!({
                "op": "interactions.create",
                "key": key,
                "body": body,
            }),
            req_timeout,
        )
        .await?;

    let started = Instant::now();
    loop {
        let status = val["status"].as_str().unwrap_or("").to_ascii_lowercase();
        match status.as_str() {
            "in_progress" | "queued" | "running" => {
                if started.elapsed() >= POLL_DEADLINE {
                    return Err("Агент Gemini не успел завершить задачу за 90 секунд".into());
                }
                let Some(id) = val["id"].as_str().filter(|s| !s.is_empty()) else {
                    return Err("Агент Gemini не вернул ID задачи для ожидания".into());
                };
                tokio::time::sleep(POLL_INTERVAL).await;
                val = provider
                    .request(
                        "gemini",
                        json!({
                            "op": "interactions.get",
                            "key": key,
                            "id": id,
                        }),
                        Duration::from_secs(30),
                    )
                    .await?;
            }
            "failed" | "cancelled" | "canceled" => {
                let detail = val["error"]["message"]
                    .as_str()
                    .or_else(|| val["error"].as_str())
                    .unwrap_or("задача завершилась с ошибкой");
                return Err(format!("Агент Gemini: {detail}"));
            }
            "incomplete" | "requires_action" => {
                if !extract_interaction_text(&val).is_empty() {
                    return Ok(val);
                }
                return Err(format!("Агент Gemini завершил задачу со статусом {status}"));
            }
            _ => return Ok(val),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn ask_via_generate_content(
    provider: &crate::plugins::Runtime,
    all_keys: &[String],
    primary_key: &str,
    gemini_pool: Option<&GeminiPool>,
    tz: &jiff::tz::TimeZone,
    p: &Profile,
    model: &str,
    instructions: &str,
    text: &str,
    skip_models: &HashSet<String>,
) -> Result<String, String> {
    // Без идентификатора профиля этот вызов не продолжает и не сохраняет диалог.
    let history = if p.id.is_empty() { Vec::new() } else {
        FALLBACK_HISTORY.lock().unwrap().get(&p.id).cloned().unwrap_or_default()
    };
    let mut contents = history;
    contents.push(json!({"role": "user", "parts": [{"text": text}]}));

    let make_body = |use_search: bool| {
        let mut body = json!({
            "contents": contents,
        });
        if !instructions.trim().is_empty() {
            body["systemInstruction"] = json!({"parts": [{"text": instructions.trim()}]});
        }
        if use_search {
            body["tools"] = json!([{"googleSearch": {}}]);
        }
        body
    };

    let models = generate_content_models(model);
    let keys_to_try: Vec<(String, usize, String)> = if let Some(pool) = gemini_pool {
        let cands = pool.candidates(all_keys, primary_key, &models, gemini_pool::now_unix());
        cands
            .into_iter()
            .map(|c| (c.key, c.key_index, c.model))
            .collect()
    } else {
        let mut pairs = Vec::new();
        for m in &models {
            for (i, k) in all_keys.iter().enumerate() {
                pairs.push((k.clone(), i, m.clone()));
            }
        }
        pairs
    };
    if keys_to_try.is_empty() {
        return Err("Нет доступных ключей Gemini".into());
    }

    let mut skipped_models = skip_models.clone();
    let mut last_err = String::from("Агент Gemini не ответил");
    for (key, key_index, cand_model) in &keys_to_try {
        if skipped_models.contains(cand_model) {
            continue;
        }
        let mut try_search = p.web_search && !crate::gemini::search_blocked(cand_model);
        let mut stripped_search = false;
        loop {
            let body = make_body(try_search);
            match provider
                .request(
                    "gemini",
                    json!({
                        "op": "text",
                        "key": key,
                        "model": cand_model,
                        "body": body,
                    }),
                    SYNC_INTERACTION_REQ_TIMEOUT,
                )
                .await
            {
                Ok(val) => {
                    if stripped_search {
                        crate::gemini::block_search(cand_model);
                    }
                    if let Some(pool) = gemini_pool {
                        pool.record_success(key, cand_model);
                    }
                    let answer = extract_generate_content_text(&val);
                    if answer.trim().is_empty() {
                        return Err("Агент Gemini ничего не ответил".into());
                    }
                    if p.id.is_empty() { return Ok(answer); }
                    let mut hist = FALLBACK_HISTORY.lock().unwrap();
                    let entry = hist.entry(p.id.clone()).or_default();
                    entry.push(json!({"role": "user", "parts": [{"text": text}]}));
                    entry.push(json!({"role": "model", "parts": [{"text": answer}]}));
                    if entry.len() > 12 {
                        let excess = entry.len() - 12;
                        entry.drain(..excess);
                    }
                    return Ok(answer);
                }
                Err(err) if try_search && should_strip_search(&err) => {
                    log::info!("Gemini Agent ({cand_model}): поиск Google недоступен для ключа #{}, повторяю без поиска", key_index + 1);
                    try_search = false;
                    stripped_search = true;
                    continue;
                }
                Err(err) => {
                    if crate::llm::gemini_overloaded(&err) || is_interactions_unsupported(&err) {
                        skipped_models.insert(cand_model.clone());
                        log::warn!(
                            "Gemini Agent fallback: {cand_model} недоступна/перегружена ({}), переключаюсь на следующую модель",
                            voice_error::sanitize_detail(&err)
                        );
                        last_err = err;
                        break;
                    }
                    last_err = err.clone();
                    if let Some(pool) = gemini_pool {
                        let failure = voice_error::classify(
                            "gemini",
                            voice_error::Stage::Connect,
                            &err,
                            None,
                            false,
                        );
                        if matches!(
                            failure.kind,
                            voice_error::FailureKind::QuotaMinute
                                | voice_error::FailureKind::QuotaDaily
                                | voice_error::FailureKind::QuotaUnknown
                                | voice_error::FailureKind::ModelUnavailable
                        ) {
                            let _ = pool.record_failure(
                                key,
                                *key_index,
                                cand_model,
                                &failure,
                                gemini_pool::now_unix(),
                                tz,
                            );
                        }
                    }
                    break;
                }
            }
        }
    }
    Err(last_err)
}

/// Обратиться к настроенному Gemini Agent через Interactions API (с резервным переходом на `generateContent` для `gemini-*`).
pub async fn ask(
    host: &Host,
    s: &Settings,
    p: &Profile,
    instructions: &str,
    text: &str,
    gemini_pool: Option<&GeminiPool>,
) -> Result<String, String> {
    let agent_id = p.gemini_agent_id.trim();
    if !valid_agent_id(agent_id) {
        return Err("Не указан корректный ID агента Gemini".into());
    }
    let provider = host.provider("gemini")?;
    let all_keys = gemini_pool::effective_keys(&s.gemini_keys, &s.gemini_key);
    if all_keys.is_empty() {
        return Err("Добавьте ключ Gemini в «Подключениях»".into());
    }
    let tz = jiff::tz::TimeZone::get(&s.timezone).unwrap_or(jiff::tz::TimeZone::UTC);
    let pool_model = format!("agent:{agent_id}");
    let prev_id = SESSIONS.lock().unwrap().get(&p.id).cloned();
    let mut use_prev = prev_id.clone();
    let mut web_search = p.web_search && !crate::gemini::search_blocked(agent_id);
    let is_gemini_model = agent_id.starts_with("gemini-");
    let req_timeout = if is_gemini_model {
        SYNC_INTERACTION_REQ_TIMEOUT
    } else {
        INTERACTION_REQ_TIMEOUT
    };

    for attempt in 0..3 {
        let mut body = build_body(agent_id, instructions, text, use_prev.as_deref(), web_search);
        let mut overloaded = false;
        let response = if let Some(pool) = gemini_pool {
            let models = vec![pool_model.clone()];
            let cands =
                pool.candidates(&all_keys, &s.gemini_key, &models, gemini_pool::now_unix());
            if cands.is_empty() {
                if is_gemini_model {
                    let empty_skip = HashSet::new();
                    return ask_via_generate_content(
                        &provider, &all_keys, &s.gemini_key, gemini_pool, &tz, p, agent_id, instructions, text, &empty_skip,
                    )
                    .await;
                }
                if agent_id.starts_with("deep-research-") {
                    return Err("Агент Deep Research недоступен на бесплатном тарифе Gemini API (нужен биллинг Google Cloud). Выберите gemini-3.8-flash в настройках профиля.".into());
                }
                let f = pool.all_exhausted_failure(
                    &all_keys,
                    &models,
                    gemini_pool::now_unix(),
                    &tz,
                );
                log::warn!("Gemini Agent: {} | Что делать: {}", f.detail, f.action);
                return Err(f.detail);
            }
            let mut out = None;
            let mut last_err = None;
            let mut unsupported_err = None;
            let mut quota_exhausted = false;
            for (i, cand) in cands.iter().enumerate() {
                let first_res = run_interaction_once(&provider, &cand.key, &body, req_timeout).await;
                let res = match first_res {
                    Ok(val) => Ok(val),
                    Err(err) if web_search && should_strip_search(&err) => {
                        web_search = false;
                        body = build_body(agent_id, instructions, text, use_prev.as_deref(), false);
                        match run_interaction_once(&provider, &cand.key, &body, req_timeout).await {
                            Ok(val) => {
                                crate::gemini::block_search(agent_id);
                                Ok(val)
                            }
                            Err(err2) => Err(err2),
                        }
                    }
                    Err(err) => Err(err),
                };
                match res {
                    Ok(val) => {
                        pool.record_success(&cand.key, &cand.model);
                        out = Some(val);
                        break;
                    }
                    Err(err) => {
                        if attempt < 2 && use_prev.is_some() && is_invalid_session_error(&err) {
                            last_err = Some(err);
                            break;
                        }
                        if is_interactions_unsupported(&err) {
                            unsupported_err = Some(err);
                            if is_gemini_model {
                                break;
                            }
                            if cands.get(i + 1).is_some() {
                                continue;
                            }
                            break;
                        }
                        if crate::llm::gemini_overloaded(&err) {
                            log::warn!(
                                "Gemini Agent: модель {agent_id} перегружена ({}), не перебираю остальные ключи",
                                voice_error::sanitize_detail(&err)
                            );
                            overloaded = true;
                            last_err = Some(err);
                            break;
                        }
                        if crate::gemini::is_quota_error(&err) {
                            quota_exhausted = true;
                        }
                        let failure = voice_error::classify(
                            "gemini",
                            voice_error::Stage::Connect,
                            &err,
                            None,
                            false,
                        );
                        // Отмечаем в пуле только лимиты/квоты модели `agent:...`, не блокируя Live-ключи.
                        if matches!(
                            failure.kind,
                            voice_error::FailureKind::QuotaMinute
                                | voice_error::FailureKind::QuotaDaily
                                | voice_error::FailureKind::QuotaUnknown
                        ) {
                            if let Some(ev) = pool.record_failure(
                                &cand.key,
                                cand.key_index,
                                &cand.model,
                                &failure,
                                gemini_pool::now_unix(),
                                &tz,
                            ) {
                                let raw = voice_error::sanitize_detail(&err);
                                if let Some(next) = cands.get(i + 1) {
                                    log::warn!(
                                        "Gemini Agent: {} ({raw}). Переключаюсь на ключ #{} ({}).",
                                        ev.summary,
                                        next.key_index + 1,
                                        next.tail,
                                    );
                                    continue;
                                }
                                last_err = Some(err);
                                break;
                            }
                        }
                        last_err = Some(err);
                        if cands.get(i + 1).is_some() {
                            continue;
                        }
                        break;
                    }
                }
            }
            if let Some(val) = out {
                Ok(val)
            } else if let Some(u_err) = unsupported_err {
                if is_gemini_model {
                    log::info!("Gemini Agent: Interactions API недоступен ({u_err}), перехожу на generateContent для {agent_id}");
                    let empty_skip = HashSet::new();
                    return ask_via_generate_content(
                        &provider, &all_keys, &s.gemini_key, gemini_pool, &tz, p, agent_id, instructions, text, &empty_skip,
                    )
                    .await;
                }
                if agent_id.starts_with("deep-research-") {
                    return Err("Агент Deep Research недоступен на бесплатном тарифе Gemini API (нужен биллинг Google Cloud). Переключите ID агента на gemini-3.8-flash в настройках профиля.".into());
                }
                Err(u_err)
            } else if let Some(err) = last_err {
                if (quota_exhausted || overloaded) && is_gemini_model {
                    let mut skip = HashSet::new();
                    if overloaded {
                        log::info!("Gemini Agent: {agent_id} перегружена на Interactions API, перехожу на generateContent с пропуском {agent_id}");
                        skip.insert(agent_id.to_string());
                    } else {
                        log::info!("Gemini Agent: квота Interactions API для {agent_id} исчерпана, перехожу на generateContent");
                    }
                    return ask_via_generate_content(
                        &provider, &all_keys, &s.gemini_key, gemini_pool, &tz, p, agent_id, instructions, text, &skip,
                    )
                    .await;
                }
                if quota_exhausted && agent_id.starts_with("deep-research-") {
                    return Err("Агент Deep Research недоступен на бесплатном тарифе Gemini API (нужен биллинг Google Cloud). Переключите ID агента на gemini-3.8-flash в настройках профиля.".into());
                }
                Err(err)
            } else {
                Err("Все ключи Gemini в лимите".into())
            }
        } else {
            let mut last_err = String::from("Нет ключей Gemini");
            let mut ok = None;
            for key in &all_keys {
                let first_res = run_interaction_once(&provider, key, &body, req_timeout).await;
                let res = match first_res {
                    Ok(val) => Ok(val),
                    Err(err) if web_search && should_strip_search(&err) => {
                        web_search = false;
                        body = build_body(agent_id, instructions, text, use_prev.as_deref(), false);
                        match run_interaction_once(&provider, key, &body, req_timeout).await {
                            Ok(val) => {
                                crate::gemini::block_search(agent_id);
                                Ok(val)
                            }
                            Err(err2) => Err(err2),
                        }
                    }
                    Err(err) => Err(err),
                };
                match res {
                    Ok(val) => {
                        ok = Some(val);
                        break;
                    }
                    Err(err) => {
                        if crate::llm::gemini_overloaded(&err) {
                            overloaded = true;
                            last_err = err;
                            break;
                        }
                        let stop_retry = attempt < 2
                            && ((use_prev.is_some() && is_invalid_session_error(&err))
                                || (is_gemini_model && is_interactions_unsupported(&err)));
                        last_err = err;
                        if stop_retry {
                            break;
                        }
                    }
                }
            }
            ok.ok_or(last_err)
        };

        match response {
            Ok(val) => {
                if let Some(id) = val["id"].as_str() {
                    store_session(&p.id, id);
                }
                let answer = extract_interaction_text(&val);
                if answer.trim().is_empty() {
                    return Err("Агент Gemini ничего не ответил".into());
                }
                return Ok(answer);
            }
            Err(err) => {
                if attempt < 2 && use_prev.is_some() && is_invalid_session_error(&err) {
                    reset_session(&p.id);
                    use_prev = None;
                    continue;
                }
                if is_gemini_model && (is_interactions_unsupported(&err) || crate::gemini::is_quota_error(&err) || overloaded) {
                    let mut skip = HashSet::new();
                    if overloaded {
                        skip.insert(agent_id.to_string());
                    }
                    return ask_via_generate_content(
                        &provider, &all_keys, &s.gemini_key, gemini_pool, &tz, p, agent_id, instructions, text, &skip,
                    )
                    .await;
                }
                if agent_id.starts_with("deep-research-") && (is_interactions_unsupported(&err) || crate::gemini::is_quota_error(&err)) {
                    return Err("Агент Deep Research недоступен на бесплатном тарифе Gemini API (нужен биллинг Google Cloud). Переключите ID агента на gemini-3.8-flash в настройках профиля.".into());
                }
                return Err(err);
            }
        }
    }

    Err("Агент Gemini не ответил".into())
}

fn preset_items() -> Vec<Value> {
    PRESETS
        .iter()
        .map(|(id, name, description)| {
            json!({
                "id": id,
                "name": name,
                "description": description,
            })
        })
        .collect()
}

pub fn merge_agents(api_items: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in preset_items().into_iter().chain(api_items) {
        let Some(raw_id) = item["id"]
            .as_str()
            .or_else(|| item["name"].as_str())
            .map(|s| s.strip_prefix("agents/").unwrap_or(s).trim())
        else {
            continue;
        };
        if !valid_agent_id(raw_id) || !seen.insert(raw_id.to_string()) {
            continue;
        }
        let title = item["displayName"]
            .as_str()
            .or_else(|| item["display_name"].as_str())
            .or_else(|| item["title"].as_str())
            .or_else(|| {
                let n = item["name"].as_str().unwrap_or("");
                if n.starts_with("agents/") || n == raw_id {
                    None
                } else {
                    Some(n)
                }
            })
            .unwrap_or(raw_id)
            .trim();
        let desc = item["description"].as_str().unwrap_or("").trim();
        out.push(json!({
            "id": raw_id,
            "name": if title.is_empty() { raw_id } else { title },
            "description": desc,
        }));
    }
    out
}

/// Получить доступных агентов из Gemini API (если поддерживается) и объединить со встроенными пресетами.
pub async fn list_agents(client: &reqwest::Client, keys: &[String]) -> Vec<Value> {
    let mut fetched = Vec::new();
    for key in keys {
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let Ok(resp) = client
            .get("https://generativelanguage.googleapis.com/v1beta/agents")
            .header("x-goog-api-key", key)
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        if let Ok(body) = resp.json::<Value>().await {
            if let Some(items) = body["agents"].as_array() {
                fetched.extend(items.iter().cloned());
                break;
            }
        }
    }
    merge_agents(fetched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_agent_id() {
        assert!(valid_agent_id("deep-research-pro-preview-12-2025"));
        assert!(valid_agent_id("my_agent.v1"));
        assert!(!valid_agent_id(""));
        assert!(!valid_agent_id("   "));
        assert!(!valid_agent_id("../secret"));
        assert!(!valid_agent_id("agents/foo"));
        assert!(!valid_agent_id("bad id"));
        assert!(!valid_agent_id(&"a".repeat(129)));
    }

    #[test]
    fn extracts_text_from_outputs_and_fallbacks() {
        let val = json!({
            "id": "int-1",
            "status": "completed",
            "outputs": [
                {"type": "thought", "text": "thinking"},
                {"type": "text", "text": "Первый абзац."},
                {"type": "text", "content": "Второй абзац."}
            ]
        });
        assert_eq!(extract_interaction_text(&val), "Первый абзац.\n\nВторой абзац.");
        assert_eq!(extract_interaction_text(&json!({"text": "  просто  "})), "просто");
    }

    #[test]
    fn stores_and_resets_sessions_per_profile() {
        store_session("test_p1", "int-11");
        store_session("test_p2", "int-22");
        assert_eq!(SESSIONS.lock().unwrap().get("test_p1").map(String::as_str), Some("int-11"));
        reset_session("test_p1");
        assert!(!SESSIONS.lock().unwrap().contains_key("test_p1"));
        assert!(SESSIONS.lock().unwrap().contains_key("test_p2"));
        reset_all_sessions();
        assert!(!SESSIONS.lock().unwrap().contains_key("test_p2"));
    }

    #[test]
    fn merges_api_agents_with_presets_and_deduplicates() {
        let list = merge_agents(vec![
            json!({"name": "agents/deep-research-preview-04-2026", "displayName": "Dup"}),
            json!({"name": "agents/custom-analyst-1", "displayName": "Аналитик", "description": "Разбор данных"}),
            json!({"name": "agents/../evil"}),
        ]);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0]["id"], "gemini-3.8-flash");
        assert_eq!(list[1]["id"], "deep-research-preview-04-2026");
        assert_eq!(list[2]["id"], "custom-analyst-1");
        assert_eq!(list[2]["name"], "Аналитик");
        assert_eq!(list[2]["description"], "Разбор данных");
    }

    #[test]
    fn extracts_text_from_steps_and_builds_model_or_agent_body() {
        let val = json!({
            "id": "int-steps-1",
            "status": "completed",
            "steps": [
                {"content": [{"type": "thought", "text": "searching"}]},
                {"content": [{"type": "text", "text": "Итоговый отчёт."}]}
            ]
        });
        assert_eq!(extract_interaction_text(&val), "Итоговый отчёт.");

        let model_body = build_body("gemini-3.8-flash", "Будь кратким", "новости", Some("prev-1"), true);
        assert_eq!(model_body["model"], "gemini-3.8-flash");
        assert!(model_body.get("agent").is_none());
        assert!(model_body.get("background").is_none());
        assert!(model_body.get("system_instruction").is_none());
        assert_eq!(model_body["tools"][0]["type"], "google_search");
        assert_eq!(model_body["previous_interaction_id"], "prev-1");

        let no_search = build_body("gemini-3.8-flash", "Будь кратким", "новости", None, false);
        assert!(no_search.get("tools").is_none());
        assert_eq!(no_search["system_instruction"], "Будь кратким");

        let agent_body = build_body("deep-research-preview-04-2026", "", "тема", None, true);
        assert_eq!(agent_body["agent"], "deep-research-preview-04-2026");
        assert_eq!(agent_body["background"], true);
        assert!(agent_body.get("model").is_none());

        let gen_resp = json!({
            "candidates": [{
                "content": {
                    "parts": [{"text": "Ответ один."}, {"text": "Ответ два."}]
                }
            }]
        });
        assert_eq!(extract_generate_content_text(&gen_resp), "Ответ один.\n\nОтвет два.");
    }

    #[test]
    fn quota_errors_trigger_search_strip_and_fallback_models_deduplicate() {
        assert!(should_strip_search(
            "gemini ответил 429: [retry=30s] You exceeded your current quota, please check your plan and billing details"
        ));
        assert!(should_strip_search("400 Google Search grounding is not supported"));
        assert!(!should_strip_search("503 service unavailable"));

        assert_eq!(
            generate_content_models("gemini-3.8-flash"),
            vec![
                "gemini-3.8-flash".to_string(),
                "gemini-3.5-flash-lite".to_string(),
                "gemini-2.5-flash".to_string(),
            ]
        );
        assert_eq!(
            generate_content_models("gemini-custom"),
            vec![
                "gemini-custom".to_string(),
                "gemini-3.8-flash".to_string(),
                "gemini-3.5-flash-lite".to_string(),
                "gemini-2.5-flash".to_string(),
            ]
        );
    }

    #[test]
    fn gemini_overloaded_classifies_transient_server_and_timeout_errors() {
        assert!(crate::llm::gemini_overloaded(
            "gemini ответил 503: [retry=30s] gemini-3.8-flash is currently experiencing high demand"
        ));
        assert!(crate::llm::gemini_overloaded("gemini ответил 500: internal error"));
        assert!(crate::llm::gemini_overloaded("Провайдер не ответил вовремя"));
        assert!(crate::llm::gemini_overloaded("request timed out waiting for response"));
        assert!(!crate::llm::gemini_overloaded("gemini ответил 429: quota exceeded"));
        assert!(!crate::llm::gemini_overloaded("gemini ответил 403: permission denied"));
    }
}
