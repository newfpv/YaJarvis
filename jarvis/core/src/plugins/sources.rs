//! Реестр внешних плееров Rust API 2. Сеанс соответствует одному запуску процесса.
use super::{Host, Manifest};
use jarvis_plugin_sdk::process::rpc::Peer;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

const PERMISSION: &str = "system.source";
const STALE: &str = "Состояние плееров изменилось. Запросите system.source.status";
const CLOSED: &str = "Плеер отключён";

pub(super) struct Session {
    peer: Mutex<Option<Peer>>,
}
impl Session {
    fn peer(&self) -> Result<Peer, String> {
        self.peer
            .lock()
            .unwrap()
            .as_ref()
            .filter(|p| p.running())
            .cloned()
            .ok_or_else(|| CLOSED.into())
    }
}

pub(super) struct Lifetime {
    pub session: Arc<Session>,
    host: Weak<Host>,
}
impl Lifetime {
    pub fn new(m: &Manifest, host: Weak<Host>) -> Option<Self> {
        (m.kind == "rust" && m.api == 2 && m.permissions.iter().any(|p| p == PERMISSION)).then(
            || Self {
                session: Arc::new(Session {
                    peer: Mutex::new(None),
                }),
                host,
            },
        )
    }
    pub fn bind(&self, peer: Peer) {
        *self.session.peer.lock().unwrap() = Some(peer);
    }
}
impl Drop for Lifetime {
    fn drop(&mut self) {
        self.session.peer.lock().unwrap().take();
        let Some(host) = self.host.upgrade() else {
            return;
        };
        let removed = {
            let mut state = host.sources.state.lock().unwrap();
            let ids: Vec<_> = state
                .entries
                .values()
                .filter(|e| Arc::ptr_eq(&e.session, &self.session))
                .map(|e| e.id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| state.remove(&id))
                .collect::<Vec<_>>()
        };
        for entry in removed {
            host.source_event("plugin_exit", entry.snapshot());
        }
    }
}

#[derive(Default)]
pub(super) struct Registry {
    state: Mutex<State>,
    // Не посылаем по две команды одному и тому же плееру. Ответные update и
    // release остаются доступны во время ожидания и меняют версию реестра.
    switching: tokio::sync::Mutex<()>,
}
#[derive(Default)]
struct State {
    entries: BTreeMap<String, Entry>,
    seq: u64,
}
impl State {
    fn preferred(&self, owner: Option<&str>) -> Option<&Entry> {
        self.entries
            .values()
            .filter(|e| owner.is_none_or(|id| id == e.owner))
            .filter(|e| owner.is_some() || e.occupies())
            .max_by_key(|e| (e.claimed, e.occupies(), e.playing, e.paused, e.updated_seq))
    }
    fn remove(&mut self, id: &str) -> Option<Entry> {
        let mut entry = self.entries.remove(id)?;
        entry.claimed = false;
        self.seq = self.seq.wrapping_add(1);
        Some(entry)
    }
}
const KINDS: &[&str] = &["dlna", "airplay", "ytm"];
const CAPABILITIES: &[&str] = &[
    "pause", "resume", "play", "seek", "next", "prev", "stop", "volume", "mute",
];
const STATES: &[&str] = &[
    "idle",
    "active",
    "playing",
    "paused",
    "stopped",
    "buffering",
];

#[derive(Clone)]
struct Entry {
    interruption: Option<u64>,
    session: Arc<Session>,
    id: String,
    owner: String,
    kind: String,
    name: String,
    state: String,
    playing: bool,
    paused: bool,
    title: String,
    artist: String,
    album: String,
    position: f64,
    duration: f64,
    volume: Option<i64>,
    capabilities: Vec<String>,
    claimed: bool,
    preempted: Option<String>,
    updated_seq: u64,
}

impl Entry {
    fn active(&self) -> bool {
        self.playing
            || self.paused
            || matches!(
                self.state.as_str(),
                "playing" | "paused" | "active" | "buffering"
            )
    }

    fn snapshot(&self) -> Value {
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
            "active": self.occupies(),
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

    fn occupies(&self) -> bool {
        self.claimed
            || (self.active() && !matches!(self.preempted.as_deref(), Some("switch" | "claim")))
    }
    fn allows(&self, action: &str) -> bool {
        self.capabilities.iter().any(|c| c == action)
    }
    fn stop_action(&self) -> Result<&'static str, String> {
        if self.allows("stop") {
            Ok("stop")
        } else if self.allows("pause") {
            Ok("pause")
        } else {
            Err("Источник не разрешает остановку (нужна возможность pause или stop)".into())
        }
    }
    fn new(
        m: &Manifest,
        session: &Arc<Session>,
        id: String,
        params: &Value,
    ) -> Result<Self, String> {
        let kind =
            parse_kind(opt_str(params, "kind", 32, false)?)?.ok_or("Укажите kind источника")?;
        Ok(Self {
            id,
            session: session.clone(),
            owner: m.id.clone(),
            kind,
            name: m.name.chars().take(120).collect(),
            state: "idle".into(),
            playing: false,
            paused: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            position: 0.0,
            duration: 0.0,
            volume: None,
            interruption: None,
            capabilities: vec![],
            claimed: false,
            preempted: None,
            updated_seq: 0,
        })
    }
    fn apply_in_place(&mut self, mut params: Value) -> Result<(), String> {
        if !params.is_object() {
            return Err("Нужны параметры источника".into());
        }
        if let Some(meta) = params.as_object_mut().unwrap().remove("metadata") {
            if meta.is_object() {
                let obj = params.as_object_mut().unwrap();
                for key in ["title", "artist", "album"] {
                    if !obj.contains_key(key)
                        && let Some(v) = meta.get(key)
                    {
                        obj.insert(key.into(), v.clone());
                    }
                }
            } else if !meta.is_null() {
                return Err("metadata: ожидается объект".into());
            }
        }
        if let Some(kind) = parse_kind(opt_str(&params, "kind", 32, false)?)?
            && kind != self.kind
        {
            return Err("kind источника нельзя изменить (вызовите release и register)".into());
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
                let n = v
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .ok_or("«volume»: ожидается число 0..100")?;
                if !(0.0..=100.0).contains(&n) {
                    return Err("«volume»: 0..100".into());
                }
                self.volume = Some(n.round() as i64);
            }
        }
        if let Some(caps) = parse_capabilities(&params)? {
            self.capabilities = caps;
        }
        let state_in = opt_str(&params, "state", 32, false)?;
        if let Some(s) = state_in.as_deref()
            && !STATES.contains(&s)
        {
            return Err(
                "state источника: idle, active, playing, paused, stopped или buffering".into(),
            );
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
                    self.playing = playing_in.unwrap_or(false);
                    self.paused = paused_in.unwrap_or(false);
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

fn clean_text(s: &str, max: usize, allow_empty: bool) -> Result<String, String> {
    if s.chars().any(|c| c.is_control()) {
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
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b':')
        })
}

fn opt_str(
    params: &Value,
    key: &str,
    max: usize,
    allow_empty: bool,
) -> Result<Option<String>, String> {
    let Some(v) = params.get(key) else {
        return Ok(None);
    };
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
            let n = v
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("«{key}»: ожидается число"))?;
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
    let Some(v) = params.get("capabilities") else {
        return Ok(None);
    };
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
            return Err(format!(
                "capabilities: неизвестное значение «{}»",
                clean_text(s, 32, false).unwrap_or_default()
            ));
        }
        if !out.iter().any(|x| x == s) {
            out.push(s.to_owned());
        }
    }
    Ok(Some(out))
}

fn parse_source_id_from_params(params: &Value) -> Result<Option<String>, String> {
    let Some(v) = params.get("id") else {
        return Ok(None);
    };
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Register,
    Update,
    Claim,
}

fn priority(status: &Value, casting: bool) -> (u8, Option<&'static str>) {
    if status["in_call"] == true || status["house_call"] == true {
        (5, Some("call"))
    } else if status["dialog"] == true {
        (4, Some("voice"))
    } else if status["alarm"] == true || status["timers_ringing"] == true {
        (3, Some("timer"))
    } else if casting {
        (2, None)
    } else if status["local_music"] == true {
        (1, None)
    } else {
        (0, None)
    }
}

fn confirmed(reply: &Value, action: &str) -> bool {
    let state = reply.get("state").unwrap_or(reply);
    if [reply, state, &reply["value"]].iter().any(|v| {
        **v == false
            || v.get("ok").is_some_and(|ok| ok != true)
            || v.get("pcm_released")
                .is_some_and(|released| released != true)
            || (!v["error"].is_null() && v["error"] != "")
    }) {
        return false;
    }
    if state.get("playing").is_some_and(|playing| playing != false) {
        return false;
    }
    match action {
        "pause" => {
            state["paused"] == true && state.get("active").is_none_or(|active| active == true)
        }
        "stop" => {
            state["active"] == false && state.get("paused").is_none_or(|paused| paused == false)
        }
        _ => false,
    }
}

impl Host {
    fn source_event(&self, reason: &str, snapshot: Value) {
        self.push_event(
            None,
            "source.changed",
            &[PERMISSION],
            |_| json!({"reason":reason,"source":snapshot}),
        );
    }
    fn preempt_event(&self, entry: &Entry, by: &str, reason: &str, action: &str) {
        self.push_event(
            Some(&entry.owner),
            "source.preempt",
            &[PERMISSION],
            |_| json!({"id":entry.id,"by":by,"reason":reason,"action":action}),
        );
        self.source_event("preempted", entry.snapshot());
    }

    pub(super) fn source_status(&self) -> Value {
        let base = (self.hooks.source_status)();
        let state = self.sources.state.lock().unwrap();
        let active = state.preferred(None);
        let (priority, reason) = priority(&base, active.is_some());
        let mut out = json!({
            "priority":priority,"preempted":reason,
            "claimed":state.entries.values().find(|e|e.claimed).map(|e|&e.id),
            "active_source":active.map(Entry::snapshot),
            "sources":state.entries.values().map(Entry::snapshot).collect::<Vec<_>>(),
        });
        for k in [
            "in_call",
            "house_call",
            "multiroom_active",
            "dialog",
            "timers_ringing",
            "alarm",
            "local_music",
        ] {
            out[k] = Value::Bool(base[k] == true);
        }
        out
    }

    pub(super) async fn source_rpc(
        &self,
        m: &Manifest,
        session: &Arc<Session>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        session.peer()?;
        let op = match method {
            "system.source.register" => Change::Register,
            "system.source.update" => Change::Update,
            "system.source.claim" => Change::Claim,
            "system.source.status" => return Ok(self.source_status()),
            "system.source.release" => {
                let entry = {
                    let mut state = self.sources.state.lock().unwrap();
                    let id = state.resolve(m, session, &params)?;
                    state.remove(&id).ok_or(STALE)?
                };
                let result = entry.snapshot();
                self.source_event("released", result.clone());
                return Ok(json!({"released":true,"id":entry.id,"source":result}));
            }
            _ => return Err("Неизвестный метод system.source".into()),
        };
        // Не держим блокировку реестра, пока плеер отвечает. Он может сам
        // прислать обновление или отключиться внутри вызова music.
        let (mut next, victim, seq, _guard) = {
            let state = self.sources.state.lock().unwrap();
            let (next, take) = state.prepare(m, session, op, params)?;
            let victim = if take { state.victim(&next)? } else { None };
            let guard = if victim.is_some() {
                Some(
                    self.sources
                        .switching
                        .try_lock()
                        .map_err(|_| "Идёт переключение плеера")?,
                )
            } else {
                None
            };
            (next, victim, state.seq, guard)
        };

        if let Some((old, action)) = &victim {
            let check_priority = || {
                if priority(&(self.hooks.source_status)(), true).1.is_some() {
                    return Err("Колонка занята разговором, звонком или таймером");
                }
                Ok(())
            };
            check_priority()?;
            let peer = old.session.peer()?;
            let reply = peer
                .call(
                    "music",
                    json!({"op":action,"args":{"source_id":old.id}}),
                    Duration::from_secs(2),
                )
                .await
                .map_err(|_| "Плеер не подтвердил остановку")?;
            if !confirmed(&reply, action) {
                return Err("Плеер не подтвердил остановку".into());
            }
            // За время ожидания мог начаться звонок или зазвонить будильник.
            check_priority()?;
        }
        let id = next.id.clone();
        let reason = if op == Change::Claim {
            "claim"
        } else {
            "switch"
        };
        let (snapshot, changed) = {
            let mut state = self.sources.state.lock().unwrap();
            session.peer()?;
            if state.seq != seq {
                return Err(STALE.into());
            }
            let changed = if let Some((old, action)) = &victim {
                old.session.peer()?;
                let prev = state.entries.get_mut(&old.id).ok_or(STALE)?;
                prev.claimed = false;
                prev.preempted = Some(reason.into());
                prev.playing = false;
                prev.paused = *action == "pause";
                prev.state = if prev.paused { "paused" } else { "stopped" }.into();
                Some(prev.clone())
            } else {
                None
            };
            if op == Change::Claim {
                for entry in state.entries.values_mut().filter(|e| e.owner == m.id) {
                    entry.claimed = false;
                }
                next.claimed = true;
            }
            state.seq = state.seq.wrapping_add(1);
            next.updated_seq = state.seq;
            let snapshot = next.snapshot();
            state.entries.insert(id.clone(), next);
            (snapshot, changed)
        };
        if let (Some(entry), Some((_, action))) = (&changed, &victim) {
            self.preempt_event(entry, &id, reason, action);
        }
        self.source_event(
            match op {
                Change::Register => "registered",
                Change::Update => "updated",
                Change::Claim => "claimed",
            },
            snapshot.clone(),
        );
        if op == Change::Claim {
            Ok(json!({"granted":true,"id":id,"source":snapshot,"preempted":changed.map(|s|s.id)}))
        } else {
            Ok(json!({"ok":true,"id":id,"source":snapshot}))
        }
    }

    pub(crate) fn source_allows_pause(&self, owner: &str) -> bool {
        let state = self.sources.state.lock().unwrap();
        state
            .preferred(Some(owner))
            .is_none_or(|e| !e.occupies() || e.capabilities.is_empty() || e.allows("pause"))
    }

    // Голосовая пауза уже подтверждена плеером. Звонок начинается только после
    // штатной проверки занятости. Повторно посылать music.pause не нужно.
    pub(crate) fn source_interruption(
        self: &Arc<Self>,
        provider: Option<&str>,
    ) -> Option<Interruption> {
        let reason = if provider.is_some() { "voice" } else { "call" };
        let (entry, mark) = {
            let mut state = self.sources.state.lock().unwrap();
            let source = state.preferred(provider)?;
            if !source.occupies() || source.preempted.is_some() {
                return None;
            }
            let id = source.id.clone();
            state.seq = state.seq.wrapping_add(1);
            let mark = state.seq;
            let e = state.entries.get_mut(&id)?;
            e.preempted = Some(reason.into());
            e.interruption = Some(mark);
            (e.clone(), mark)
        };
        self.preempt_event(&entry, reason, reason, "pause");
        Some(Interruption {
            host: Arc::downgrade(self),
            id: entry.id,
            mark,
        })
    }
}

pub(crate) struct Interruption {
    host: Weak<Host>,
    id: String,
    mark: u64,
}
impl Drop for Interruption {
    fn drop(&mut self) {
        let Some(host) = self.host.upgrade() else {
            return;
        };
        let snapshot = {
            let mut state = host.sources.state.lock().unwrap();
            let Some(entry) = state.entries.get_mut(&self.id) else {
                return;
            };
            if entry.interruption != Some(self.mark) {
                return;
            }
            entry.preempted = None;
            entry.interruption = None;
            let snapshot = entry.snapshot();
            state.seq = state.seq.wrapping_add(1);
            snapshot
        };
        host.source_event("preempt_cleared", snapshot);
    }
}

impl State {
    fn resolve(
        &self,
        m: &Manifest,
        session: &Arc<Session>,
        params: &Value,
    ) -> Result<String, String> {
        if !params.is_null() && !params.is_object() {
            return Err("Нужен объект с id источника".into());
        }
        let entry = match parse_source_id_from_params(params)? {
            Some(id) => self.entries.get(&id),
            None => self.preferred(Some(&m.id)),
        }
        .ok_or("Источник не зарегистрирован")?;
        if !Arc::ptr_eq(session, &entry.session) {
            return Err("Чужой источник".into());
        }
        Ok(entry.id.clone())
    }
    fn prepare(
        &self,
        m: &Manifest,
        session: &Arc<Session>,
        op: Change,
        params: Value,
    ) -> Result<(Entry, bool), String> {
        let id = if op == Change::Register {
            let id = parse_source_id_from_params(&params)?.unwrap_or_else(|| m.id.clone());
            if !valid_source_id(&id) {
                return Err("Некорректный id источника".into());
            }
            id
        } else {
            self.resolve(m, session, &params)?
        };
        let old = self.entries.get(&id);
        let mut next = if op == Change::Register {
            let mut entry = Entry::new(m, session, id, &params)?;
            if let Some(old) = old {
                if !Arc::ptr_eq(&old.session, session) {
                    return Err("Чужой источник".into());
                }
                if old.kind != entry.kind {
                    return Err("Сначала освободите источник".into());
                }
                entry.claimed = old.claimed;
                entry.interruption = old.interruption;
                entry.preempted.clone_from(&old.preempted);
            } else if self.entries.len() >= 64
                || self.entries.values().filter(|s| s.owner == m.id).count() >= 8
            {
                return Err("Слишком много источников".into());
            }
            entry
        } else {
            old.ok_or(STALE)?.clone()
        };
        if op != Change::Claim {
            next.apply_in_place(params)?;
        }
        let take = op == Change::Claim
            || (next.active()
                && (op == Change::Register
                    || old.is_none_or(|s| {
                        !s.active() || (!s.playing && next.playing) || (s.paused && !next.paused)
                    })));
        if take && next.interruption.is_none() {
            next.preempted = None;
        }
        Ok((next, take))
    }
    fn victim(&self, next: &Entry) -> Result<Option<(Entry, &'static str)>, String> {
        let mut other = self
            .entries
            .values()
            .filter(|s| s.owner != next.owner && s.occupies());
        let Some(prev) = other.next() else {
            return Ok(None);
        };
        if prev.interruption.is_some() {
            return Err("Плеер занят разговором или звонком".into());
        }
        let action = prev.stop_action()?;
        if other.next().is_some() {
            return Err("Несколько активных источников. Освободите лишние".into());
        }
        Ok(Some((prev.clone(), action)))
    }
}

#[cfg(test)]
mod tests;
