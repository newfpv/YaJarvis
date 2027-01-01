//! Системный API реестра внешних источников для Rust-плагинов `api: 2`.
//!
//! Доступен только при праве `system.source` в `plugin.json`. События
//! `source.changed` / `source.preempt` доставляются плагинам `api: 2` с этим правом.

use super::{Host, Manifest};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

pub const PERM_SOURCE: &str = "system.source";

pub const KINDS: &[&str] = &["dlna", "airplay", "ytm"];
pub const CAPABILITIES: &[&str] = &["pause", "resume", "play", "seek", "next", "prev", "stop", "volume", "mute"];
pub const STATES: &[&str] = &["idle", "active", "playing", "paused", "stopped", "buffering"];

pub const PRIORITY_LOCAL_MUSIC: u8 = 1;
pub const PRIORITY_CASTING: u8 = 2;
pub const PRIORITY_TIMER: u8 = 3;
pub const PRIORITY_VOICE: u8 = 4;
pub const PRIORITY_CALL: u8 = 5;

#[derive(Clone, Debug)]
pub struct SourceEntry {
    pub id: String,
    pub owner: String,
    pub kind: String,
    pub name: String,
    pub state: String,
    pub playing: bool,
    pub paused: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position: f64,
    pub duration: f64,
    pub volume: Option<i64>,
    pub capabilities: Vec<String>,
    pub claimed: bool,
    pub preempted: Option<String>,
    pub updated_seq: u64,
}

impl SourceEntry {
    pub fn active(&self) -> bool {
        self.playing || self.paused || matches!(self.state.as_str(), "playing" | "paused" | "active" | "buffering")
    }

    pub fn snapshot(&self) -> Value {
        let state = if self.playing {
            "playing"
        } else if self.paused {
            "paused"
        } else {
            self.state.as_str()
        };
        let metadata = json!({
            "title": self.title,
            "artist": self.artist,
            "album": self.album,
        });
        json!({
            "id": self.id,
            "owner": self.owner,
            "kind": self.kind,
            "name": self.name,
            "state": state,
            "playing": self.playing,
            "paused": self.paused,
            "active": self.active() || self.claimed,
            "title": self.title,
            "artist": self.artist,
            "album": self.album,
            "metadata": metadata,
            "position": self.position,
            "duration": self.duration,
            "volume": self.volume,
            "capabilities": self.capabilities,
            "claimed": self.claimed,
            "preempted": self.preempted,
        })
    }

    fn allows_pause(&self) -> bool {
        self.capabilities.is_empty() || self.capabilities.iter().any(|c| c == "pause")
    }

    fn allows_stop(&self) -> bool {
        self.capabilities.is_empty() || self.capabilities.iter().any(|c| c == "pause" || c == "stop")
    }

    fn stop_action(&self) -> &'static str {
        if self.capabilities.is_empty() || self.capabilities.iter().any(|c| c == "stop") {
            "stop"
        } else {
            "pause"
        }
    }
}

#[derive(Default)]
pub(crate) struct SystemState {
    pub sources: BTreeMap<String, SourceEntry>,
    pub claim: Option<String>,
    pub source_seq: u64,
}

fn clean_text(s: &str, max: usize, allow_empty: bool) -> Result<String, String> {
    if s.chars().any(|c| c == '\0' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))) {
        return Err("строка содержит недопустимые управляющие символы".into());
    }
    let s = s.trim();
    if s.is_empty() && !allow_empty {
        return Err("строка не должна быть пустой".into());
    }
    if s.chars().count() > max {
        return Err(format!("слишком длинная строка (максимум {max} символов)"));
    }
    Ok(s.to_owned())
}

fn valid_source_id(id: &str) -> bool {
    let n = id.len();
    (1..=64).contains(&n)
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn opt_str(params: &Value, key: &str, max: usize, allow_empty: bool) -> Result<Option<String>, String> {
    let Some(v) = params.get(key) else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    let Some(s) = v.as_str() else {
        return Err(format!("«{key}»: ожидается строка"));
    };
    clean_text(s, max, allow_empty).map(Some)
}

fn opt_bool(params: &Value, key: &str) -> Result<Option<bool>, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("«{key}»: ожидается true или false")),
    }
}

fn opt_num(params: &Value, key: &str) -> Result<Option<f64>, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| format!("«{key}»: ожидается число"))?;
            if n < 0.0 {
                return Err(format!("«{key}»: не может быть отрицательным"));
            }
            Ok(Some(n))
        }
    }
}

fn parse_kind(v: Option<String>) -> Result<Option<String>, String> {
    let Some(kind) = v else { return Ok(None) };
    if !KINDS.contains(&kind.as_str()) {
        return Err("kind источника: dlna, airplay или ytm".into());
    }
    Ok(Some(kind))
}

fn parse_capabilities(params: &Value) -> Result<Option<Vec<String>>, String> {
    let Some(v) = params.get("capabilities") else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    let arr = v.as_array().ok_or("capabilities: ожидается массив строк")?;
    if arr.len() > 16 {
        return Err("capabilities: не больше 16 значений".into());
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or("capabilities: ожидаются строки")?;
        if !CAPABILITIES.contains(&s) {
            return Err(format!("capabilities: неизвестное значение «{}»", clean_text(s, 32, false).unwrap_or_default()));
        }
        if !out.iter().any(|x| x == s) {
            out.push(s.to_owned());
        }
    }
    Ok(Some(out))
}

fn parse_source_id(m: &Manifest, params: &Value, required: bool) -> Result<Option<String>, String> {
    let id = match params.get("id") {
        None | Some(Value::Null) if !required => return Ok(None),
        None | Some(Value::Null) => m.id.clone(),
        Some(v) => v.as_str().map(str::to_owned).ok_or("«id»: ожидается строка")?,
    };
    let id = clean_text(&id, 64, false)?;
    if !valid_source_id(&id) {
        return Err("id источника: 1–64 символа, латиница в нижнем регистре, цифры и -_.:".into());
    }
    Ok(Some(id))
}

fn normalize_capabilities(entry: &mut SourceEntry, caps: Option<Vec<String>>) {
    if let Some(caps) = caps {
        entry.capabilities = caps;
    }
}

impl SourceEntry {
    fn new(m: &Manifest, id: String, mut params: Value) -> Result<Self, String> {
        if !params.is_object() {
            return Err("Нужны параметры источника".into());
        }
        // `metadata` — удобный вложенный вариант полей title/artist/album.
        if let Some(meta) = params.get("metadata").cloned() {
            if meta.is_object() {
                let obj = params.as_object_mut().unwrap();
                for key in ["title", "artist", "album"] {
                    if !obj.contains_key(key) {
                        if let Some(v) = meta.get(key) {
                            obj.insert(key.into(), v.clone());
                        }
                    }
                }
            } else if !meta.is_null() {
                return Err("metadata: ожидается объект".into());
            }
        }
        let kind = parse_kind(opt_str(&params, "kind", 32, false)?)?;
        let kind = kind.ok_or("Укажите kind источника: dlna, airplay или ytm")?;
        let name = opt_str(&params, "name", 120, false)?.unwrap_or_else(|| m.name.clone());
        let title = opt_str(&params, "title", 512, true)?.unwrap_or_default();
        let artist = opt_str(&params, "artist", 256, true)?.unwrap_or_default();
        let album = opt_str(&params, "album", 256, true)?.unwrap_or_default();
        let mut position = opt_num(&params, "position")?
            .or(opt_num(&params, "pos")?)
            .unwrap_or(0.0);
        let duration = opt_num(&params, "duration")?
            .or(opt_num(&params, "dur")?)
            .unwrap_or(0.0);
        if duration > 0.0 && position > duration {
            // Позиция может слегка отставать/опережать известную длительность у отправителя.
            position = position.min(duration);
        }
        let volume = match params.get("volume") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let n = v.as_f64().filter(|n| n.is_finite()).ok_or("«volume»: ожидается число 0..100")?;
                if !(0.0..=100.0).contains(&n) {
                    return Err("«volume»: 0..100".into());
                }
                Some(n.round() as i64)
            }
        };
        let caps = parse_capabilities(&params)?.unwrap_or_default();
        let state_in = opt_str(&params, "state", 32, false)?;
        if let Some(s) = state_in.as_deref()
            && !STATES.contains(&s)
        {
            return Err("state источника: idle, active, playing, paused, stopped или buffering".into());
        }
        let mut playing = opt_bool(&params, "playing")?.unwrap_or(false);
        let mut paused = opt_bool(&params, "paused")?.unwrap_or(false);
        let mut state = state_in.unwrap_or_default();
        match state.as_str() {
            "playing" => {
                playing = true;
                paused = false;
            }
            "paused" => {
                if !playing {
                    paused = true;
                }
            }
            "idle" | "stopped" => {
                playing = false;
                paused = false;
            }
            _ => {}
        }
        if playing {
            paused = false;
        }
        if state.is_empty() {
            state = if playing { "playing".into() } else if paused { "paused".into() } else { "idle".into() };
        }
        Ok(Self {
            id,
            owner: m.id.clone(),
            kind,
            name,
            state,
            playing,
            paused,
            title,
            artist,
            album,
            position,
            duration,
            volume,
            capabilities: caps,
            claimed: false,
            preempted: None,
            updated_seq: 0,
        })
    }

    /// Применяет частичное обновление атомарно: при ошибке валидации запись в реестре
    /// остаётся прежней (без частично изменённых полей и без нового `seq`).
    fn apply(&mut self, params: Value) -> Result<(), String> {
        let mut next = self.clone();
        next.apply_in_place(params)?;
        *self = next;
        Ok(())
    }

    fn apply_in_place(&mut self, mut params: Value) -> Result<(), String> {
        if !params.is_object() {
            return Err("Нужны параметры источника".into());
        }
        if let Some(meta) = params.get("metadata").cloned() {
            if meta.is_object() {
                let obj = params.as_object_mut().unwrap();
                for key in ["title", "artist", "album"] {
                    if !obj.contains_key(key) {
                        if let Some(v) = meta.get(key) {
                            obj.insert(key.into(), v.clone());
                        }
                    }
                }
            } else if !meta.is_null() {
                return Err("metadata: ожидается объект".into());
            }
        }
        if let Some(kind) = parse_kind(opt_str(&params, "kind", 32, false)?)? {
            if kind != self.kind {
                return Err("kind источника нельзя изменить (вызовите release и register)".into());
            }
        }
        if let Some(id) = parse_source_id_from_params(&params)? {
            if id != self.id {
                return Err("id источника нельзя изменить".into());
            }
        }
        if let Some(name) = opt_str(&params, "name", 120, false)? {
            self.name = name;
        }
        if let Some(title) = opt_str(&params, "title", 512, true)? {
            self.title = title;
        }
        if let Some(artist) = opt_str(&params, "artist", 256, true)? {
            self.artist = artist;
        }
        if let Some(album) = opt_str(&params, "album", 256, true)? {
            self.album = album;
        }
        if let Some(pos) = opt_num(&params, "position")?.or(opt_num(&params, "pos")?) {
            self.position = pos;
        }
        if let Some(dur) = opt_num(&params, "duration")?.or(opt_num(&params, "dur")?) {
            self.duration = dur;
        }
        if self.duration > 0.0 && self.position > self.duration {
            self.position = self.position.min(self.duration);
        }
        if let Some(v) = params.get("volume") {
            if v.is_null() {
                self.volume = None;
            } else {
                let n = v.as_f64().filter(|n| n.is_finite()).ok_or("«volume»: ожидается число 0..100")?;
                if !(0.0..=100.0).contains(&n) {
                    return Err("«volume»: 0..100".into());
                }
                self.volume = Some(n.round() as i64);
            }
        }
        normalize_capabilities(self, parse_capabilities(&params)?);
        let state_in = opt_str(&params, "state", 32, false)?;
        if let Some(s) = state_in.as_deref()
            && !STATES.contains(&s)
        {
            return Err("state источника: idle, active, playing, paused, stopped или buffering".into());
        }
        let playing_in = opt_bool(&params, "playing")?;
        let paused_in = opt_bool(&params, "paused")?;
        if let Some(state) = state_in {
            match state.as_str() {
                "playing" => {
                    self.playing = true;
                    self.paused = false;
                    self.state = "playing".into();
                }
                "paused" => {
                    self.playing = false;
                    self.paused = true;
                    self.state = "paused".into();
                }
                "idle" | "stopped" => {
                    self.playing = false;
                    self.paused = false;
                    self.state = state;
                }
                _ => {
                    self.state = state;
                    if let Some(p) = playing_in {
                        self.playing = p;
                        if p {
                            self.paused = false;
                        }
                    }
                    if let Some(p) = paused_in {
                        self.paused = p;
                        if p {
                            self.playing = false;
                        }
                    }
                }
            }
        } else {
            if let Some(p) = playing_in {
                self.playing = p;
                if p {
                    self.paused = false;
                    self.state = "playing".into();
                } else if !self.paused {
                    self.state = "idle".into();
                }
            }
            if let Some(p) = paused_in {
                self.paused = p;
                if p {
                    self.playing = false;
                    self.state = "paused".into();
                } else if !self.playing {
                    self.state = "idle".into();
                }
            }
        }
        if self.playing {
            self.paused = false;
            self.state = "playing".into();
        } else if self.paused {
            self.state = "paused".into();
        }
        Ok(())
    }
}

fn parse_source_id_from_params(params: &Value) -> Result<Option<String>, String> {
    let Some(v) = params.get("id") else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    let s = v.as_str().ok_or("«id»: ожидается строка")?;
    let s = clean_text(s, 64, false)?;
    if !valid_source_id(&s) {
        return Err("id источника: 1–64 символа, латиница в нижнем регистре, цифры и -_.:".into());
    }
    Ok(Some(s))
}

/// Нормализует ответ хоста о состоянии системы (для `system.source.status`).
pub fn normalize_status(v: Value) -> Value {
    let mut obj = match v {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for key in ["in_call", "dialog", "house_call", "multiroom_active", "timers_ringing", "alarm"] {
        let b = obj.get(key).and_then(Value::as_bool).unwrap_or(false);
        obj.insert(key.into(), Value::Bool(b));
    }
    Value::Object(obj)
}

/// Приоритет по текущему состоянию: звонок > голос > таймер/будильник > кастинг > локальная музыка.
pub fn priority_for(status: &Value, casting_active: bool, local_music: bool) -> u8 {
    if status["in_call"] == true || status["house_call"] == true {
        PRIORITY_CALL
    } else if status["dialog"] == true {
        PRIORITY_VOICE
    } else if status["timers_ringing"] == true || status["alarm"] == true {
        PRIORITY_TIMER
    } else if casting_active {
        PRIORITY_CASTING
    } else if local_music {
        PRIORITY_LOCAL_MUSIC
    } else {
        0
    }
}

pub fn preempt_reason(status: &Value) -> Option<&'static str> {
    if status["in_call"] == true || status["house_call"] == true {
        Some("call")
    } else if status["dialog"] == true {
        Some("voice")
    } else if status["timers_ringing"] == true || status["alarm"] == true {
        Some("timer")
    } else {
        None
    }
}

impl Host {
    fn system_status_value(&self) -> Value {
        normalize_status((self.hooks.system_status)())
    }

    fn active_source_id(state: &SystemState) -> Option<String> {
        if let Some(claim) = state.claim.as_ref()
            && state.sources.get(claim).is_some_and(SourceEntry::active)
        {
            return Some(claim.clone());
        }
        state
            .sources
            .values()
            .filter(|s| s.active())
            .max_by_key(|s| (s.playing, s.paused, s.updated_seq))
            .map(|s| s.id.clone())
    }

    fn source_snapshot_locked(state: &SystemState, id: &str) -> Value {
        state
            .sources
            .get(id)
            .map(SourceEntry::snapshot)
            .unwrap_or_else(|| json!({"id": id}))
    }

    /// id источника по умолчанию для update/claim/release: активный/последний источник
    /// плагина, если он уже зарегистрирован, иначе id плагина.
    /// Источник владельца для выбора по умолчанию: активный, затем играющий/паузнутый,
    /// затем последний обновлённый. Один и тот же выбор во всех методах (детерминированно).
    fn owner_source<'a>(state: &'a SystemState, owner: &str) -> Option<&'a SourceEntry> {
        state
            .sources
            .values()
            .filter(|s| s.owner == owner)
            .max_by_key(|s| (s.active(), s.playing, s.paused, s.updated_seq))
    }

    fn resolve_source_id(&self, m: &Manifest, params: &Value) -> Result<String, String> {
        if let Some(id) = parse_source_id(m, params, false)? {
            return Ok(id);
        }
        let st = self.system.lock().unwrap();
        Ok(Self::owner_source(&st, &m.id)
            .map(|s| s.id.clone())
            .unwrap_or_else(|| m.id.clone()))
    }

    fn apply_source_event(&self, reason: &str, snapshot: Value) {
        self.push_event(
            "source.changed",
            json!({"reason": reason, "source": snapshot}),
            &[PERM_SOURCE],
        );
    }

    fn apply_source_preempt_event(&self, owner: &str, id: &str, by: &str, reason: &str, action: &str) {
        // Событие конкретному плагину, которое его источник вытеснен более приоритетным.
        self.push_event_to(
            owner,
            "source.preempt",
            json!({"id": id, "by": by, "reason": reason, "action": action}),
            &[PERM_SOURCE],
        );
    }

    async fn stop_preempted_source(&self, owner: &str, action: &str) -> bool {
        let Some(provider) = self.music_provider(owner) else { return false };
        let op = if action == "pause" { "pause" } else { "stop" };
        let res = tokio::time::timeout(
            Duration::from_secs(2),
            provider
                .runtime
                .request("music", json!({"op": op, "args": Value::Null}), Duration::from_secs(2)),
        )
        .await;
        matches!(res, Ok(Ok(_)))
    }

    /// Записать событие смены Master и разослать `volume.changed` подписчикам (`system.volume`).
    /// Повторное событие с теми же `percent`/`muted` не плодит sequence.
    pub(crate) async fn system_source_register(&self, m: &Manifest, params: Value) -> Result<Value, String> {
        let id = parse_source_id(m, &params, false)?.unwrap_or_else(|| m.id.clone());
        let entry = SourceEntry::new(m, id.clone(), params)?;
        let snapshot = entry.snapshot();
        let (previous_active, preempted) = {
            let mut st = self.system.lock().unwrap();
            if let Some(existing) = st.sources.get(&id)
                && existing.owner != m.id
            {
                return Err(format!("источник «{id}» уже принадлежит другому плагину"));
            }
            let was_active = Self::active_source_id(&st);
            let playing = entry.playing || entry.active();
            // Повторный register того же id тем же владельцем не должен терять
            // claim/preempted существующей записи (status.claimed и source.claimed совпадают).
            let (claimed, preempted_state) = st
                .sources
                .get(&id)
                .map(|existing| (st.claim.as_deref() == Some(id.as_str()), existing.preempted.clone()))
                .unwrap_or((false, None));
            let mut preempted = Vec::new();
            if playing {
                let ids: Vec<String> = st
                    .sources
                    .iter()
                    .filter(|(sid, s)| {
                        *sid != &id
                            && s.active()
                            && s.owner != m.id
                            && s.preempted.as_deref() != Some("switch")
                            && (s.playing || s.paused || Some((*sid).clone()) == st.claim || was_active.as_deref() == Some(sid.as_str()))
                    })
                    .map(|(sid, _)| sid.clone())
                    .collect();
                for other in &ids {
                    let Some(prev) = st.sources.get(other) else { continue };
                    if !prev.allows_stop() {
                        return Err(format!(
                            "источник „{}“ плагина {} не разрешает остановку (нужна возможность pause или stop)",
                            other, prev.owner
                        ));
                    }
                }
                for other in ids {
                    let action = st.sources.get(&other).map(|s| s.stop_action()).unwrap_or("stop");
                    if st.claim.as_deref() == Some(other.as_str()) {
                        st.claim = None;
                    }
                    if let Some(prev) = st.sources.get_mut(&other) {
                        prev.preempted = Some("switch".into());
                        prev.claimed = false;
                        preempted.push((other, prev.owner.clone(), action.to_owned()));
                    }
                }
            }
            st.source_seq = st.source_seq.wrapping_add(1);
            let seq = st.source_seq;
            let mut entry = entry;
            entry.updated_seq = seq;
            entry.claimed = claimed;
            entry.preempted = preempted_state;
            st.sources.insert(id.clone(), entry);
            (was_active, preempted)
        };
        let _ = previous_active;
        let snapshot = self
            .system
            .lock()
            .unwrap()
            .sources
            .get(&id)
            .map(SourceEntry::snapshot)
            .unwrap_or(snapshot);
        for (old_id, old_owner, action) in preempted {
            let old_snapshot = {
                let st = self.system.lock().unwrap();
                Self::source_snapshot_locked(&st, &old_id)
            };
            self.apply_source_preempt_event(&old_owner, &old_id, &id, "switch", &action);
            self.stop_preempted_source(&old_owner, &action).await;
            self.apply_source_event("preempted", old_snapshot);
        }
        self.apply_source_event("registered", snapshot.clone());
        Ok(json!({"ok": true, "id": id, "source": snapshot}))
    }

    pub(crate) async fn system_source_update(&self, m: &Manifest, params: Value) -> Result<Value, String> {
        let id = self.resolve_source_id(m, &params)?;
        let (snapshot, preempted) = {
            let mut st = self.system.lock().unwrap();
            let (mut next, was_active, was_playing) = {
                let Some(entry) = st.sources.get(&id) else {
                    return Err(format!("источник «{id}» не зарегистрирован"));
                };
                if entry.owner != m.id {
                    return Err(format!("источник «{id}» принадлежит другому плагину"));
                }
                let was = (entry.active(), entry.playing);
                let mut next = entry.clone();
                next.apply_in_place(params)?;
                if !next.playing && next.preempted.as_deref() == Some("switch") {
                    next.preempted = None;
                }
                if !next.active() && next.preempted.is_some() {
                    next.preempted = None;
                }
                (next, was.0, was.1)
            };
            let active_now = next.active();
            let became_active = (!was_active && active_now) || (!was_playing && next.playing);
            let mut preempted = Vec::new();
            if active_now && became_active {
                let claim = st.claim.clone();
                let ids: Vec<String> = st
                    .sources
                    .iter()
                    .filter(|(sid, s)| {
                        *sid != &id
                            && s.active()
                            && s.owner != m.id
                            && s.preempted.as_deref() != Some("switch")
                            && (s.playing || s.paused || Some((*sid).clone()) == claim)
                    })
                    .map(|(sid, _)| sid.clone())
                    .collect();
                for other in &ids {
                    let Some(prev) = st.sources.get(other) else { continue };
                    if !prev.allows_stop() {
                        return Err(format!(
                            "источник „{}“ плагина {} не разрешает остановку (нужна возможность pause или stop)",
                            other, prev.owner
                        ));
                    }
                }
                for other in ids {
                    let action = st.sources.get(&other).map(|s| s.stop_action()).unwrap_or("stop");
                    if st.claim.as_deref() == Some(other.as_str()) {
                        st.claim = None;
                    }
                    if let Some(prev) = st.sources.get_mut(&other) {
                        prev.preempted = Some("switch".into());
                        prev.claimed = false;
                        preempted.push((other, prev.owner.clone(), action.to_owned()));
                    }
                }
            }
            let seq = st.source_seq.wrapping_add(1);
            st.source_seq = seq;
            next.updated_seq = seq;
            st.sources.insert(id.clone(), next);
            let snap = st.sources.get(&id).map(SourceEntry::snapshot).unwrap_or(Value::Null);
            (snap, preempted)
        };
        for (old_id, old_owner, action) in preempted {
            let old_snapshot = {
                let st = self.system.lock().unwrap();
                Self::source_snapshot_locked(&st, &old_id)
            };
            self.apply_source_preempt_event(&old_owner, &old_id, &id, "switch", &action);
            self.stop_preempted_source(&old_owner, &action).await;
            self.apply_source_event("preempted", old_snapshot);
        }
        self.apply_source_event("updated", snapshot.clone());
        Ok(json!({"ok": true, "id": id, "source": snapshot}))
    }

    pub(crate) async fn system_source_claim(&self, m: &Manifest, params: Value) -> Result<Value, String> {
        let id = self.resolve_source_id(m, &params)?;
        let (snapshot, old) = {
            let mut st = self.system.lock().unwrap();
            let Some(entry) = st.sources.get(&id) else {
                return Err(format!("источник «{id}» не зарегистрирован"));
            };
            if entry.owner != m.id {
                return Err(format!("источник «{id}» принадлежит другому плагину"));
            }
            let old = st
                .claim
                .as_ref()
                .filter(|c| *c != &id)
                .and_then(|c| st.sources.get(c).map(|s| (c.clone(), s.owner.clone(), s.stop_action().to_owned())));
            if let Some((old_id, _old_owner, _action)) = &old {
                let Some(prev) = st.sources.get(old_id) else { unreachable!() };
                if !prev.allows_stop() {
                    return Err(format!(
                        "источник „{}“ плагина {} не разрешает остановку (нужна возможность pause или stop)",
                        old_id, prev.owner
                    ));
                }
            }
            let prev_claim = st.claim.clone().filter(|c| c != &id);
            if let Some(claim) = prev_claim
                && let Some(prev) = st.sources.get_mut(&claim)
            {
                prev.claimed = false;
                prev.preempted = Some("claim".into());
            }
            if let Some(entry) = st.sources.get_mut(&id) {
                entry.claimed = true;
            }
            st.claim = Some(id.clone());
            let seq = st.source_seq.wrapping_add(1);
            st.source_seq = seq;
            if let Some(entry) = st.sources.get_mut(&id) {
                entry.updated_seq = seq;
            }
            let snap = st.sources.get(&id).map(SourceEntry::snapshot).unwrap_or(Value::Null);
            (snap, old)
        };
        let mut preempted = Value::Null;
        if let Some((old_id, old_owner, action)) = old {
            preempted = json!(old_id);
            self.apply_source_preempt_event(&old_owner, &old_id, &id, "claim", &action);
            self.stop_preempted_source(&old_owner, &action).await;
        }
        self.apply_source_event("claimed", snapshot.clone());
        Ok(json!({"granted": true, "id": id, "source": snapshot, "preempted": preempted}))
    }

    pub(crate) async fn system_source_release(&self, m: &Manifest, params: Value) -> Result<Value, String> {
        let id = self.resolve_source_id(m, &params)?;
        let removed = {
            let mut st = self.system.lock().unwrap();
            let Some(entry) = st.sources.get(&id) else {
                return Err(format!("источник «{id}» не зарегистрирован"));
            };
            if entry.owner != m.id {
                return Err(format!("источник «{id}» принадлежит другому плагину"));
            }
            let removed = st.sources.remove(&id);
            if st.claim.as_deref() == Some(id.as_str()) {
                st.claim = None;
            }
            removed
        };
        let Some(entry) = removed else { return Err(format!("источник «{id}» не зарегистрирован")) };
        let snapshot = entry.snapshot();
        self.apply_source_event("released", snapshot.clone());
        Ok(json!({"released": true, "id": id, "source": snapshot}))
    }

    pub(crate) fn system_source_status(&self) -> Value {
        let base = self.system_status_value();
        let st = self.system.lock().unwrap();
        let active_id = Self::active_source_id(&st);
        let active = active_id.as_ref().and_then(|id| st.sources.get(id)).map(SourceEntry::snapshot);
        let claimed = st.claim.clone();
        let preempt = preempt_reason(&base);
        let casting_active = active.as_ref().is_some_and(|v| v["active"] == true);
        let local_music = base["local_music"].as_bool().unwrap_or(false);
        let priority = priority_for(&base, casting_active, local_music);
        let sources: Vec<Value> = st
            .sources
            .values()
            .map(SourceEntry::snapshot)
            .collect();
        let mut out = base;
        let obj = out.as_object_mut().unwrap();
        obj.insert("active_source".into(), active.map(Value::from).unwrap_or(Value::Null));
        obj.insert("claimed".into(), claimed.map(Value::from).unwrap_or(Value::Null));
        obj.insert("preempted".into(), preempt.map(Value::from).unwrap_or(Value::Null));
        obj.insert("priority".into(), json!(priority));
        obj.insert("sources".into(), Value::Array(sources));
        out
    }

    /// Записать событие сети (при смене IP/интерфейса) и разослать `net.changed`.
    pub(crate) fn source_for_owner(&self, owner: &str) -> Option<Value> {
        let st = self.system.lock().unwrap();
        Self::owner_source(&st, owner).map(SourceEntry::snapshot)
    }

    pub(crate) fn source_allows_pause(&self, owner: &str) -> bool {
        let st = self.system.lock().unwrap();
        match Self::owner_source(&st, owner) {
            Some(entry) => entry.allows_pause(),
            None => true,
        }
    }

    /// Голос/звонок вытесняет активный внешний источник: пометить, уведомить плагин
    /// (`source.preempt`) и разослать `source.changed` затронутым владельцам.
    pub(crate) fn source_begin_preempt(&self, owner: &str, by: &str, action: &str) {
        let changed: Vec<(String, Value)> = {
            let mut st = self.system.lock().unwrap();
            let mut changed = Vec::new();
            for s in st.sources.values_mut().filter(|s| s.owner == owner && s.active()) {
                if s.preempted.as_deref() == Some(by) {
                    continue;
                }
                s.preempted = Some(by.to_owned());
                changed.push((s.id.clone(), s.snapshot()));
            }
            changed
        };
        for (id, snapshot) in &changed {
            self.apply_source_preempt_event(owner, id, by, by, action);
            self.apply_source_event("preempted", snapshot.clone());
        }
    }

    pub(crate) fn source_end_preempt(&self, owner: &str, by: &str) {
        let changed: Vec<Value> = {
            let mut st = self.system.lock().unwrap();
            let mut changed = Vec::new();
            for s in st.sources.values_mut().filter(|s| s.owner == owner) {
                if s.preempted.as_deref() == Some(by) {
                    s.preempted = None;
                    changed.push(s.snapshot());
                }
            }
            changed
        };
        for snapshot in changed {
            self.apply_source_event("preempt_cleared", snapshot);
        }
    }

    /// Остановка/выгрузка плагина: снять его источники, разослать события.
    pub fn cleanup_plugin(&self, id: &str) {
        let removed: Vec<SourceEntry> = {
            let mut st = self.system.lock().unwrap();
            let removed: Vec<SourceEntry> = st
                .sources
                .values()
                .filter(|s| s.owner == id)
                .cloned()
                .collect();
            st.sources.retain(|_, s| s.owner != id);
            if let Some(claim) = st.claim.as_ref()
                && removed.iter().any(|s| &s.id == claim)
            {
                st.claim = None;
            }
            removed
        };
        for entry in removed {
            let snapshot = entry.snapshot();
            self.apply_source_event("plugin_exit", snapshot);
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::Hooks;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Mock {
        status: Arc<Mutex<Value>>,
    }

    impl Mock {
        fn new() -> Self {
            Self {
                status: Arc::new(Mutex::new(json!({
                    "in_call": false, "dialog": false, "house_call": false,
                    "multiroom_active": false, "timers_ringing": false, "alarm": false,
                    "local_music": false
                }))),
            }
        }
        fn hooks(&self) -> Hooks {
            let status = self.status.clone();
            Hooks {
                system_status: Box::new(move || status.lock().unwrap().clone()),
                ..Default::default()
            }
        }
    }

    fn manifest(id: &str, api: i64, permissions: &[&str]) -> Manifest {
        Manifest {
            id: id.into(),
            name: format!("Plugin {id}"),
            kind: "rust".into(),
            api,
            provides: vec!["music".into()],
            permissions: permissions.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn host(mock: &Mock) -> (Arc<Host>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-system-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        (Host::new(dir.clone(), mock.hooks()), dir)
    }

    fn priority_order_and_preemption_reasons_follow_spec() {
        let mut st = normalize_status(json!({}));
        assert_eq!(priority_for(&st, false, false), 0);
        st["local_music"] = json!(true);
        assert_eq!(priority_for(&st, false, true), PRIORITY_LOCAL_MUSIC);
        assert_eq!(priority_for(&st, true, true), PRIORITY_CASTING);
        st["timers_ringing"] = json!(true);
        assert_eq!(priority_for(&st, true, true), PRIORITY_TIMER);
        assert_eq!(preempt_reason(&st), Some("timer"));
        st["alarm"] = json!(true);
        assert_eq!(priority_for(&st, true, true), PRIORITY_TIMER);
        st["dialog"] = json!(true);
        assert_eq!(priority_for(&st, true, true), PRIORITY_VOICE);
        assert_eq!(preempt_reason(&st), Some("voice"));
        st["in_call"] = json!(true);
        assert_eq!(priority_for(&st, true, true), PRIORITY_CALL);
        assert_eq!(preempt_reason(&st), Some("call"));
        let normalized = normalize_status(json!({"dialog": true, "bogus": 1}));
        assert_eq!(normalized["dialog"], true);
        assert_eq!(normalized["in_call"], false);
        assert_eq!(normalized["house_call"], false);
        assert_eq!(normalized["multiroom_active"], false);
    }

    #[tokio::test]
    async fn source_registry_ownership_claim_release_preemption_and_cleanup() {
        let mock = Mock::new();
        let (host, dir) = host(&mock);
        let a = manifest("cast-a", 2, &[PERM_SOURCE]);
        let b = manifest("cast-b", 2, &[PERM_SOURCE]);
        let no = manifest("noperm", 2, &[]);
        assert!(host.plugin_rpc(&no, "system.source.register", json!({"kind": "dlna"})).await.is_err());
        assert!(host.plugin_rpc(&no, "system.source.status", Value::Null).await.is_err());

        // Валидация register до записи в реестр.
        for bad in [
            json!({}),
            json!({"kind": "chromecast"}),
            json!({"kind": "dlna", "id": "Bad ID"}),
            json!({"kind": "dlna", "capabilities": ["teleport"]}),
            json!({"kind": "dlna", "capabilities": "pause"}),
            json!({"kind": "dlna", "state": "flying"}),
            json!({"kind": "dlna", "position": -1}),
            json!({"kind": "dlna", "volume": 101}),
            json!({"kind": "dlna", "playing": "yes"}),
            json!({"kind": "dlna", "metadata": "bad"}),
        ] {
            assert!(host.system_source_register(&a, bad).await.is_err());
        }
        assert!(host.system_source_register(&a, json!({"kind": "dlna", "id": "dlna-1", "title": "Film", "artist": "A", "album": "B", "playing": true, "position": 10, "duration": 120, "capabilities": ["pause", "stop"], "volume": 55})).await.is_ok());

        // Другой владелец не может занять тот же id/обновить/освободить чужой источник.
        assert!(host.system_source_register(&b, json!({"kind": "airplay", "id": "dlna-1"})).await.is_err());
        assert!(host.system_source_update(&b, json!({"id": "dlna-1", "title": "x"})).await.is_err());
        assert!(host.system_source_release(&b, json!({"id": "dlna-1"})).await.is_err());

        // Второй источник при playing вытесняет первый (switch -> stop) и становится активным.
        let res = host.system_source_register(&b, json!({"kind": "airplay", "id": "airplay-1", "title": "Song", "playing": true, "duration": 200, "capabilities": ["pause", "seek"]})).await.unwrap();
        assert_eq!(res["source"]["kind"], "airplay");
        let status = host.system_source_status();
        assert_eq!(status["active_source"]["id"], "airplay-1");
        assert_eq!(status["sources"].as_array().unwrap().len(), 2);
        let old = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "dlna-1").unwrap();
        assert_eq!(old["preempted"], "switch");
        assert_eq!(status["in_call"], false);
        assert_eq!(status["dialog"], false);
        assert_eq!(status["house_call"], false);
        assert_eq!(status["multiroom_active"], false);
        assert_eq!(status["priority"], PRIORITY_CASTING);

        // Обновления: частичные, владелец проверяется, kind/id менять нельзя.
        assert!(host.system_source_update(&b, json!({"id": "airplay-1", "kind": "dlna"})).await.is_err());
        assert!(host.system_source_update(&b, json!({"id": "airplay-1", "playing": false, "paused": true, "state": "paused"})).await.is_ok());
        let status = host.system_source_status();
        let air = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "airplay-1").unwrap();
        assert_eq!(air["playing"], false);
        assert_eq!(air["paused"], true);
        assert_eq!(air["state"], "paused");
        assert_eq!(air["title"], "Song");
        assert!(host.system_source_update(&b, json!({"id": "airplay-1", "position": 50})).await.is_ok());
        assert_eq!(host.source_for_owner("cast-b").unwrap()["position"], 50.0);

        // claim захватывает эксклюзивное владение, другой claim вытесняет прежний.
        let claim_b = host.system_source_claim(&b, json!({})).await.unwrap();
        assert_eq!(claim_b["granted"], true);
        assert_eq!(host.system_source_status()["claimed"], "airplay-1");
        let claim_a = host.system_source_claim(&a, json!({"id": "dlna-1"})).await.unwrap();
        assert_eq!(claim_a["granted"], true);
        assert_eq!(claim_a["preempted"], "airplay-1");
        let status = host.system_source_status();
        assert_eq!(status["claimed"], "dlna-1");
        let air = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "airplay-1").unwrap();
        assert_eq!(air["claimed"], false);
        assert_eq!(air["preempted"], "claim");

        // release снимает источник и возвращает события синхронизации/очистки.
        let rel = host.system_source_release(&a, json!({"id": "dlna-1"})).await.unwrap();
        assert_eq!(rel["released"], true);
        assert_eq!(host.system_source_status()["claimed"], Value::Null);
        assert!(host.system_source_release(&a, json!({"id": "dlna-1"})).await.is_err());
        // Остановка плагина чистит его источники.
        host.cleanup_plugin("cast-b");
        assert!(host.source_for_owner("cast-b").is_none());
        assert_eq!(host.system_source_status()["sources"].as_array().unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn source_update_is_atomic_on_partial_invalid_payload() {
        let mock = Mock::new();
        let (host, dir) = host(&mock);
        let a = manifest("cast-a", 2, &[PERM_SOURCE]);
        host.system_source_register(
            &a,
            json!({"id": "src-1", "kind": "dlna", "title": "Old", "artist": "A", "playing": true, "capabilities": ["pause"], "volume": 30}),
        )
        .await
        .unwrap();
        let before = host.system_source_status();
        // Ошибка в volume/state не должна оставлять частично применённые title/album.
        assert!(host.system_source_update(&a, json!({"id": "src-1", "title": "New", "album": "X", "volume": 999})).await.is_err());
        assert_eq!(host.system_source_status()["sources"], before["sources"]);
        assert!(host.system_source_update(&a, json!({"id": "src-1", "title": "New", "state": "flying"})).await.is_err());
        assert_eq!(host.system_source_status()["sources"], before["sources"]);
        assert!(host.system_source_update(&a, json!({"id": "src-1", "title": "New", "capabilities": ["teleport"]})).await.is_err());
        assert_eq!(host.system_source_status()["sources"], before["sources"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn reregister_preserves_claim_and_preempted_state() {

    #[tokio::test]
    async fn source_preempt_requires_victim_consent_for_register_update_and_claim() {
        let mock = Mock::new();
        let (host, dir) = host(&mock);
        let a = manifest("cast-a", 2, &[PERM_SOURCE]);
        let b = manifest("cast-b", 2, &[PERM_SOURCE]);
        host.system_source_register(&a, json!({"id": "a-1", "kind": "dlna", "playing": true, "capabilities": ["seek"]})).await.unwrap();
        // register другого активного источника не должен вытеснять victim без pause/stop.
        let err = host.system_source_register(&b, json!({"id": "b-1", "kind": "airplay", "playing": true})).await.unwrap_err();
        assert!(err.contains("не разрешает остановку"), "{err}");
        let status = host.system_source_status();
        let a1 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "a-1").unwrap();
        let b1 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "b-1");
        assert_eq!(a1["preempted"], Value::Null);
        assert_eq!(status["active_source"]["id"], "a-1");
        assert!(b1.is_none(), "новый источник не должен регистрироваться при отказе");

        // update до playing тоже не должен вытеснять.
        host.system_source_register(&b, json!({"id": "b-1", "kind": "airplay", "playing": false, "state": "idle"})).await.unwrap();
        let err = host.system_source_update(&b, json!({"id": "b-1", "playing": true})).await.unwrap_err();
        assert!(err.contains("pause или stop"), "{err}");
        let status = host.system_source_status();
        let a1 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "a-1").unwrap().clone();
        let b1 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "b-1").unwrap().clone();
        assert_eq!(a1["preempted"], Value::Null);
        assert_eq!(b1["playing"], false);

        // claim тоже не должен вытеснять victim без pause/stop.
        let err = host.system_source_claim(&b, json!({"id": "b-1"})).await.unwrap_err();
        assert!(err.contains("не разрешает остановку"), "{err}");
        let status = host.system_source_status();
        assert_eq!(status["claimed"], Value::Null);
        let a1 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "a-1").unwrap();
        assert_eq!(a1["claimed"], false);
        assert_eq!(a1["preempted"], Value::Null);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn source_preempt_uses_pause_or_stop_action_when_allowed() {
        let mock = Mock::new();
        let (host, dir) = host(&mock);
        let a = manifest("cast-a", 2, &[PERM_SOURCE]);
        let b = manifest("cast-b", 2, &[PERM_SOURCE]);
        // empty capabilities => allowed (совместимость), action stop.
        host.system_source_register(&a, json!({"id": "a-1", "kind": "dlna", "playing": true})).await.unwrap();
        host.system_source_register(&b, json!({"id": "b-1", "kind": "airplay", "playing": true})).await.unwrap();
        let status = host.system_source_status();
        let a1 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "a-1").unwrap();
        assert_eq!(a1["preempted"], "switch");

        // explicit pause capability => allowed.
        host.system_source_release(&a, json!({"id": "a-1"})).await.unwrap();
        host.system_source_release(&b, json!({"id": "b-1"})).await.unwrap();
        host.system_source_register(&a, json!({"id": "a-2", "kind": "dlna", "playing": true, "capabilities": ["pause"]})).await.unwrap();
        host.system_source_register(&b, json!({"id": "b-2", "kind": "airplay", "playing": true})).await.unwrap();
        let status = host.system_source_status();
        let a2 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "a-2").unwrap();
        assert_eq!(a2["preempted"], "switch");

        // explicit stop capability => allowed.
        host.system_source_release(&a, json!({"id": "a-2"})).await.unwrap();
        host.system_source_release(&b, json!({"id": "b-2"})).await.unwrap();
        host.system_source_register(&a, json!({"id": "a-3", "kind": "dlna", "playing": true, "capabilities": ["stop"]})).await.unwrap();
        host.system_source_register(&b, json!({"id": "b-3", "kind": "airplay", "playing": true})).await.unwrap();
        let status = host.system_source_status();
        let a3 = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "a-3").unwrap();
        assert_eq!(a3["preempted"], "switch");
        let _ = std::fs::remove_dir_all(dir);
    }
        let mock = Mock::new();
        let (host, dir) = host(&mock);
        let a = manifest("cast-a", 2, &[PERM_SOURCE]);
        let b = manifest("cast-b", 2, &[PERM_SOURCE]);
        host.system_source_register(&a, json!({"id": "src-1", "kind": "dlna", "playing": true})).await.unwrap();
        host.system_source_claim(&a, json!({"id": "src-1"})).await.unwrap();
        let status = host.system_source_status();
        assert_eq!(status["claimed"], "src-1");
        assert_eq!(status["sources"][0]["claimed"], true);

        // Повторный register тем же владельцем сохраняет claim (status.claimed == source.claimed).
        host.system_source_register(&a, json!({"id": "src-1", "kind": "dlna", "title": "Again", "playing": true})).await.unwrap();
        let status = host.system_source_status();
        assert_eq!(status["claimed"], "src-1");
        let src = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "src-1").unwrap().clone();
        assert_eq!(src["claimed"], true);
        assert_eq!(src["title"], "Again");

        // Вытеснение другим владельцем + повторный register сохраняют preempted.
        host.system_source_register(&b, json!({"id": "b-1", "kind": "airplay", "playing": true})).await.unwrap();
        let status = host.system_source_status();
        let src = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "src-1").unwrap().clone();
        assert_eq!(src["claimed"], false);
        assert_eq!(src["preempted"], "switch");
        assert_eq!(status["claimed"], Value::Null);
        host.system_source_register(&a, json!({"id": "src-1", "kind": "dlna", "title": "Third", "playing": false, "state": "idle"})).await.unwrap();
        let status = host.system_source_status();
        let src = status["sources"].as_array().unwrap().iter().find(|s| s["id"] == "src-1").unwrap().clone();
        assert_eq!(src["claimed"], false);
        assert_eq!(src["preempted"], "switch");
        assert_eq!(src["title"], "Third");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn source_pause_capability_defaults() {
        let mock = Mock::new();
        let (host, dir) = host(&mock);
        let a = manifest("cast-a", 2, &[PERM_SOURCE]);
        // До регистрации пауза разрешена (совместимость со старыми музыкальными плагинами).
        assert!(host.source_allows_pause("cast-a"));
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            host.system_source_register(&a, json!({"kind": "dlna", "playing": true})).await.unwrap();
            assert!(host.source_allows_pause("cast-a"));
            host.system_source_update(&a, json!({"capabilities": ["stop"]})).await.unwrap();
            assert!(!host.source_allows_pause("cast-a"));
            host.system_source_update(&a, json!({"capabilities": ["pause", "seek"]})).await.unwrap();
            assert!(host.source_allows_pause("cast-a"));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn source_update_error_keeps_seq_and_pause_capability_is_deterministic() {
        let mock = Mock::new();
        let (host, dir) = host(&mock);
        let a = manifest("cast-a", 2, &[PERM_SOURCE]);
        host.system_source_register(&a, json!({"id": "a-1", "kind": "dlna", "playing": true})).await.unwrap();
        let seq = host.system.lock().unwrap().source_seq;
        // Ошибка валидации не меняет source_seq и запись.
        assert!(host.system_source_update(&a, json!({"id": "a-1", "title": "New", "volume": 999})).await.is_err());
        assert_eq!(host.system.lock().unwrap().source_seq, seq);
        assert_eq!(host.source_for_owner("cast-a").unwrap()["title"], "");
        host.system_source_update(&a, json!({"id": "a-1", "title": "ok"})).await.unwrap();
        assert_eq!(host.system.lock().unwrap().source_seq, seq + 1);

        // Два источника одного владельца: выбор для pause не зависит от лексикографического id.
        host.system_source_register(&a, json!({"id": "a-2", "kind": "airplay", "playing": true, "capabilities": ["stop"]})).await.unwrap();
        assert!(!host.source_allows_pause("cast-a"));
        host.system_source_update(&a, json!({"id": "a-1", "playing": true, "capabilities": ["pause"]})).await.unwrap();
        assert!(host.source_allows_pause("cast-a"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
