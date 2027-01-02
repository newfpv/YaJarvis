//! Общий интерфейс музыки. Поиск, аккаунт и декодирование принадлежат модулю-провайдеру.
use crate::{
    alice_music::AliceMusic,
    fastcmd,
    plugins::{Host, MusicProvider},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) mod panel;
mod recommendations;
use recommendations::{Exclusions, parse_dont_recommend_command};

tokio::task_local! {
    // Сервис выбирает сам плеер, в том числе по текущему треку и настройкам.
    // Ограничение действует только в вызове инструмента, не во всём плеере.
    pub(crate) static PROMPT_ACCESS: crate::plugins::dialog_access::PromptAccess;
}

fn check_prompt_access(provider: Option<&str>) -> Result<(), String> {
    PROMPT_ACCESS.try_with(|access| {
        if access.revoked() { return Err("Разрешение на разговор отозвано.".into()); }
        if provider == Some(access.plugin()) { return Err("Музыкальный сервис инициатора недоступен в этом разговоре.".into()); }
        Ok(())
    }).unwrap_or(Ok(()))
}

/// Режим экрана часов во время воспроизведения (глобальный или запрошенный плагином).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginDisplayMode {
    #[default]
    Bars,
    Title,
    Eyes,
    /// Прошло от начала трека или главы (`ММ:СС`, от часа — `Ч:ММ`).
    Elapsed,
    /// Осталось до конца трека или главы (`ММ:СС`, от часа — `Ч:ММ`).
    Remaining,
    /// Прошло с начала книги (если переданы `total_pos`/`total_dur`, иначе как `Elapsed`).
    TotalElapsed,
    /// Осталось до конца книги (если переданы `total_pos`/`total_dur`, иначе как `Remaining`).
    TotalRemaining,
    /// Показать обычные часы.
    Off,
}

impl PluginDisplayMode {
    pub fn is_progress(self) -> bool {
        matches!(self, Self::Elapsed | Self::Remaining | Self::TotalElapsed | Self::TotalRemaining)
    }
}

impl From<crate::settings::MusicDisplayStyle> for PluginDisplayMode {
    fn from(style: crate::settings::MusicDisplayStyle) -> Self {
        match style {
            crate::settings::MusicDisplayStyle::Bars => Self::Bars,
            crate::settings::MusicDisplayStyle::Title => Self::Title,
            crate::settings::MusicDisplayStyle::Eyes => Self::Eyes,
            crate::settings::MusicDisplayStyle::Elapsed => Self::Elapsed,
            crate::settings::MusicDisplayStyle::Remaining => Self::Remaining,
            crate::settings::MusicDisplayStyle::Off
            | crate::settings::MusicDisplayStyle::OrionSpectrum
            | crate::settings::MusicDisplayStyle::OrionColumns
            | crate::settings::MusicDisplayStyle::OrionMirror
            | crate::settings::MusicDisplayStyle::OrionPulse
            | crate::settings::MusicDisplayStyle::OrionWave => Self::Off,
        }
    }
}

/// Пожелание музыкального плагина, что показывать на экране часов во время его воспроизведения.
/// Если не задано (`None`), используется общая настройка колонки (`led.music_display`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteDisplay {
    /// Переопределение режима экрана (`elapsed`, `remaining`, `total_elapsed`, `total_remaining`,
    /// `bars`, `eyes`, `title`, `off`). `None` — использовать настройку колонки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<PluginDisplayMode>,
    /// Чередовать время с номером главы (`chapter` / `chapters`), если они переданы.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter: Option<bool>,
    /// Произвольный короткий текст (напр. `"104.7"`, `"CH 5"`, `"2-16"` или бегущая строка),
    /// который плагин хочет вывести на экран часов вместо времени/эквалайзера.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Remote {
    pub playing: bool,
    pub active: bool,
    pub paused: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub loading: bool,
    pub proposal: bool,
    /// Плагин отдаёт звук ядру (`music.pcm`) и приглушается по `volume`: пауза под голос не нужна.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mixed: bool,
    pub personal_search: bool,
    pub repeat: bool,
    pub cur: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    pub pos: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dur: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_pos: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_dur: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapters: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<RemoteDisplay>,
    pub status: String,
}

impl Remote {
    fn duration(&self) -> f64 {
        let cur_dur = self
            .cur
            .as_object()
            .and_then(|o| {
                o.get("Duration")
                    .or_else(|| o.get("duration"))
                    .and_then(Value::as_f64)
                    .or_else(|| {
                        o.get("durationMs")
                            .or_else(|| o.get("duration_ms"))
                            .and_then(Value::as_f64)
                            .map(|ms| ms / 1000.0)
                    })
            })
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(0.0);
        self
            .dur
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(cur_dur)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackProgress {
    pub pos: f64,
    pub dur: f64,
    pub total_pos: Option<f64>,
    pub total_dur: Option<f64>,
    pub chapter: Option<u32>,
    pub chapters: Option<u32>,
    pub style_override: Option<PluginDisplayMode>,
    pub show_chapter: Option<bool>,
    pub text: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PlayingCover {
    pub source: String,
    pub track_id: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoicePauseToken {
    pub provider: String,
    pub track_id: String,
    pub seq: u64,
}

fn track_cover(track: &Value) -> &str {
    track.as_object().map_or("", |track| str_field(track, &[
        "Art", "art", "cover", "Cover", "coverUrl", "cover_url", "coverUri",
        "Thumb", "thumb", "thumbnail", "artwork", "image",
    ]))
}

fn snapshot_cover(snapshot: &Value, id: &str) -> Option<String> {
    if snapshot.get("playing").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let track = snapshot.get("track").or_else(|| snapshot.get("cur")).unwrap_or(&Value::Null);
    let reported_id = track_id(track);
    if !id.is_empty() && !reported_id.is_empty() && reported_id != id {
        return None;
    }
    let artwork = track.as_object().map_or("", |track| str_field(track, &["Art", "art"]));
    [artwork, track_cover(snapshot), track_cover(track)]
        .into_iter().find(|url| !url.is_empty()).map(str::to_owned)
}

const LOCAL_RESUME_WINDOW: Duration = Duration::from_secs(300);
/// Сколько секунд верим времени трека без вестей от плагина.
const PROGRESS_STALE: f64 = 20.0;
const RECENT_HISTORY_FILE: &str = "music-history.json";
const RECENT_HISTORY_MAX: usize = 60;
const UNIFIED_HISTORY_MAX: usize = 50;
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
struct RecentEntry {
    source: String,
    source_name: String,
    track: Value,
    updated_ms: i64,
}

#[derive(Default)]
struct RecentLedger {
    loaded: bool,
    entries: Vec<RecentEntry>,
}

pub struct Music {
    state: Mutex<Remote>,
    updates: Mutex<panel::Updates>,
    panel_tx: tokio::sync::watch::Sender<()>,
    refresh_tx: tokio::sync::watch::Sender<String>,
    remote_at: Mutex<Option<Instant>>,
    pub(crate) phone: crate::bluetooth::media::Phone,
    start_lock: tokio::sync::Mutex<()>,
    paused_at: Mutex<Option<Instant>>,
    active_provider: Mutex<Option<String>>,
    /// Кого и когда остановили, чтобы заиграл другой.
    left: Mutex<Option<(String, Instant)>>,
    transport_seq: AtomicU64,
    voice_pause: Mutex<Option<VoicePauseToken>>,
    data_dir: OnceLock<PathBuf>,
    provider_names: Mutex<HashMap<String, String>>,
    recent: Mutex<RecentLedger>,
    exclusions: Arc<Mutex<Exclusions>>,
    pub alice: Mutex<AliceMusic>,
    button: Mutex<Button>,
    cancel: tokio::sync::watch::Sender<u64>,
    playing_tx: tokio::sync::watch::Sender<bool>,
    active_tx: tokio::sync::watch::Sender<bool>,
    preferred: OnceLock<Box<dyn Fn() -> String + Send + Sync>>,
}

#[derive(Default)]
struct Button {
    youtube_pause: bool,
    at: Option<Instant>,
}
impl Default for Music {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            updates: Mutex::default(),
            panel_tx: tokio::sync::watch::channel(()).0,
            refresh_tx: tokio::sync::watch::channel(String::new()).0,
            remote_at: Mutex::default(),
            phone: Default::default(),
            start_lock: tokio::sync::Mutex::new(()),
            paused_at: Mutex::default(),
            active_provider: Mutex::default(),
            left: Mutex::default(),
            transport_seq: AtomicU64::new(0),
            voice_pause: Mutex::default(),
            data_dir: OnceLock::new(),
            provider_names: Mutex::default(),
            recent: Mutex::default(),
            exclusions: Arc::default(),
            alice: Mutex::default(),
            button: Mutex::default(),
            cancel: tokio::sync::watch::channel(0).0,
            playing_tx: tokio::sync::watch::channel(false).0,
            active_tx: tokio::sync::watch::channel(false).0,
            preferred: OnceLock::new(),
        }
    }
}

/// Источник без явного указания: сначала явно выбранный в настройках, иначе подключённый
/// (Яндекс Музыка первой), и лишь затем любой.
fn default_provider(providers: Vec<MusicProvider>, preferred: &str) -> MusicProvider {
    let pick = |want: &dyn Fn(&MusicProvider) -> bool| providers.iter().find(|p| want(p)).cloned();
    pick(&|p| !preferred.is_empty() && preferred != "alice" && p.id == preferred)
        .or_else(|| pick(&|p| p.ready && p.id == "yandex-music"))
        .or_else(|| pick(&|p| p.ready))
        .or_else(|| pick(&|p| p.id == "yandex-music"))
        .unwrap_or_else(|| providers[0].clone())
}

/// Подборка источника на просьбу без названия.
fn default_query(provider: &str) -> &'static str {
    match provider {
        "yandex-music" => "Моя волна",
        "youtube" => "Популярные музыкальные хиты",
        _ => "Музыка",
    }
}

/// Сколько ждать музыку Алисы после просьбы голосом: она сначала отвечает, потом включает.
pub(crate) const ALICE_START_WAIT: Duration = Duration::from_secs(12);
/// О том, что музыка играет, мы знаем только из журналов Алисы, поэтому не утверждаем, что её нет.
pub(crate) const ALICE_NOT_PLAYING: &str = "Попросил Алису, но музыки пока не слышно.";

/// true, как только playing() сработал; false, если за window так и не сработал.
pub(crate) async fn wait_until(window: Duration, playing: impl Fn() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + window;
    loop {
        if playing() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// «Моя волна» без уточнений: это подборка Яндекс Музыки, в других сервисах такого запроса нет.
pub(crate) fn wave_query(query: &str) -> bool {
    matches!(fastcmd::strip_lead(&fastcmd::norm_text(query)).as_str(),
        "моя волна" | "мою волну" | "включи мою волну" | "поставь мою волну" | "запусти мою волну")
}

/// Просят просто музыку, без названия, исполнителя и сервиса. Начало фразы не важно:
/// распознаватель часто искажает слово активации.
pub(crate) fn plain_music_query(text: &str) -> bool {
    let norm = fastcmd::norm_text(split_shuffle_suffix(text).0);
    let words: Vec<&str> = norm.split_whitespace().collect();
    let tail = words.iter()
        .rposition(|w| matches!(*w, "включи" | "включай" | "включите" | "поставь" | "запусти" | "вруби" | "сыграй"))
        .map_or(&words[..], |i| &words[i + 1..]);
    tail.iter().any(|w| matches!(*w, "музыка" | "музыку" | "музычку"))
        && tail.iter().all(|w| matches!(*w, "музыка" | "музыку" | "музычку" | "мне" | "нам" | "пожалуйста"
            | "какую" | "нибудь" | "любую" | "просто" | "давай" | "уже"))
}

fn is_unsupported_op(err: &str) -> bool {
    let lower = err.to_lowercase();
    [
        "неизвест",
        "не поддержив",
        "unknown",
        "unsupported",
        "not implemented",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn normalize_source_token(s: &str) -> String {
    s.to_lowercase()
        .replace('ё', "е")
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn matches_requested_source(p: &MusicProvider, requested: &str) -> bool {
    let raw = requested.trim();
    if raw.is_empty() {
        return false;
    }
    if p.id.eq_ignore_ascii_case(raw) || p.name.to_lowercase() == raw.to_lowercase() {
        return true;
    }
    let norm_req = normalize_source_token(raw);
    if norm_req.is_empty() {
        return false;
    }
    if p.id == "youtube"
        && matches!(
            norm_req.as_str(),
            "youtube" | "ютуб" | "ютьюб" | "yt" | "youtube music" | "ютуб музыка"
        )
    {
        return true;
    }
    if p.id == "yandex-music"
        && matches!(
            norm_req.as_str(),
            "яндекс" | "яндекс музыка" | "ямузыка" | "yandex" | "yandex music" | "yandex-music"
        )
    {
        return true;
    }
    let norm_id = normalize_source_token(&p.id);
    let norm_name = normalize_source_token(&p.name);
    let alias = if norm_req == "вк" { "vk" } else { norm_req.as_str() };
    norm_id == norm_req
        || norm_name == norm_req
        || (alias.len() >= 2 && (norm_id.contains(alias) || norm_name.contains(alias)))
}

fn provider_aliases(id_norm: &str, name_norm: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    if id_norm.contains("vk") || name_norm.contains("vk") || name_norm.contains("вк") {
        out.extend_from_slice(&["в вк", "на вк", "с вк", "из вк", "через вк", "вконтакте", "vk"]);
    }
    if id_norm.contains("soundcloud") || name_norm.contains("soundcloud") || name_norm.contains("саундклауд") {
        out.extend_from_slice(&[
            "в саундклауде",
            "на саундклауде",
            "с саундклауда",
            "из саундклауда",
            "через саундклауд",
            "на саундклауд",
            "саундклауд",
            "саундклауде",
            "саундклауда",
            "на саунд клауде",
            "в саунд клауде",
            "на саунд клауд",
            "саунд клауд",
            "саунд клауде",
            "soundcloud",
        ]);
    }
    if id_norm.contains("spotify") || name_norm.contains("spotify") || name_norm.contains("спотифай") {
        out.extend_from_slice(&[
            "в спотифае",
            "на спотифае",
            "с спотифая",
            "из спотифая",
            "через спотифай",
            "спотифай",
            "спотифае",
            "спотифая",
            "spotify",
        ]);
    }
    if id_norm.contains("yandex") || name_norm.contains("яндекс") {
        out.extend_from_slice(&[
            "в яндекс музыке",
            "на яндекс музыке",
            "с яндекс музыки",
            "из яндекс музыки",
            "через яндекс музыку",
            "яндекс музыку",
            "яндекс музыке",
            "яндекс музыка",
            "яндекс музыки",
            "ямузыку",
            "ямузыке",
            "яндекс",
            "yandex music",
            "yandex",
        ]);
    }
    out
}

pub fn match_source_hint(providers: &[MusicProvider], text: &str) -> Option<String> {
    let padded = format!(
        " {} ",
        normalize_source_token(text)
    );
    if providers.iter().any(|p| p.id == "youtube")
        && YOUTUBE_PHRASES
            .iter()
            .any(|phrase| padded.contains(&format!(" {phrase} ")))
    {
        return Some("youtube".into());
    }
    for p in providers {
        if p.id == "youtube" {
            continue;
        }
        let id_norm = normalize_source_token(&p.id);
        let name_norm = normalize_source_token(&p.name);
        if provider_aliases(&id_norm, &name_norm)
            .into_iter()
            .any(|kw| padded.contains(&format!(" {kw} ")))
        {
            return Some(p.id.clone());
        }
        for candidate in [id_norm, name_norm] {
            if candidate.len() < 2 {
                continue;
            }
            for prep in ["на", "в", "во", "через", "из", "с", "по"] {
                if padded.contains(&format!(" {prep} {candidate} ")) {
                    return Some(p.id.clone());
                }
            }
        }
    }
    None
}

fn parse_music_response_state(out: &Value) -> Result<Option<Remote>, String> {
    let Some(st) = out.get("state").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    serde_json::from_value(st.clone())
        .map(Some)
        .map_err(|e| format!("состояние музыки: {e}"))
}

fn confirms_playback(out: &Value, state: Option<&Remote>) -> bool {
    if let Some(state) = state {
        return !state.paused && (state.playing || state.active);
    }
    // Старые плееры возвращают запущенный трек без конверта state.
    // Пустой ответ не подтверждает воспроизведение, но допускаем либо ID, либо Title.
    let value = out.get("value").unwrap_or(&Value::Null);
    let track = value.get("track").unwrap_or(value);
    !track_id(track).is_empty() || !track_title(track).is_empty()
}

fn unconfirmed_start_error(out: &Value) -> String {
    out.get("value")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "Плеер не подтвердил запуск".into())
}

fn voice_pause_ack(reply: &Value, track: &str) -> Option<Remote> {
    let state = reply.get("state").filter(|v| v.is_object()).unwrap_or(reply);
    if state["pcm_released"] == false || reply["pcm_released"] == false || reply["value"]["pcm_released"] == false {
        return None;
    }
    let st: Remote = serde_json::from_value(state.clone()).ok()?;
    let current = track_id(&st.cur);
    (st.active && st.paused && !st.playing
        && (track.is_empty() || current.is_empty() || current == track)).then_some(st)
}

fn provider_label(provider: &MusicProvider) -> String {
    if provider.id == "youtube" {
        "с YouTube".into()
    } else {
        format!("({})", provider.name)
    }
}

fn provider_label_for_reply(provider: &MusicProvider, reply: &Value) -> String {
    if provider.id == "youtube" {
        return "с YouTube".into();
    }
    let acc = reply
        .get("account_name")
        .and_then(Value::as_str)
        .or_else(|| {
            reply.get("account").and_then(|a| {
                a.as_str()
                    .or_else(|| a.get("label").or_else(|| a.get("display_name")).and_then(Value::as_str))
            })
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match acc {
        Some(name) => format!("({}, {name})", provider.name),
        None => format!("({})", provider.name),
    }
}

#[derive(Clone, Default)]
pub struct MusicPlayOpts<'a> {
    pub source: Option<&'a str>,
    pub account: Option<&'a str>,
    pub speaker: Option<&'a crate::bio::SpeakerMatch>,
}

fn attach_target_args(args: &mut Value, opts: &MusicPlayOpts<'_>) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if let Some(account) = opts.account.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("account".into(), Value::String(account.to_string()));
    }
    if let Some(speaker) = opts.speaker {
        obj.insert("speaker".into(), json!(speaker));
    }
}

pub(crate) fn call_timeout_secs(op: &str) -> (u64, bool) {
    let long = matches!(
        op,
        "play"
            | "play_id"
            | "play_liked"
            | "play_playlist"
            | "play_album"
            | "account_wave"
            | "enqueue"
            | "queue_play"
            | "propose"
            | "related"
            | "resume_saved"
            | "respond"
            | "next"
    );
    let timeout = if long {
        70
    } else if op == "suggest" {
        5
    } else if matches!(
        op,
        "cookies_set" | "account_begin" | "library" | "playlist_items" | "search" | "like" | "dislike" | "dont_recommend" | "allow_recommend"
    ) {
        30
    } else {
        10
    };
    (timeout, long)
}

impl Music {
    fn set_remote(&self, next: Remote) {
        let playing = next.playing;
        let active = next.active || next.loading;
        if !active && !playing { self.exclusions.lock().unwrap().stopped(); }
        let paused = next.paused && !next.playing;
        {
            let mut st = self.state.lock().unwrap();
            let was_paused = st.paused && !st.playing;
            *st = next;
            *self.remote_at.lock().unwrap() = playing.then(Instant::now);
            let mut at = self.paused_at.lock().unwrap();
            if paused {
                if !was_paused || at.is_none() {
                    *at = Some(Instant::now());
                }
            } else {
                *at = None;
            }
        }
        self.panel_changed();
        let _ = self.playing_tx.send_if_modified(|cur| {
            if *cur == playing {
                false
            } else {
                *cur = playing;
                true
            }
        });
        let _ = self.active_tx.send_if_modified(|cur| {
            if *cur == active {
                false
            } else {
                *cur = active;
                true
            }
        });
    }

    /// Основной источник из настроек: id плагина или пусто (выбрать сам).
    pub fn set_preferred_source(&self, f: Box<dyn Fn() -> String + Send + Sync>) {
        let _ = self.preferred.set(f);
    }

    pub fn active_provider_id(&self) -> Option<String> {
        self.active_provider.lock().unwrap().clone()
    }

    pub fn state(&self) -> Remote {
        self.state.lock().unwrap().clone()
    }

    pub fn playing(&self) -> bool {
        self.local_playing() || self.phone.playing()
    }

    /// Играет музыка плагина, то есть звук самого Джарвиса.
    pub(crate) fn plugin_playing(&self) -> bool {
        self.state.lock().unwrap().playing
    }

    /// У телефона и Алисы остаётся штатное управление громкостью.
    pub(crate) fn step_channel(&self) -> Option<crate::speakervol::Channel> {
        use crate::speakervol::Channel;
        if self.phone.playing() || self.alice_playing() {
            None
        } else if self.plugin_playing() || self.voice_pause.lock().unwrap().is_some() {
            // Пауза на время ответа сохраняет цель до остановки или смены трека.
            Some(Channel::Music)
        } else {
            Some(Channel::Voice)
        }
    }

    pub(crate) fn volume_action(&self, text: &str) -> Option<crate::speakervol::VolumeAction> {
        use crate::speakervol::{ChannelVolume, VolumeAction, parse_volume_command};
        let action = parse_volume_command(text)?;
        if let VolumeAction::Step(dir) = action && let Some(channel) = self.step_channel() {
            return Some(VolumeAction::Channel(ChannelVolume::Step(channel, dir)));
        }
        Some(action)
    }

    pub(crate) fn alice_playing(&self) -> bool {
        self.alice.lock().unwrap().playing()
    }

    /// Ждёт, пока заиграет Алиса, не дольше window. Ждём асинхронно и без
    /// start_lock: кнопки и другие команды в это время работают.
    pub(crate) async fn wait_alice_start(&self, window: Duration) -> bool {
        wait_until(window, || self.alice_playing()).await
    }

    pub(crate) fn local_playing(&self) -> bool {
        self.state.lock().unwrap().playing || self.alice.lock().unwrap().playing()
    }

    #[cfg(unix)]
    pub(crate) fn playback_changes(&self) -> tokio::sync::watch::Receiver<bool> {
        self.playing_tx.subscribe()
    }

    pub(crate) fn playing_title(&self) -> String {
        let state = self.state.lock().unwrap();
        if state.playing {
            return track_title(&state.cur);
        }
        let alice = self.alice.lock().unwrap();
        if alice.playing() {
            alice.title().to_owned()
        } else {
            String::new()
        }
    }

    pub(crate) fn playing_display(&self) -> Option<RemoteDisplay> {
        let state = self.state.lock().unwrap();
        if state.playing {
            return state.display.clone();
        }
        None
    }

    pub(crate) fn playing_progress(&self) -> Option<PlaybackProgress> {
        let state = self.state.lock().unwrap();
        if state.playing {
            let age = self.remote_at.lock().unwrap().map_or(0.0, |at| at.elapsed().as_secs_f64());
            // Играющий плагин сообщает о себе каждую секунду. Замолчал — время трека на дисплее уже неправда.
            if age > PROGRESS_STALE {
                return None;
            }
            let dt = age.min(5.0);
            let dur = state.duration();
            let pos = {
                let raw = state.pos.max(0.0) + dt;
                if dur > 0.0 { raw.min(dur) } else { raw }
            };
            let total_dur = state.total_dur.filter(|d| d.is_finite() && *d > 0.0);
            let total_pos = state
                .total_pos
                .filter(|p| p.is_finite() && *p >= 0.0)
                .map(|p| {
                    let raw = p + dt;
                    total_dur.map_or(raw, |td| raw.min(td))
                });
            let display = state.display.as_ref();
            return Some(PlaybackProgress {
                pos,
                dur,
                total_pos,
                total_dur,
                chapter: state.chapter.filter(|&c| c > 0),
                chapters: state.chapters.filter(|&c| c > 0),
                style_override: display.and_then(|d| d.mode),
                show_chapter: display.and_then(|d| d.chapter),
                text: display
                    .and_then(|d| d.text.as_deref())
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned),
            });
        }
        drop(state);
        let alice = self.alice.lock().unwrap();
        if alice.playing() {
            let (pos, dur) = alice.progress()?;
            return Some(PlaybackProgress {
                pos,
                dur,
                ..Default::default()
            });
        }
        None
    }

    /// Что прозвучит дальше. Очередь знает только сам плагин, и Spotify отдаёт её не с первого раза.
    async fn upcoming(&self, host: &Host) -> String {
        for _ in 0..4 {
            let shown = match self.call(host, "snapshot", Value::Null).await {
                Ok(shown) => shown,
                Err(e) => return format!("Не получилось: {e}"),
            };
            let next: Vec<String> = shown["next"].as_array().into_iter().flatten()
                .map(track_title).filter(|t| !t.is_empty()).take(5).collect();
            if !next.is_empty() {
                return format!("Дальше: {}.", next.join("; "));
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        "Дальше ничего не стоит: очередь пуста.".into()
    }

    pub fn cancel_voice_resume(&self) {
        self.bump_transport_seq();
    }

    fn bump_transport_seq(&self) -> u64 {
        *self.voice_pause.lock().unwrap() = None;
        self.transport_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Поставить активный музыкальный плагин на паузу для голосового ответа и вернуть токен автовозобновления.
    pub async fn pause_for_voice(&self, host: &Host) -> Option<VoicePauseToken> {
        let seq = self.transport_seq.load(Ordering::Acquire);
        let provider_id = self.active_provider_id()?;
        let target = host.music_provider(&provider_id)?;
        // Independent processes may hold the PCM device. In-process streams use
        // the normal mixer and ducking, so never pause them for a conversation.
        // On Bluetooth the mixer is ours (bluetooth::mix).
        // Официальный youtube api:2 — такой же RPC-провайдер, как Process api:2;
        // старый api:1 и встроенные/Lua остаются исключением.
        let pausable = match &target.runtime {
            crate::plugins::Runtime::Process(_) => true,
            crate::plugins::Runtime::Official(official) => official.is_api2(),
            _ => false,
        };
        if !pausable || self.state.lock().unwrap().mixed {
            return None;
        }
        if !host.source_allows_pause(&provider_id) { return None; }
        let track = {
            let st = self.state.lock().unwrap();
            if !st.playing { return None; }
            track_id(&st.cur)
        };
        if self.transport_seq.load(Ordering::Acquire) != seq { return None; }
        // Do not infer pause from a successful RPC alone. Older providers
        // report paused in state, newer ones can also signal actual PCM release.
        let request = |op: &'static str| target.runtime.request(
            "music", json!({"op": op, "args": Value::Null}), Duration::from_secs(3),
        );
        let acknowledged = async {
            let mut reply = request("pause").await.ok()?;
            loop {
                if self.transport_seq.load(Ordering::Acquire) != seq
                    || self.active_provider_id().as_deref() != Some(provider_id.as_str())
                    || reply["error"].as_str().is_some_and(|s| !s.is_empty()) {
                    return None;
                }
                if let Some(st) = voice_pause_ack(&reply, &track) { return Some(st); }
                tokio::time::sleep(Duration::from_millis(60)).await;
                reply = request("state").await.ok()?;
            }
        };
        let Ok(Some(st)) = tokio::time::timeout(Duration::from_millis(1400), acknowledged).await else {
            log::debug!("музыка: плагин не подтвердил паузу для ответа");
            return None;
        };
        let mut updates = self.updates.lock().unwrap();
        if self.transport_seq.load(Ordering::Acquire) != seq || self.active_provider_id().as_ref() != Some(&provider_id) {
            return None;
        }
        updates.begin_command();
        self.set_remote(st);
        let mut pause = self.voice_pause.lock().unwrap();
        if self.transport_seq.load(Ordering::Acquire) != seq {
            return None;
        }
        let token = VoicePauseToken { provider: provider_id, track_id: track, seq };
        *pause = Some(token.clone());
        Some(token)
    }

    /// Возобновить музыку только по валидному токену голосовой паузы (если пользователь сам не менял состояние).
    pub async fn resume_if_voice_paused(&self, host: &Host, token: &VoicePauseToken) -> bool {
        if self.phone.playing() { return false; }
        let valid = {
            let mut vp = self.voice_pause.lock().unwrap();
            if vp.as_ref() == Some(token) && self.transport_seq.load(Ordering::Acquire) == token.seq {
                vp.take();
                true
            } else {
                false
            }
        };
        if !valid {
            return false;
        }
        let can_resume = {
            let active_id = self.active_provider_id();
            let st = self.state.lock().unwrap();
            active_id.as_deref() == Some(token.provider.as_str())
                && st.active
                && st.paused
                && !st.playing
                && (token.track_id.is_empty() || track_id(&st.cur).is_empty() || track_id(&st.cur) == token.track_id)
        };
        if !can_resume {
            return false;
        }
        let Some(target) = host.music_provider(&token.provider) else {
            return false;
        };
        if self.transport_seq.compare_exchange(token.seq, token.seq.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        self.call_resolved_inner(host, target, "resume", Value::Null, false, false).await.is_ok()
    }

    pub(crate) fn playing_cover(&self) -> Option<PlayingCover> {
        let state = self.state();
        if state.playing {
            let source = self.active_provider_id().unwrap_or_default();
            let track_id = track_id(&state.cur);
            let mut url = track_cover(&state.cur).to_owned();
            if url.is_empty() {
                url = state.cover.unwrap_or_default();
            }
            if url.is_empty() && source == "youtube" && track_id.len() == 11
                && track_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                url = format!("https://i.ytimg.com/vi/{track_id}/mqdefault.jpg");
            }
            return Some(PlayingCover { source, track_id, url });
        }
        let alice = self.alice.lock().unwrap();
        alice.playing().then(|| PlayingCover {
            source: "alice".into(),
            track_id: String::new(),
            url: alice.cover(),
        })
    }

    pub(crate) async fn player_cover(host: &Host, playing: &PlayingCover) -> Option<String> {
        let provider = host.music_provider(&playing.source)?;
        let response = provider.runtime.request(
            "music", json!({"op":"snapshot","args":null}), Duration::from_secs(3),
        ).await.ok()?;
        snapshot_cover(response.get("value").unwrap_or(&response), &playing.track_id)
    }

    pub fn paused_recently(&self) -> bool {
        self.phone.paused_recently() || self.local_paused_recently()
    }

    fn local_paused_recently(&self) -> bool {
        let local_recent = self.state.lock().unwrap().paused
            && self
                .paused_at
                .lock()
                .unwrap()
                .is_some_and(|at| at.elapsed() < LOCAL_RESUME_WINDOW);
        local_recent
            || self
                .alice
                .lock()
                .unwrap()
                .paused_since()
                .is_some_and(|at| at.elapsed() < Duration::from_secs(120))
    }

    /// Слушается ли команд плеер Алисы, а не плагин. Главный тот, кто играет,
    /// а когда на паузе оба — тот, кого остановили последним.
    pub(crate) fn use_alice(&self) -> bool {
        let own = self.state.lock().unwrap();
        let own_paused = *self.paused_at.lock().unwrap();
        let alice = self.alice.lock().unwrap();
        if own.playing || alice.playing() {
            return !own.playing;
        }
        let Some(alice_paused) = alice.paused_since() else { return false };
        // «Дальше» после предложенного плагином трека — ответ плагину.
        !own.active || (!own.proposal && own_paused.is_some_and(|at| alice_paused > at))
    }

    pub async fn alice_control(&self, op: &str, args: &Value) -> Result<(), String> {
        let cmd = self.alice.lock().unwrap().command(op, args)?;
        if cmd.is_empty() { return Ok(()); }
        tokio::task::spawn_blocking(move || crate::alice::text(&cmd, true)).await.map_err(|e| e.to_string())?
    }

    pub(crate) fn resolve_provider(&self, host: &Host, requested: Option<&str>) -> Result<MusicProvider, String> {
        let providers = host.music_providers();
        if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(exact) = providers
                .iter()
                .find(|p| p.id.eq_ignore_ascii_case(raw) || p.name.to_lowercase() == raw.to_lowercase())
            {
                return Ok(exact.clone());
            }
            if let Some(matched) = providers.iter().find(|p| matches_requested_source(p, raw)) {
                return Ok(matched.clone());
            }
            if let Some(id) = self.active_provider_id()
                && id.eq_ignore_ascii_case(raw) && self.state().active
                && let Some(receiver) = host.music_provider(&id).filter(|p| p.hidden)
            {
                return Ok(receiver);
            }
            if providers.is_empty() {
                return Err("Установите и включите музыкальный плагин на странице «Плагины».".into());
            }
            let avail: Vec<String> = providers
                .iter()
                .map(|p| format!("{} ({})", p.name, p.id))
                .collect();
            return Err(format!(
                "Музыкальный плагин «{raw}» не найден. Доступны: {}",
                avail.join(", ")
            ));
        }
        let active_id = self.active_provider_id();
        let is_active = { let st = self.state.lock().unwrap(); st.active || st.playing || st.loading };
        if let Some(id) = active_id
            && is_active
            && let Some(active) = host.music_provider(&id)
        {
            return Ok(active);
        }
        if providers.is_empty() {
            return Err("Установите и включите музыкальный плагин на странице «Плагины».".into());
        }
        let preferred = self.preferred.get().map(|f| f()).unwrap_or_default();
        Ok(default_provider(providers, &preferred))
    }

    /// Куда идёт новый запуск, если сервис не назвали: в основной источник из настроек.
    /// Чужой трек на паузе его не перебивает, очередь остаётся за тем, кто играет.
    fn resolve_start(&self, host: &Host, requested: Option<&str>, queue: bool) -> Result<MusicProvider, String> {
        if !queue
            && requested.is_none_or(|s| s.trim().is_empty())
            && let Some(id) = self.preferred.get().map(|f| f()).filter(|s| !s.is_empty())
            && let Some(main) = host.music_providers().into_iter().find(|p| p.id == id)
        {
            return Ok(main);
        }
        let provider = self.resolve_provider(host, requested)?;
        if !provider.hidden {
            return Ok(provider);
        }
        let sources = host.music_providers();
        if requested.is_some_and(|s| !s.trim().is_empty()) || sources.is_empty() {
            return Err("Приёмник звука не поддерживает поиск музыки.".into());
        }
        let preferred = self.preferred.get().map(|f| f()).unwrap_or_default();
        Ok(default_provider(sources, &preferred))
    }

    /// Play при пустом плеере. Обычный play с текстом остаётся совместимым со
    /// старыми плагинами, новые могут выбрать собственную подборку по autoplay.
    /// Кнопка панели: Алиса получает просьбу молча.
    pub async fn start_default(&self, host: &Host) -> Result<(), String> {
        self.start_default_as(host, false).await.map(|_| ())
    }

    /// aloud — просьба голосом: Алиса отвечает вслух, как на «Алиса, включи музыку».
    /// Ok(true) — просьба ушла Алисе, а заиграло ли, ещё неизвестно (см. wait_alice_start).
    pub async fn start_default_as(&self, host: &Host, aloud: bool) -> Result<bool, String> {
        let _guard = self.start_lock.try_lock().map_err(|_| "Музыка уже запускается")?;
        crate::multiroom::house::local_start("start", false).await?;
        // Между отрисовкой кнопки и нажатием состояние могло измениться.
        if self.local_playing() {
            return Ok(false);
        }
        let preferred = self.preferred.get().map(|f| f()).unwrap_or_default();
        // На паузе не основной источник: просят музыку, а не продолжение старого трека.
        let other_paused = self.active_provider_id().is_some_and(|id| id != preferred)
            && host.music_providers().iter().any(|p| p.id == preferred);
        if (self.state().paused && !other_paused) || self.use_alice() {
            // Основной источник продолжаем, даже если Алису остановили позже него.
            let main = self.active_provider_id().filter(|id| *id == preferred && self.state().paused);
            return self.transport_with_source(host, main.as_deref(), "resume", Value::Null).await.map(|_| false);
        }
        if preferred == "alice" {
            log::info!("музыка: прошу Алису включить музыку (silent={})", !aloud);
            tokio::task::spawn_blocking(move || crate::alice::text("включи музыку", !aloud))
                .await
                .map_err(|e| format!("Алиса недоступна: {e}"))??;
            return Ok(true);
        }
        let mut providers = host.music_providers();
        providers.sort_by_key(|provider| {
            if !preferred.is_empty() && provider.id == preferred {
                0
            } else {
                match provider.id.as_str() {
                    "yandex-music" => 1,
                    "youtube" => 2,
                    _ => 3,
                }
            }
        });
        let cancel = self.cancel.subscribe();
        let mut first_error = None;
        for provider in providers {
            let args = json!({"query":default_query(&provider.id),"autoplay":true});
            match self.call_resolved(host, provider, "play", args, true).await {
                Ok(_) => return Ok(false),
                Err(error) => {
                    // Stop отменяет весь запуск, в том числе переход к другому сервису.
                    if cancel.has_changed().unwrap_or(true) || self.state().active || self.playing() {
                        return Err(error);
                    }
                    first_error.get_or_insert(error);
                }
            }
        }
        Err(first_error.unwrap_or_else(|| "Откройте настройки и включите музыкальный плагин в разделе «Плагины».".into()))
    }

    pub async fn transport(&self, host: &Host, op: &str, args: Value) -> Result<(), String> {
        if let Some(result) = self.phone_command(op).await {
            return result.map(|_| ());
        }
        self.transport_with_source(host, None, op, args).await
    }

    pub(crate) async fn phone_command(&self, op: &str) -> Option<Result<&'static str, String>> {
        if self.phone.selected() {
            match op {
                "status" => return Some(Ok(if self.phone.playing() { "Играет по Bluetooth." } else { "Bluetooth на паузе." })),
                "like" | "dislike" | "dont_recommend" | "allow_recommend" | "repeat" | "seek" | "upcoming" | "shuffle" => return Some(Err("Эта команда недоступна по Bluetooth.".into())),
                _ => {}
            }
        }
        let busy = self.local_playing() || self.local_paused_recently() || self.state.lock().unwrap().paused;
        let result = self.phone.control(op, busy).await?;
        if result.is_ok() { self.cancel_voice_resume(); }
        Some(result)
    }

    pub async fn transport_with_source(
        &self,
        host: &Host,
        source: Option<&str>,
        op: &str,
        args: Value,
    ) -> Result<(), String> {
        if matches!(op, "dont_recommend" | "allow_recommend") {
            return self.recommendation(host, source, op, args).await.map(|_| ());
        }
        let removed_like = op == "like" && args["liked"] == false;
        if source.is_none()
            && self.use_alice()
            && matches!(op, "pause" | "resume" | "next" | "prev" | "stop" | "seek" | "related" | "like" | "dislike")
        {
            if matches!(op, "resume" | "next" | "prev" | "related") {
                self.phone.yield_to_local().await?;
            }
            if !matches!(op, "like" | "dislike") {
                self.bump_transport_seq();
            }
            if !removed_like { crate::led::transport_event(op); }
            self.alice_control(op, &args).await?;
            tokio::time::sleep(Duration::from_millis(300)).await;
            return Ok(());
        }
        let switch_active = matches!(
            op,
            "play" | "play_id" | "play_liked" | "play_playlist" | "play_album" | "account_wave" | "propose" | "resume_saved" | "queue_play"
        );
        let preferred_source = if source.is_none() && switch_active {
            self.preferred.get().map(|f| f()).filter(|s| !s.is_empty())
        } else {
            None
        };
        let target = self.resolve_provider(host, source.or(preferred_source.as_deref()))?;
        match self.call_resolved(host, target.clone(), op, args, switch_active).await {
            Err(ref err) if op == "dislike" && is_unsupported_op(err) => {
                self.call_resolved(host, target, "like", json!({"liked": false}), false)
                    .await
                    .map(|_| ())
            }
            Err(ref err) if op == "related" && is_unsupported_op(err) => {
                self.call_resolved(host, target.clone(), "radio", json!({"on": true}), false)
                    .await?;
                self.call_resolved(host, target, "next", Value::Null, false)
                    .await
                    .map(|_| ())
            }
            other => other.map(|_| ()),
        }
    }

    /// Ставит на паузу активный провайдер и музыку Алисы, сохраняя активный трек для продолжения.
    pub async fn pause_all(&self, host: &Host) {
        if self.phone.playing() {
            let _ = self.phone.control("pause", false).await;
        }
        self.pause_local(host).await;
    }

    #[cfg(any(unix, test))]
    pub(crate) async fn pause_for_phone(&self, host: &Host) {
        if self.phone.playing() && self.local_playing() {
            log::info!("Bluetooth: телефон начал воспроизведение, ставлю музыку колонки на паузу");
            self.pause_local(host).await;
        }
    }

    async fn pause_local(&self, host: &Host) {
        self.bump_transport_seq();
        let pause_alice = self.alice.lock().unwrap().playing();
        let active_target = self.active_provider_id().and_then(|id| host.music_provider(&id));
        self.cancel.send_modify(|n| *n = n.wrapping_add(1));
        let pause_plugins = async {
            if let Some(target) = active_target {
                let _ = self.call_resolved(host, target, "pause", Value::Null, false).await;
            } else {
                let providers = host.all_music_providers();
                futures_util::future::join_all(providers.into_iter().map(|p| async move {
                    let _ = p.runtime
                        .request("music", json!({"op": "pause", "args": Value::Null}), Duration::from_secs(3))
                        .await;
                }))
                .await;
            }
        };
        let _ = tokio::join!(pause_plugins, async {
            if pause_alice { let _ = self.alice_control("pause", &Value::Null).await; }
        });
    }

    pub async fn stop_all(&self, host: &Host) {
        if self.phone.playing() {
            let _ = self.phone.control("pause", false).await;
        }
        self.bump_transport_seq();
        let stop_alice = self.alice.lock().unwrap().active();
        let providers = host.all_music_providers();
        self.cancel.send_modify(|n| *n = n.wrapping_add(1));
        {
            let mut updates = self.updates.lock().unwrap();
            updates.begin_command();
            *self.active_provider.lock().unwrap() = None;
            self.set_remote(Remote::default());
        }
        let stop_plugins = futures_util::future::join_all(providers.into_iter().map(|p| async move {
            let _ = p.runtime
                .request("music", json!({"op": "stop", "args": Value::Null}), Duration::from_secs(3))
                .await;
        }));
        let _ = tokio::join!(stop_plugins, async {
            if stop_alice { let _ = self.alice_control("stop", &Value::Null).await; }
        });
    }

    pub async fn cancel_loading(&self, host: &Host) {
        let target = self.resolve_provider(host, None);
        self.cancel.send_modify(|n| *n = n.wrapping_add(1));
        let should_stop = {
            let s = self.state.lock().unwrap();
            !s.playing && !s.paused
        };
        if should_stop && let Ok(target) = target {
            let _ = self.call_resolved(host, target, "stop", Value::Null, false).await;
        }
    }

    pub async fn alice_started(&self, host: &Host) {
        let from_button = {
            let mut button = self.button.lock().unwrap();
            let from_button = button.at.is_some_and(|at| at.elapsed() < Duration::from_secs(4));
            if !from_button { button.youtube_pause = false; }
            from_button
        };
        if from_button {
            let playing = self.alice.lock().unwrap().playing();
            if playing { let _ = self.alice_control("pause", &Value::Null).await; }
        } else if self.state().playing {
            let _ = self.call(host, "pause", Value::Null).await;
        }
    }

    pub async fn pause_button(&self, host: &Host) {
        if self.phone.selected() { return; }
        let next = {
            let youtube = self.state.lock().unwrap();
            let alice = self.alice.lock().unwrap();
            let mut button = self.button.lock().unwrap();
            // одно нажатие приходит дважды: с кнопки и строкой «Toggle play/pause» из журнала Алисы (#63)
            if button.at.is_some_and(|at| at.elapsed() < Duration::from_millis(1000)) {
                return;
            }
            if youtube.playing {
                button.at = Some(Instant::now());
                button.youtube_pause = true;
                "pause"
            } else if youtube.paused && !alice.playing() && (button.youtube_pause || alice.paused_since().is_none()) {
                button.at = Some(Instant::now());
                button.youtube_pause = false;
                "resume"
            } else { return; }
        };
        let _ = self.call(host, next, Value::Null).await;
    }

    pub fn suppress_alice_button(&self) {
        self.button.lock().unwrap().at = Some(Instant::now());
    }

    pub async fn remote_toggle(&self, host: &Host) -> Result<&'static str, String> {
        if let Some(result) = self.phone_command("toggle").await {
            return result;
        }
        let op = {
            let st = self.state.lock().unwrap();
            let mut button = self.button.lock().unwrap();
            if st.playing {
                button.at = Some(Instant::now());
                button.youtube_pause = true;
                "pause"
            } else if st.paused {
                button.at = Some(Instant::now());
                button.youtube_pause = false;
                "resume"
            } else {
                return Ok("idle");
            }
        };
        self.call(host, op, Value::Null).await.map(|_| op)
    }

    fn init_history(&self, data_dir: &Path, providers: &[MusicProvider]) {
        let _ = self.data_dir.set(data_dir.to_path_buf());
        if !providers.is_empty() {
            let mut names = self.provider_names.lock().unwrap();
            for p in providers {
                if !p.name.trim().is_empty() {
                    names.insert(p.id.clone(), p.name.clone());
                }
            }
        }
        {
            let mut ledger = self.recent.lock().unwrap();
            if !ledger.loaded {
                ledger.entries = load_recent_entries(&data_dir.join(RECENT_HISTORY_FILE));
                ledger.loaded = true;
            }
        }
        self.load_exclusions(data_dir);
    }

    fn resolve_source_name(&self, provider_id: &str) -> String {
        if let Some(name) = self.provider_names.lock().unwrap().get(provider_id).cloned()
            && !name.trim().is_empty()
        {
            return name;
        }
        default_source_name(provider_id)
    }

    fn record_recent(&self, provider_id: &str, provider_name: Option<&str>, track: &Value) {
        let Some(clean_track) = normalize_history_track(track) else {
            return;
        };
        let id = track_id(&clean_track);
        let source_name = provider_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.resolve_source_name(provider_id));
        let history_path = self.data_dir.get().map(|dir| dir.join(RECENT_HISTORY_FILE));

        let bytes_to_save = {
            let mut ledger = self.recent.lock().unwrap();
            if !ledger.loaded {
                if let Some(ref path) = history_path {
                    ledger.entries = load_recent_entries(path);
                }
                ledger.loaded = true;
            }
            if let Some(first) = ledger.entries.first_mut()
                && first.source == provider_id
                && track_id(&first.track) == id
            {
                let enriched = merge_track_fields(&mut first.track, &clean_track, true);
                let name_changed = first.source_name != source_name && !source_name.is_empty();
                if !enriched && !name_changed {
                    return;
                }
                if name_changed {
                    first.source_name = source_name;
                }
            } else {
                let mut stored = clean_track;
                if let Some(prev) = ledger
                    .entries
                    .iter()
                    .find(|e| e.source == provider_id && track_id(&e.track) == id)
                {
                    merge_track_fields(&mut stored, &prev.track, false);
                }
                ledger
                    .entries
                    .retain(|e| !(e.source == provider_id && track_id(&e.track) == id));
                ledger.entries.insert(
                    0,
                    RecentEntry {
                        source: provider_id.to_owned(),
                        source_name,
                        track: stored,
                        updated_ms: jiff::Timestamp::now().as_millisecond(),
                    },
                );
                ledger.entries.truncate(RECENT_HISTORY_MAX);
            }
            history_path
                .as_ref()
                .and_then(|_| serde_json::to_vec(&ledger.entries).ok())
        };

        if let (Some(path), Some(bytes)) = (history_path, bytes_to_save) {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn_blocking(move || {
                    let _ = crate::settings::write_atomic(&path, &bytes, 0o600);
                });
            } else {
                let _ = crate::settings::write_atomic(&path, &bytes, 0o600);
            }
        }
    }

    /// Источник `from` молчит, а музыку держит другой. Пауза (`active` без `playing`) тоже покой:
    /// Spotify отвечает так и после «стоп», и по этому ответу ядро забывало о том, кто играет,
    /// и уже не могло его остановить.
    fn idle_report(&self, active: Option<&str>, from: &str, st: &Remote) -> bool {
        let cur = self.state.lock().unwrap();
        active.is_some_and(|id| id != from) && !st.playing && (cur.playing || (cur.active && !st.active))
    }

    pub fn event(&self, name: &str, data: Value) {
        self.event_from("youtube", name, data);
    }

    fn leave(&self, id: &str) {
        *self.left.lock().unwrap() = Some((id.to_owned(), Instant::now()));
    }

    /// Остановленный источник ещё секунду-другую докладывает «играю»: это не новый запуск, `None`.
    /// Докладывает и дальше — «стоп» его не остановил. Того, кто его сменил, он всё равно не вытеснит: `Some(false)`.
    fn may_displace(&self, id: &str, playing: bool) -> Option<bool> {
        let mut left = self.left.lock().unwrap();
        let Some((_, at)) = left.as_ref().filter(|(was, _)| was == id) else { return Some(true) };
        if playing && at.elapsed() < Duration::from_secs(5) {
            return None;
        }
        *left = None;
        Some(!playing)
    }

    /// Возвращает источник, который играл, пока `provider_id` не заиграл сам: его надо остановить.
    pub fn event_from(&self, provider_id: &str, name: &str, data: Value) -> Option<String> {
        self.apply_event(provider_id, name, data, None)
    }

    fn apply_event(&self, provider_id: &str, name: &str, data: Value, poll: Option<u64>) -> Option<String> {
        match name {
            "music.play" | "music.stream_changed" => {
                let mut updates = self.updates.lock().unwrap();
                if self.active_provider_id().as_deref().is_none_or(|id| id == provider_id) {
                    updates.revision += 1;
                    self.refresh_tx.send_replace(provider_id.to_owned());
                }
            }
            "music.state" => {
                let queue = panel::Queue::read(&data);
                if let Ok(st) = serde_json::from_value::<Remote>(data) {
                    let mut updates = self.updates.lock().unwrap();
                    if poll.is_some_and(|revision| updates.revision != revision) { return None; }
                    let may_displace = self.may_displace(provider_id, st.playing)?;
                    let mut active = self.active_provider.lock().unwrap();
                    if self.idle_report(active.as_deref(), provider_id, &st) {
                        return None;
                    }
                    let displaced = active.clone()
                        .filter(|id| may_displace && id != provider_id && st.playing && self.state.lock().unwrap().playing);
                    if let Some(id) = &displaced {
                        self.leave(id);
                    }
                    if st.active || st.playing || st.loading {
                        *active = Some(provider_id.to_owned());
                    } else if active.as_deref() == Some(provider_id) {
                        *active = None;
                    }
                    drop(active);
                    {
                        let mut vp = self.voice_pause.lock().unwrap();
                        if let Some(tok) = vp.as_ref()
                            && (tok.provider != provider_id
                                || (!st.active && !st.playing)
                                || st.playing
                                || (!tok.track_id.is_empty() && !track_id(&st.cur).is_empty() && track_id(&st.cur) != tok.track_id))
                        {
                            *vp = None;
                            self.transport_seq.fetch_add(1, Ordering::AcqRel);
                        }
                    }
                    if poll.is_none() {
                        updates.begin_command();
                    } else {
                        updates.revision += 1;
                    }
                    updates.queue(provider_id, queue, false);
                    let recent = st.playing.then(|| st.cur.clone());
                    self.set_remote(st);
                    drop(updates);
                    if let Some(track) = recent {
                        self.record_recent(provider_id, None, &track);
                    }
                    return displaced;
                }
            }
            "exit" => {
                let mut updates = self.updates.lock().unwrap();
                let mut active = self.active_provider.lock().unwrap();
                if active.as_deref().is_none_or(|id| id == provider_id) {
                    *active = None;
                    drop(active);
                    updates.begin_command();
                    self.bump_transport_seq();
                    self.cancel.send_modify(|n| *n = n.wrapping_add(1));
                    self.set_remote(Remote::default());
                }
            }
            _ => {}
        }
        None
    }

    pub async fn call_provider(
        &self,
        host: &Host,
        provider_id: &str,
        op: &str,
        args: Value,
    ) -> Result<Value, String> {
        let target = host.music_provider(provider_id).ok_or_else(|| {
            format!("Установите и включите плагин «{provider_id}» на странице «Плагины».")
        })?;
        let switch_active = matches!(
            op,
            "play" | "play_id" | "play_liked" | "play_playlist" | "play_album" | "account_wave" | "propose" | "resume_saved" | "queue_play"
        );
        self.call_resolved(host, target, op, args, switch_active).await
    }

    pub async fn call(&self, host: &Host, op: &str, args: Value) -> Result<Value, String> {
        let target = self.resolve_provider(host, None)?;
        let switch_active = matches!(
            op,
            "play" | "play_id" | "play_liked" | "play_playlist" | "play_album" | "account_wave" | "propose" | "resume_saved" | "queue_play"
        );
        self.call_resolved(host, target, op, args, switch_active).await
    }

    async fn call_resolved(
        &self,
        host: &Host,
        target: MusicProvider,
        op: &str,
        args: Value,
        switch_active: bool,
    ) -> Result<Value, String> {
        let mutates_transport = matches!(
            op,
            "play" | "play_id" | "play_liked" | "play_playlist" | "play_album" | "account_wave" | "propose"
                | "resume_saved" | "queue_play" | "pause" | "resume" | "stop" | "next" | "prev" | "related"
        );
        self.call_resolved_inner(host, target, op, args, switch_active, mutates_transport).await
    }

    async fn call_resolved_inner(
        &self,
        host: &Host,
        target: MusicProvider,
        op: &str,
        args: Value,
        switch_active: bool,
        bump_seq: bool,
    ) -> Result<Value, String> {
        // Проверяем выбранный сервис. Если убрать его из списка до выбора,
        // команда «пауза» может достаться другому плееру.
        check_prompt_access(Some(&target.id))?;
        if switch_active && PROMPT_ACCESS.try_with(|_| ()).is_ok() {
            check_prompt_access(self.active_provider_id().as_deref())?;
        }
        if bump_seq {
            self.bump_transport_seq();
        }
        if switch_active || matches!(op, "resume" | "next" | "prev" | "related" | "queue_play") {
            self.left.lock().unwrap().take_if(|(id, _)| *id == target.id);
        }
        if op == "resume" {
            // «Алиса, продолжи» / «играй» / кнопка: её плеер может продолжить и свой трек —
            // его старт в ближайшие секунды побочный, гасим его, а не нашу музыку (#63)
            let mut button = self.button.lock().unwrap();
            if button.at.is_none_or(|at| at.elapsed() >= Duration::from_millis(1000)) {
                button.at = Some(Instant::now());
            }
        }
        let enqueue = op == "enqueue" || (switch_active && args["queue"] == true);
        if enqueue && (self.alice.lock().unwrap().playing()
            || (self.active_provider_id().is_some_and(|id| id != target.id)
                && self.state.lock().unwrap().active))
        {
            return Err("Для добавления в очередь выберите сервис, который сейчас играет".into());
        }
        let switch_active = switch_active && !enqueue;
        crate::multiroom::house::local_start(op, args["queue"] == true || op == "play" && !switch_active).await?;
        if !enqueue && ((switch_active && op != "propose") || matches!(op, "resume" | "next" | "prev")
            || (op == "related" && args["play"] == true)) {
            self.phone.yield_to_local().await?;
        }
        self.init_history(&host.data_dir, std::slice::from_ref(&target));
        if op == "stop" {
            self.cancel.send_modify(|n| *n = n.wrapping_add(1));
        }
        if switch_active {
            if self.alice.lock().unwrap().playing() {
                let _ = self.alice_control("pause", &Value::Null).await;
            }
            let prev_id = self.active_provider_id();
            if let Some(prev_id) = prev_id
                && prev_id != target.id
            {
                check_prompt_access(Some(&prev_id))?;
                if let Some(prev) = host.music_provider(&prev_id) {
                    self.leave(&prev_id);
                    let _ = tokio::time::timeout(
                        Duration::from_secs(3),
                        prev.runtime.request(
                            "music",
                            json!({"op": "stop", "args": Value::Null}),
                            Duration::from_secs(3),
                        ),
                    )
                    .await;
                }
                let mut updates = self.updates.lock().unwrap();
                updates.begin_command();
                *self.active_provider.lock().unwrap() = Some(target.id.clone());
                self.set_remote(Remote::default());
            }
        }
        let swipe = matches!(op, "next" | "prev" | "related" | "queue_play");
        let removed_like = op == "like" && args["liked"] == false;
        if swipe { crate::led::transport_event(op); }
        let mut cancel = self.cancel.subscribe();
        let (timeout, cancellable) = call_timeout_secs(op);
        check_prompt_access(Some(&target.id))?;
        let queue_edit = enqueue || matches!(op, "queue_play" | "queue_move" | "unqueue" | "shuffle");
        let writing = bump_seq || switch_active || queue_edit || matches!(op, "seek" | "resume" | "repeat" | "respond" | "dislike");
        let ticket = {
            let mut updates = self.updates.lock().unwrap();
            if writing { updates.begin_command() } else { updates.revision }
        };
        let request = target.runtime.request(
            "music",
            json!({"op": op, "args": args}),
            Duration::from_secs(timeout),
        );
        let out = tokio::select! {
            biased;
            _ = cancel.changed(), if cancellable => return Err("операция отменена".into()),
            result = request => result?,
        };
        let err = out
            .get("error")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
            .map(str::to_owned);
        let state = parse_music_response_state(&out)?;
        let require_start_ack = switch_active
            && !enqueue
            && matches!(
                op,
                "play" | "play_id" | "play_liked" | "play_playlist" | "play_album" | "account_wave" | "queue_play"
            );
        let confirmed = confirms_playback(&out, state.as_ref());
        let mut queue = panel::Queue::read(&out["state"]);
        if op == "snapshot" { queue.merge(panel::Queue::read(&out["value"])); }
        {
            let mut updates = self.updates.lock().unwrap();
            // Медленный snapshot/state не должен отменять команду, push или смену потока.
            let fresh = if writing { updates.command == ticket } else { updates.revision == ticket };
            if fresh {
                updates.revision += 1;
                self.apply_reply(&target.id, op, switch_active, state, &out, !require_start_ack || confirmed);
            }
            if self.active_provider_id().as_ref() == Some(&target.id) && err.is_none() {
                if updates.queue(&target.id, if fresh { queue } else { panel::Queue::default() }, queue_edit) {
                    self.panel_changed();
                }
                if op == "seek" && fresh {
                    updates.seek += 1;
                    self.panel_changed();
                }
                if writing && (!fresh || out["state"].is_null()) {
                    self.refresh_tx.send_replace(target.id.clone());
                }
            }
        }
        if let Some(err) = err {
            return Err(err);
        }
        if require_start_ack && !confirmed {
            return Err(unconfirmed_start_error(&out));
        }
        if !swipe && !removed_like { crate::led::transport_event(op); }
        let val = out.get("value").cloned().unwrap_or(Value::Null);
        let should_record = switch_active
            || matches!(op, "next" | "related" | "prev");
        if should_record {
            let state_track = out.get("state").and_then(|s| s.get("cur"));
            let val_track = val.get("track").unwrap_or(&val);
            let started_id = state_track
                .map(track_id)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| track_id(val_track));
            if let Some(st_tr) = state_track
                && !track_id(st_tr).is_empty()
                && !track_title(st_tr).is_empty()
            {
                self.record_recent(&target.id, Some(&target.name), st_tr);
            } else {
                self.record_recent(&target.id, Some(&target.name), val_track);
            }
            if switch_active && !enqueue && matches!(op, "play" | "play_id" | "play_album" | "play_playlist" | "play_liked" | "queue_play") {
                self.exclusions.lock().unwrap().note_play(&target.id, op, &args, started_id);
            }
        }
        Ok(val)
    }

    // Вызывается под updates после проверки порядка ответов. Старые плагины
    // могут подтвердить команду без state — сохраняем их прежнюю семантику.
    fn apply_reply(&self, id: &str, op: &str, start: bool, state: Option<Remote>, out: &Value, acknowledged: bool) {
        if let Some(st) = state {
            let mut active = self.active_provider.lock().unwrap();
            if self.idle_report(active.as_deref(), id, &st) { return; }
            if st.active || st.playing || st.loading {
                *active = Some(id.to_owned());
            } else if active.as_deref() == Some(id) {
                *active = None;
            }
            drop(active);
            self.set_remote(st);
            return;
        }
        if out["error"].as_str().is_some_and(|s| !s.is_empty()) { return; }
        let current = self.active_provider_id();
        if (op == "stop" && current.as_deref().is_none_or(|active| active == id))
            || (!acknowledged && current.as_deref() == Some(id))
        {
            *self.active_provider.lock().unwrap() = None;
            self.set_remote(Remote::default());
        } else if matches!(op, "pause" | "resume") && current.as_deref() == Some(id) {
            let mut st = self.state();
            if st.playing && op == "pause" {
                st.pos = self.playing_progress().map_or(st.pos, |p| p.pos);
            }
            st.playing = op == "resume";
            st.paused = op == "pause";
            st.loading = false;
            st.active = true;
            self.set_remote(st);
        } else if start && acknowledged && matches!(op,
            "play" | "play_id" | "play_liked" | "play_playlist" | "play_album" | "resume_saved" | "queue_play"
        ) {
            let val = out.get("value").unwrap_or(out);
            let track = val.get("track").unwrap_or(val);
            *self.active_provider.lock().unwrap() = Some(id.to_owned());
            self.set_remote(Remote {
                playing: true, active: true, cur: track.clone(),
                status: format!("Играет «{}»", title(track)),
                ..Default::default()
            });
        }
    }

    /// Плагин выполнил быструю команду сам (или его включили с телефона и он сообщил в ответе).
    /// Если он играет — поступаем как после своего play: прежний источник останавливаем, Алису
    /// ставим на паузу и следим за плагином, чтобы работали карточка, «пауза» и приглушение.
    pub async fn adopt_from_command(&self, host: &Host, provider_id: &str, state: Option<Value>) {
        let Some(target) = host.music_provider(provider_id) else { return };
        self.bump_transport_seq();
        self.init_history(&host.data_dir, std::slice::from_ref(&target));
        let ticket = self.updates.lock().unwrap().begin_command();
        let st = match state {
            Some(v) => serde_json::from_value::<Remote>(v).ok(),
            None => {
                let out = tokio::time::timeout(
                    Duration::from_secs(3),
                    target.runtime.request("music", json!({"op": "state", "args": Value::Null}), Duration::from_secs(3)),
                )
                .await
                .ok()
                .and_then(Result::ok);
                out.and_then(|out| {
                    let v = out.get("state").filter(|v| !v.is_null()).unwrap_or(&out).clone();
                    serde_json::from_value::<Remote>(v).ok()
                })
            }
        };
        let Some(st) = st.filter(|st| st.active || st.playing) else { return };
        if st.playing {
            let _ = self.phone.yield_to_local().await;
        }
        let prev = self.active_provider_id();
        if let Some(prev) = prev.filter(|p| p != provider_id)
            && let Some(old) = host.music_provider(&prev)
        {
            self.leave(&prev);
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                old.runtime.request("music", json!({"op": "stop", "args": Value::Null}), Duration::from_secs(3)),
            )
            .await;
        }
        if st.playing && self.alice.lock().unwrap().playing() {
            let _ = self.alice_control("pause", &Value::Null).await;
        }
        let track = st.cur.clone();
        {
            let mut updates = self.updates.lock().unwrap();
            if updates.command != ticket { return; }
            updates.revision += 1;
            *self.active_provider.lock().unwrap() = Some(provider_id.to_owned());
            self.set_remote(st);
        }
        self.record_recent(&target.id, Some(&target.name), &track);
        log::info!("музыка: источник «{provider_id}» включил музыку сам — слежу за ним");
    }

    async fn sync_provider_state(&self, target: &MusicProvider) -> Result<(), String> {
        let revision = {
            let updates = self.updates.lock().unwrap();
            if self.active_provider_id().is_some_and(|id| id != target.id) { return Ok(()); }
            updates.revision
        };
        let mut out = target.runtime.request(
            "music", json!({"op":"state","args":null}), Duration::from_secs(3),
        ).await?;
        if let Some(err) = out["error"].as_str().filter(|s| !s.is_empty()) {
            return Err(err.to_owned());
        }
        let state = if out["state"].is_object() { out["state"].take() } else { out };
        if !state["playing"].is_boolean() && !state["active"].is_boolean() {
            return Ok(());
        }
        let was_playing = self.plugin_playing();
        self.apply_event(&target.id, "music.state", state, Some(revision));
        if !was_playing && self.plugin_playing() && self.alice_playing() {
            let _ = self.alice_control("pause", &Value::Null).await;
        }
        Ok(())
    }

    // Один читатель на ядро. Смена потока будит его вне очереди, даже если
    // playing остался true. Медленный RPC не задерживает приглушение музыки.
    async fn state_loop(&self, host: &Host) {
        let mut refresh = self.refresh_tx.subscribe();
        let mut active = self.active_tx.subscribe();
        let mut playing = self.playing_tx.subscribe();
        let mut unsupported = HashSet::new();
        let mut pending = None;
        loop {
            let is_active = *active.borrow_and_update();
            let running = *playing.borrow_and_update() || is_active;
            let hint = if pending.is_some() {
                pending.take()
            } else {
                tokio::select! {
                    _ = refresh.changed() => Some(refresh.borrow_and_update().clone()),
                    _ = active.changed() => None,
                    _ = playing.changed() => None,
                    _ = tokio::time::sleep(Duration::from_secs(1)), if running => None,
                }
            };
            let Some(id) = hint.clone().or_else(|| self.active_provider_id()) else { continue };
            if unsupported.contains(&id) { continue; }
            let Some(provider) = host.music_provider(&id) else { continue };
            if provider.pushes_state && hint.is_none() { continue; }
            self.remember_provider(&id, &provider.name);
            tokio::select! {
                // Не ждём таймаута старого опроса. Срочные запросы уже не прерываем:
                // сколько бы пакетов ни пришло, в ожидании останется один сигнал.
                _ = refresh.changed(), if hint.is_none() => {
                    pending = Some(refresh.borrow_and_update().clone());
                }
                result = self.sync_provider_state(&provider) => {
                    if result.is_err_and(|e| is_unsupported_op(&e)) {
                        unsupported.insert(id);
                    }
                }
            }
        }
    }

    pub async fn snapshot(&self, host: &Host) -> Value {
        let providers = host.music_providers();
        self.init_history(&host.data_dir, &providers);
        let mut sources: Vec<Value> = providers
            .iter()
            .map(|p| json!({"id": p.id, "name": p.name}))
            .collect();
        let selected = self.resolve_provider(host, None).ok();
        let selected_id = selected.as_ref().map(|p| p.id.clone());

        let selected_fut = async {
            match &selected {
                Some(target) => match self
                    .call_resolved(host, target.clone(), "snapshot", Value::Null, false)
                    .await
                {
                    Ok(mut v) => {
                        if let Some(obj) = v.as_object_mut() {
                            if obj
                                .get("source")
                                .and_then(Value::as_str)
                                .is_none_or(str::is_empty)
                            {
                                obj.insert("source".into(), json!(target.id));
                            }
                            if obj
                                .get("source_name")
                                .and_then(Value::as_str)
                                .is_none_or(str::is_empty)
                            {
                                obj.insert("source_name".into(), json!(target.name));
                            }
                        }
                        v
                    }
                    Err(_) => {
                        let s = self.state();
                        json!({
                            "source": target.id,
                            "source_name": target.name,
                            "playing": s.playing,
                            "paused": s.paused,
                            "repeat": s.repeat,
                            "track": s.cur,
                            "pos": s.pos,
                            "status": s.status,
                        })
                    }
                },
                None => {
                    let s = self.state();
                    json!({"source":"youtube", "playing":s.playing,"paused":s.paused,"repeat":s.repeat,"track":s.cur,"pos":s.pos})
                }
            }
        };

        let others_fut = futures_util::future::join_all(
            providers
                .iter()
                .filter(|p| selected_id.as_deref() != Some(p.id.as_str()))
                .map(|p| async move {
                    let res = tokio::time::timeout(
                        Duration::from_secs(2),
                        p.runtime.request(
                            "music",
                            json!({"op": "snapshot", "args": Value::Null}),
                            Duration::from_secs(2),
                        ),
                    )
                    .await;
                    let out = res.ok().and_then(Result::ok).unwrap_or_default();
                    let items = extract_snapshot_history(&out);
                    let likes = snapshot_likes(out.get("value").unwrap_or(&out));
                    ((p.id.clone(), p.name.clone(), items), likes)
                }),
        );

        let (mut music, other_histories) = tokio::join!(selected_fut, others_fut);

        let mut provider_histories = Vec::with_capacity(providers.len());
        if let Some(target) = &selected {
            let selected_items = music
                .get("history")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            provider_histories.push((target.id.clone(), target.name.clone(), selected_items));
        }
        for entry in &mut sources {
            if let Some((_, likes)) = other_histories.iter().find(|((id, _, _), _)| entry["id"] == id.as_str()) {
                entry["likes"] = likes.clone();
            } else {
                entry["likes"] = snapshot_likes(&music);
            }
        }
        provider_histories.extend(other_histories.into_iter().map(|(history, _)| history));

        let installed_ids: HashSet<&str> = providers.iter().map(|p| p.id.as_str()).collect();
        let ledger_entries: Vec<RecentEntry> = {
            let ledger = self.recent.lock().unwrap();
            ledger
                .entries
                .iter()
                .filter(|e| installed_ids.is_empty() || installed_ids.contains(e.source.as_str()))
                .cloned()
                .collect()
        };
        let merged_history = merge_histories(&ledger_entries, &provider_histories, UNIFIED_HISTORY_MAX);

        let preferred = self.preferred.get().map(|f| f()).unwrap_or_default();
        let live = live_stream(&music);
        if let Some(obj) = music.as_object_mut() {
            obj.insert("live".into(), json!(live));
            obj.insert("history".into(), Value::Array(merged_history.clone()));
            obj.insert("sources".into(), Value::Array(sources.clone()));
            obj.insert("preferred".into(), Value::String(preferred.clone()));
        }
        if self.use_alice() {
            let mut alice = self.alice.lock().unwrap().snapshot();
            alice["history"] = Value::Array(merged_history);
            alice["sources"] = Value::Array(sources);
            alice["preferred"] = Value::String(preferred);
            music = alice;
        }
        self.add_exclusions(&mut music);
        music
    }

    pub async fn play(&self, host: &Host, query: &str, queue: bool) -> String {
        self.play_with_options(host, query, MusicPlayOpts::default(), queue).await
    }

    pub async fn play_with_source(
        &self,
        host: &Host,
        query: &str,
        source: Option<&str>,
        queue: bool,
    ) -> String {
        self.play_with_options(
            host,
            query,
            MusicPlayOpts {
                source,
                ..Default::default()
            },
            queue,
        )
        .await
    }

    pub async fn play_youtube_shorts(&self, host: &Host, query: &str, queue: bool) -> String {
        if query.contains("/shorts/")
            && parse_alarm_stream_url(query).is_ok_and(|target| target.provider_id == "youtube")
        {
            return self.play_with_source(host, query, Some("youtube"), queue).await;
        }
        let results = match self
            .call_provider(host, "youtube", "search", json!({"query": query, "type": "shorts"}))
            .await
        {
            Ok(results) => results,
            Err(err) => return format!("Не получилось найти YouTube Shorts: {err}"),
        };
        let shorts = youtube_short_selection(&results);
        let Some(first) = shorts.first() else {
            return "По этому запросу не нашёл YouTube Shorts.".into();
        };
        let (op, args) = if queue {
            ("enqueue", json!({"id": first["ID"], "title": first["Title"], "author": first["Author"]}))
        } else {
            ("play_id", json!({"shorts": shorts, "query": query, "continuation": results["continuation"]}))
        };
        match self.call_provider(host, "youtube", op, args).await {
            Ok(track) if queue => format!("В очереди: {}.", title(&track)),
            Ok(track) => format!("Включил с YouTube: {}.", title(&track)),
            Err(err) if !queue && err == "Неверный ID видео YouTube" => {
                "Обновите YouTube-плагин для запуска подборок Shorts.".into()
            }
            Err(err) => format!("Не получилось: {err}"),
        }
    }

    pub async fn play_with_options(
        &self,
        host: &Host,
        query: &str,
        opts: MusicPlayOpts<'_>,
        queue: bool,
    ) -> String {
        let providers = host.music_providers();
        let inferred_source = if opts.source.is_none() {
            match_source_hint(&providers, query)
        } else {
            None
        };
        let (query, requested_shuffle) = split_shuffle_suffix(query);
        let wave = wave_query(query);
        let effective_source = opts.source.or(inferred_source.as_deref())
            .or_else(|| (wave && providers.iter().any(|p| p.id == "yandex-music")).then_some("yandex-music"));
        let effective_opts = MusicPlayOpts {
            source: effective_source,
            account: opts.account,
            speaker: opts.speaker,
        };
        let stripped = strip_source_phrases(query, &providers);
        let intent = if stripped.trim().is_empty() {
            parse_query_intent(query)
        } else {
            parse_query_intent(&stripped).or_else(|| parse_query_intent(query))
        };
        if let Some(intent) = intent {
            return match intent {
                PlayIntent::Liked { shuffle } => {
                    self.play_liked_with_options(host, effective_opts, shuffle || requested_shuffle, queue)
                        .await
                }
                PlayIntent::Playlist { query, shuffle } => {
                    self.play_playlist_with_options(host, effective_opts, &query, shuffle || requested_shuffle, queue)
                        .await
                }
            };
        }
        let provider = match self.resolve_start(host, effective_source, queue) {
            Ok(p) => p,
            Err(e) => return format!("Не получилось: {e}"),
        };
        let autoplay = !queue && (plain_music_query(query)
            || (requested_shuffle && plain_music_query(&clean_play_tokens(&stripped).0))
            || (wave && provider.id == "youtube"));
        let query = if autoplay { default_query(&provider.id) } else { query };
        let propose = recommendation(query);
        let mut used_propose = propose && !queue;
        let op = if queue {
            "enqueue"
        } else if used_propose {
            "propose"
        } else {
            "play"
        };
        let mut args = json!({"query": query});
        if requested_shuffle && !queue {
            args["shuffle"] = true.into();
        }
        if autoplay {
            args["autoplay"] = true.into();
        }
        attach_target_args(&mut args, &effective_opts);
        let result = self
            .call_resolved(host, provider.clone(), op, args.clone(), !queue)
            .await;
        let result = match result {
            Err(ref err) if used_propose && provider.id != "youtube" && is_unsupported_op(err) => {
                used_propose = false;
                self.call_resolved(host, provider.clone(), "play", args, true)
                    .await
            }
            other => other,
        };
        match result {
            Ok(v) if queue => format!("В очереди: {}.", title(&v)),
            Ok(Value::String(s)) if used_propose => format!(
                "{s} Ролик ещё не включён. Дождись ответа человека и передай его в music_control."
            ),
            Ok(v) => {
                let label = provider_label_for_reply(&provider, &v);
                if v["wave"] == true || query.to_lowercase().contains("моя волна") || query.to_lowercase().contains("мою волну") {
                    format!("Включил Мою волну {label}: {}.", title(&v))
                } else {
                    format!("Включил {label}: {}.", title(&v))
                }
            }
            Err(e) => format!("Не получилось: {e}"),
        }
    }

    pub async fn play_liked(&self, host: &Host, shuffle: bool, queue: bool) -> String {
        self.play_liked_with_options(host, MusicPlayOpts::default(), shuffle, queue).await
    }

    pub async fn play_liked_with_source(
        &self,
        host: &Host,
        source: Option<&str>,
        shuffle: bool,
        queue: bool,
    ) -> String {
        self.play_liked_with_options(
            host,
            MusicPlayOpts {
                source,
                ..Default::default()
            },
            shuffle,
            queue,
        )
        .await
    }

    pub async fn play_liked_with_options(
        &self,
        host: &Host,
        opts: MusicPlayOpts<'_>,
        shuffle: bool,
        queue: bool,
    ) -> String {
        let provider = match self.resolve_start(host, opts.source, queue) {
            Ok(p) => p,
            Err(e) => return format!("Не получилось: {e}"),
        };
        let mut args = json!({"shuffle": shuffle, "queue": queue});
        attach_target_args(&mut args, &opts);
        match self
            .call_resolved(host, provider.clone(), "play_liked", args, !queue)
            .await
        {
            Ok(v) => {
                let track = v.get("track").unwrap_or(&v);
                if queue {
                    format!("Добавил понравившиеся в очередь: {}.", title(track))
                } else {
                    format!(
                        "Включил понравившиеся {}: {}.",
                        provider_label_for_reply(&provider, &v),
                        title(track)
                    )
                }
            }
            Err(e) => format!("Не получилось: {e}"),
        }
    }

    pub async fn play_playlist(
        &self,
        host: &Host,
        query: &str,
        shuffle: bool,
        queue: bool,
    ) -> String {
        self.play_playlist_with_options(host, MusicPlayOpts::default(), query, shuffle, queue)
            .await
    }

    pub async fn play_playlist_with_source(
        &self,
        host: &Host,
        source: Option<&str>,
        query: &str,
        shuffle: bool,
        queue: bool,
    ) -> String {
        self.play_playlist_with_options(
            host,
            MusicPlayOpts {
                source,
                ..Default::default()
            },
            query,
            shuffle,
            queue,
        )
        .await
    }

    pub async fn play_playlist_with_options(
        &self,
        host: &Host,
        opts: MusicPlayOpts<'_>,
        query: &str,
        shuffle: bool,
        queue: bool,
    ) -> String {
        let provider = match self.resolve_start(host, opts.source, queue) {
            Ok(p) => p,
            Err(e) => return format!("Не получилось: {e}"),
        };
        let mut args = json!({"query": query, "shuffle": shuffle, "queue": queue});
        attach_target_args(&mut args, &opts);
        match self
            .call_resolved(host, provider.clone(), "play_playlist", args, !queue)
            .await
        {
            Ok(v) => {
                let track = v.get("track").unwrap_or(&v);
                let pl = v
                    .get("playlist")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let acc = v
                    .get("account_name")
                    .or_else(|| v.get("account"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if queue {
                    if pl.is_empty() {
                        format!("Добавил плейлист в очередь: {}.", title(track))
                    } else {
                        format!("Добавил плейлист «{pl}» в очередь: {}.", title(track))
                    }
                } else if pl.is_empty() {
                    format!(
                        "Включил плейлист {}: {}.",
                        provider_label_for_reply(&provider, &v),
                        title(track)
                    )
                } else if let Some(name) = acc {
                    format!("Включил плейлист «{pl}» ({name}): {}.", title(track))
                } else {
                    format!("Включил плейлист «{pl}»: {}.", title(track))
                }
            }
            Err(e) => format!("Не получилось: {e}"),
        }
    }

    pub async fn play_intent(&self, host: &Host, text: &str) -> Option<String> {
        let providers = host.music_providers();
        if providers.is_empty() {
            return None;
        }
        let source = match_source_hint(&providers, text);
        let stripped_src = strip_source_phrases(text, &providers);
        let intent = parse_play_intent(&stripped_src)?;
        Some(match intent {
            PlayIntent::Liked { shuffle } => {
                self.play_liked_with_source(host, source.as_deref(), shuffle, false)
                    .await
            }
            PlayIntent::Playlist { query, shuffle } => {
                self.play_playlist_with_source(host, source.as_deref(), &query, shuffle, false)
                    .await
            }
        })
    }

    pub async fn control(&self, host: &Host, text: &str) -> Option<String> {
        if deferred_stop(text) {
            return Some(DEFERRED_STOP_REPLY.into());
        }
        let command = command(text);
        let normalized = fastcmd::norm_text(text);
        let phone_only = [" по блютуз", " по блютусу", " по блютузу", " по bluetooth", " на телефоне", " с телефона"]
            .into_iter().find_map(|s| normalized.strip_suffix(s));
        if let Some((op, _, _)) = phone_only.and_then(self::command) {
            return Some(match self.phone_command(op).await {
                Some(Ok(s)) => s.into(),
                Some(Err(e)) => e,
                None => "Нет активного плеера телефона по Bluetooth.".into(),
            });
        }
        if let Some((op, args, _)) = &command
            && match_source_hint(&host.music_providers(), text).is_none()
            && !(matches!(*op, "dont_recommend" | "allow_recommend")
                && args.get("name").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()))
            && let Some(result) = self.phone_command(op).await {
            return Some(result.map(str::to_owned).unwrap_or_else(|e| e));
        }
        if let Some((op @ ("dont_recommend" | "allow_recommend"), args, _)) = command {
            let source_hint = match_source_hint(&host.music_providers(), text);
            let res = self.recommendation(host, source_hint.as_deref(), op, args).await;
            return Some(res.unwrap_or_else(|e| e));
        }
        if self.use_alice() && let Some((op, args, answer)) = &command {
            if *op == "status" { return Some(self.alice.lock().unwrap().description()); }
            if *op == "upcoming" { return Some("Очередь Алисы мне не видна.".into()); }
            if *op == "shuffle" { return Some("Я не управляю порядком треков Алисы.".into()); }
            return Some(match self.alice_control(op, args).await {
                Ok(()) if *op == "related" => "Переключаю трек.".into(),
                Ok(()) => (*answer).into(),
                Err(e) => format!("Не получилось: {e}"),
            });
        }
        if self.state().proposal && !matches!(&command, Some(("shuffle", _, _))) {
            match self.call(host, "respond", json!({"text":text})).await {
                Ok(v) if v["ok"].as_bool() == Some(true) => {
                    return Some(v["answer"].as_str().unwrap_or("").into());
                }
                Err(e) => return Some(format!("Не получилось: {e}")),
                _ => {}
            }
        }
        let (op, args, answer) = command?;
        if !self.state().active {
            return (op == "shuffle").then(|| "Сейчас нет активной очереди.".into());
        }
        if op == "status" {
            return Some(now_playing(&self.state()));
        }
        if op == "upcoming" {
            return Some(self.upcoming(host).await);
        }
        Some(match self.call(host, op, args).await {
            Err(ref e) if op == "dislike" && is_unsupported_op(e) => {
                match self.call(host, "like", json!({"liked": false})).await {
                    Ok(_) => "Убрал лайк.".into(),
                    Err(err) => format!("Не получилось: {err}"),
                }
            }
            Err(e) if op == "shuffle" && is_unsupported_op(&e) =>
                "Этот источник не умеет перемешивать текущую очередь.".into(),
            Err(e) => format!("Не получилось: {e}"),
            Ok(v) if op == "related" => format_related_reply(v, false, answer),
            Ok(_) => answer.into(),
        })
    }
}

/// Приводит ответ провайдера на `op = "related"` / `"next"` к формату `Включил «...».`,
/// чтобы `played_music_title` и автозакрытие диалога срабатывали для любого плагина.
pub fn format_related_reply(value: Value, is_proposal: bool, fallback: &str) -> String {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if !is_proposal
                && !trimmed.is_empty()
                && !trimmed.contains('?')
                && !trimmed.starts_with("Включил")
                && !trimmed.starts_with("Не ")
                && !trimmed.starts_with("Остановлено")
                && !trimmed.starts_with("Нашёл")
            {
                format!("Включил «{trimmed}».")
            } else {
                s
            }
        }
        Value::Object(_) if !is_proposal => format!("Включил «{}».", title(&value)),
        _ => fallback.into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayIntent {
    Liked { shuffle: bool },
    Playlist { query: String, shuffle: bool },
}

const PLAY_VERBS: &[&str] = &[
    "включи ",
    "поставь ",
    "запусти ",
    "давай ",
    "найди ",
    "сыграй ",
    "проиграй ",
    "воспроизведи ",
];

const SHUFFLE_PHRASES: &[&str] = &[
    "с перемешиванием",
    "с перемешиваньем",
    "в случайном порядке",
    "случайном порядке",
    "вперемешку",
    "перемешай",
    "перемешать",
    "шафл",
    "рандомно",
    "рандом",
];

pub(crate) fn requests_playback_shuffle(text: &str) -> bool {
    if split_shuffle_suffix(text).1 {
        return true;
    }
    let normalized = format!(" {} ", fastcmd::norm_text(text));
    normalized.contains(" с перемешиванием ") || normalized.contains(" с перемешиваньем ")
        || matches!(parse_play_intent_any_source(text),
            Some(PlayIntent::Liked { shuffle: true } | PlayIntent::Playlist { shuffle: true, .. }))
}

// Сохраняем регистр названия и ссылки, убирая только отдельный модификатор из запроса.
pub(crate) fn split_shuffle_suffix(query: &str) -> (&str, bool) {
    let original = query;
    let query = query.trim().trim_end_matches([',', '.', '!', '?']).trim_end();
    let lower = query.to_lowercase();
    for phrase in SHUFFLE_PHRASES {
        if let Some(prefix) = lower.strip_suffix(phrase)
            && prefix.ends_with(|c: char| c.is_whitespace() || c == ',')
            && let Some(prefix) = query.get(..query.len() - phrase.len())
        {
            return (prefix.trim_end_matches(|c: char| c.is_whitespace() || c == ','), true);
        }
    }
    (original, false)
}

const YOUTUBE_PHRASES: &[&str] = &[
    "youtube music",
    "ютуб музыку",
    "ютуб музыка",
    "ютуб музыке",
    "на youtube",
    "в youtube",
    "с youtube",
    "из youtube",
    "по youtube",
    "youtube",
    "на ютубе",
    "в ютубе",
    "с ютуба",
    "из ютуба",
    "по ютубу",
    "на ютуб",
    "в ютуб",
    "с ютуб",
    "ютубе",
    "ютуба",
    "ютубу",
    "ютуб",
    "на ютьюбе",
    "с ютьюба",
    "ютьюбе",
    "ютьюба",
    "ютьюб",
];

const LIKED_TARGETS: &[&str] = &[
    "мои лайки",
    "лайки",
    "лайкнутые",
    "лайкнутые треки",
    "лайкнутые песни",
    "лайкнутые видео",
    "лайкнутая музыка",
    "лайкнутую музыку",
    "понравившиеся",
    "понравившееся",
    "мое понравившееся",
    "понравившиеся треки",
    "понравившиеся песни",
    "понравившиеся видео",
    "понравившуюся музыку",
    "понравившаяся музыка",
    "понравившиеся ролики",
    "мои понравившиеся",
    "мои понравившиеся треки",
    "мои понравившиеся песни",
    "мне нравится",
    "мое любимое",
    "любимое",
    "твое любимое",
    "мои любимые",
    "любимые",
    "твои любимые",
    "мои любимые треки",
    "мои любимые песни",
    "мою любимую музыку",
    "моя любимая музыка",
    "любимые треки",
    "любимые песни",
    "любимую музыку",
    "любимая музыка",
    "избранное",
    "мое избранное",
    "мои избранные",
    "избранные треки",
    "избранные песни",
    "мои избранные треки",
    "избранную музыку",
    "треки из лайков",
    "песни из лайков",
    "музыку из лайков",
];

const PLAYLIST_PREFIXES: &[&str] = &[
    "мой плейлист ",
    "свой плейлист ",
    "сохраненный плейлист ",
    "личный плейлист ",
    "плейлист ",
];

fn remove_whole_phrase(padded: &str, phrase: &str) -> (String, bool) {
    let pat = format!(" {phrase} ");
    if !padded.contains(&pat) {
        return (padded.to_string(), false);
    }
    let replaced = padded.replace(&pat, " ");
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    (format!(" {collapsed} "), true)
}

fn strip_source_phrases(text: &str, providers: &[MusicProvider]) -> String {
    if wants_keep_talking(text) {
        return text.to_string();
    }
    let mut work = format!(" {} ", fastcmd::norm_text(text));
    for p in providers {
        if p.id == "youtube" {
            continue;
        }
        let id_norm = normalize_source_token(&p.id);
        let name_norm = normalize_source_token(&p.name);
        for kw in provider_aliases(&id_norm, &name_norm) {
            let (next, _) = remove_whole_phrase(&work, kw);
            work = next;
        }
        for candidate in [id_norm, name_norm] {
            if candidate.len() < 2 {
                continue;
            }
            for prep in ["на", "в", "во", "через", "из", "с", "по"] {
                let (next, _) = remove_whole_phrase(&work, &format!("{prep} {candidate}"));
                work = next;
            }
        }
    }
    work.trim().to_string()
}

fn clean_play_tokens(normalized: &str) -> (String, bool) {
    let mut work = format!(
        " {} ",
        normalized.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    let mut shuffle = false;
    for phrase in SHUFFLE_PHRASES {
        let (next, hit) = remove_whole_phrase(&work, phrase);
        work = next;
        shuffle |= hit;
    }
    for phrase in YOUTUBE_PHRASES {
        let (next, _) = remove_whole_phrase(&work, phrase);
        work = next;
    }
    let trimmed = work.trim();
    let trimmed = trimmed
        .strip_prefix("пожалуйста ")
        .unwrap_or(trimmed)
        .strip_suffix(" пожалуйста")
        .unwrap_or(trimmed)
        .trim();
    (trimmed.to_string(), shuffle)
}

fn classify_target(target: &str, shuffle: bool) -> Option<PlayIntent> {
    let target = target.trim();
    if LIKED_TARGETS.contains(&target) {
        return Some(PlayIntent::Liked { shuffle });
    }
    for prefix in PLAYLIST_PREFIXES {
        if let Some(rest) = target.strip_prefix(prefix) {
            let name = rest.trim();
            if name.is_empty() {
                return None;
            }
            if LIKED_TARGETS.contains(&name) || matches!(name, "из лайков" | "из моих лайков") {
                return Some(PlayIntent::Liked { shuffle });
            }
            return Some(PlayIntent::Playlist {
                query: name.to_string(),
                shuffle,
            });
        }
    }
    None
}

pub fn parse_play_intent(text: &str) -> Option<PlayIntent> {
    if wants_keep_talking(text) {
        return None;
    }
    let lower = text.to_lowercase().replace('ё', "е");
    if lower.contains("яндекс") || lower.contains("алис") {
        return None;
    }
    let stripped = fastcmd::strip_lead(&fastcmd::norm_text(text));
    let (cleaned, shuffle) = clean_play_tokens(&stripped);
    let verb_rest = PLAY_VERBS.iter().find_map(|v| cleaned.strip_prefix(v))?;
    classify_target(verb_rest, shuffle)
}

pub fn parse_play_intent_any_source(text: &str) -> Option<PlayIntent> {
    if wants_keep_talking(text) {
        return None;
    }
    let mut work = format!(" {} ", fastcmd::norm_text(text));
    for kw in provider_aliases("yandex music", "яндекс музыка") {
        let (next, _) = remove_whole_phrase(&work, kw);
        work = next;
    }
    for phrase in [
        "на яндексе",
        "в яндексе",
        "с яндекса",
        "из яндекса",
        "по яндексу",
        "на ямузыке",
        "в ямузыке",
        "с ямузыки",
        "из ямузыки",
        "через ямузыку",
    ] {
        let (next, _) = remove_whole_phrase(&work, phrase);
        work = next;
    }
    parse_play_intent(work.trim())
}

pub fn parse_query_intent(query: &str) -> Option<PlayIntent> {
    let lower = query.to_lowercase().replace('ё', "е");
    if lower.contains("яндекс") || lower.contains("алис") {
        return None;
    }
    let norm = fastcmd::norm_text(query);
    let (cleaned, shuffle) = clean_play_tokens(&norm);
    let target = PLAY_VERBS
        .iter()
        .find_map(|v| cleaned.strip_prefix(v))
        .unwrap_or(&cleaned);
    classify_target(target, shuffle)
}

fn title(v: &Value) -> &str {
    v.get("Title")
        .or_else(|| v.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("трек")
}

fn recommendation(text: &str) -> bool {
    let t = fastcmd::strip_lead(&fastcmd::norm_text(text));
    if [
        "рекомендац",
        "рекомендован",
        "что нибудь ",
        "подбери ",
        "выбери ",
        "предложи ",
    ]
    .iter()
    .any(|p| t.starts_with(p))
    {
        return true;
    }
    if ["мои рекомендации", "что то интересное"].contains(&t.as_str())
    {
        return true;
    }
    ["включи ", "поставь ", "запусти ", "давай ", "найди "]
        .iter()
        .any(|p| t.starts_with(p))
        && [
            "мои рекомендации",
            "моих рекомендац",
            "из рекомендац",
            "что нибудь",
            "что то интересное",
            "послушать",
            "чтобы болтало на фоне",
            "сам ",
            "самому",
            "на свой вкус",
        ]
        .iter()
        .any(|p| t.contains(p))
}

/// Целиком (не префиксом) — «стоп» для музыки: префиксом «выключи» поймал бы и «выключи свет».
const STOP_WORDS: &[&str] = &[
    "выключи", "выключить", "выруби", "вырубить", "вырубай", "выключай", "останови", "остановить", "отключи",
    "отключить", "хватит", "off", "выключи все", "выключи это", "выруби это",
];

/// У короткого «выключи» ещё может появиться объект команды.
pub(crate) fn unfinished_stop(text: &str) -> bool {
    let normalized = fastcmd::strip_lead(&fastcmd::norm_text(text));
    let mut words = normalized.split_whitespace();
    words.next().is_some_and(is_music_off_verb) && words.all(is_music_off_verb)
}

fn is_music_off_verb(word: &str) -> bool {
    matches!(word, "выключи" | "выключить" | "отключи" | "отключить" | "выруби" | "вырубить" | "останови" | "остановить")
}

/// Время разбирает delayed.rs. Что он не понял («после этой песни»), нельзя выполнять сразу.
pub const DEFERRED_STOP_REPLY: &str = "Так по времени выключить не смогу. Скажите, через сколько минут или во сколько.";

fn deferred_stop(text: &str) -> bool {
    if !matches!(command(text), Some(("pause" | "stop", _, _))) {
        return false;
    }
    let normalized = fastcmd::norm_text(text);
    let words: Vec<&str> = normalized.split_whitespace().collect();
    let time = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_digit())
            || ["секунд", "минут", "полчаса", "полтора"].iter().any(|p| w.starts_with(p))
            || matches!(w, "час" | "часа" | "часов" | "часик" | "часика")
    };
    let after = |prep: &[&str], then: &dyn Fn(&str) -> bool| {
        words.iter().position(|w| prep.contains(w)).is_some_and(|i| words[i + 1..].iter().any(|w| then(w)))
    };
    // «минут через пять» — единица времени стоит перед предлогом, поэтому ищем по всей фразе.
    (words.iter().any(|w| matches!(*w, "через" | "спустя")) && words.iter().any(|w| time(w)))
        || after(&["в"], &|w| time(w) || matches!(w, "полночь" | "полдень" | "утра" | "вечера" | "ночи"))
        || after(&["после"], &|w| ["песн", "трек", "серии", "серию", "видео", "ролик", "этой", "этого"].iter().any(|p| w.starts_with(p)))
}

/// «Переключи музыку на Spotify» просит другой источник, а не следующий трек: такую просьбу
/// выполняет плагин. «На следующую», «на другую» и «на ютубе» — по-прежнему про трек.
fn onto_source(t: &str) -> bool {
    ["переключи музыку на ", "переключить музыку на "].iter().find_map(|p| t.strip_prefix(p))
        .and_then(|to| to.split_whitespace().next())
        .is_some_and(|to| !to.starts_with("следующ") && !to.starts_with("друг") && !to.ends_with('е'))
}

/// Команда паузы без перехвата вопросов и составных слов вроде «стоп-кран…»,
/// «пауза в музыке…» или «приостановка…».
fn is_pause_command(raw: &str, t: &str) -> bool {
    if raw.trim_end().ends_with('?') {
        return false;
    }
    if matches!(t, "пауза" | "стоп" | "stop" | "приостанови" | "приостановить") {
        return true;
    }
    let normalized = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.starts_with("на паузу")
        || normalized.starts_with("поставь на паузу")
        || normalized.starts_with("останови музыку")
    {
        return true;
    }
    let mut words = normalized.split_whitespace();
    let (Some(first), Some(second)) = (words.next(), words.next()) else {
        return false;
    };
    let third = words.next().unwrap_or("");
    let deferred_time = matches!(second, "через" | "спустя")
        || (second == "после"
            && ["песн", "трек", "сери", "видео", "ролик", "этой", "этого"]
                .iter()
                .any(|p| third.starts_with(p)))
        || (second == "в"
            && (third.starts_with(|c: char| c.is_ascii_digit())
                || ["секунд", "минут", "полчаса", "полтора", "час", "полночь", "полдень", "утра", "вечера", "ночи"]
                    .iter()
                    .any(|p| third.starts_with(p))));
    matches!(first, "стоп" | "пауза" | "приостанови" | "приостановить")
        && (deferred_time
            || [
                "музык",
                "трек",
                "песн",
                "видео",
                "ролик",
                "подкаст",
                "плеер",
                "радио",
                "воспроизвед",
                "книг",
                "аудиокниг",
                "ютуб",
                "youtube",
            ]
            .iter()
            .any(|p| second.starts_with(p)))
}

pub fn command(text: &str) -> Option<(&'static str, Value, &'static str)> {
    let lowered = text
        .to_lowercase()
        .replace('ё', "е")
        .replace([',', '.', '!', '?'], " ");
    let t = fastcmd::strip_lead(&lowered)
        .trim_matches(|c: char| c.is_whitespace() || ",.!?".contains(c))
        .trim_start_matches("пожалуйста ")
        .trim_end_matches(" пожалуйста")
        .trim()
        .to_string();
    let starts = |s: &[&str]| s.iter().any(|p| t.starts_with(p));
    let simple = |op, answer| Some((op, Value::Null, answer));
    let shuffle = fastcmd::norm_text(&t);
    if matches!(shuffle.as_str(),
        "включи перемешивание" | "включить перемешивание" | "включи перемешивание треков"
        | "включи перемешивание музыки" | "перемешай очередь" | "перемешай треки"
        | "перемешай музыку" | "перемешай песни" | "включи шафл" | "шафл")
    {
        return Some(("shuffle", json!({"on": true}), "Перемешал очередь со следующего трека."));
    }
    let mut words = shuffle.split_whitespace().filter(|w| *w != "пожалуйста");
    let off = words.next().is_some_and(is_music_off_verb)
        && matches!(words.skip_while(|w| is_music_off_verb(w)).collect::<Vec<_>>().as_slice(),
            ["перемешивание"] | ["перемешивание", "треков" | "музыки"] | ["шафл"]);
    if off || matches!(shuffle.as_str(),
        "верни исходный порядок" | "верни исходный порядок треков" | "верни оригинальный порядок"
        | "верни порядок треков" | "играй по порядку" | "продолжай по порядку")
    {
        return Some(("shuffle", json!({"on": false}), "Вернул исходный порядок оставшихся треков."));
    }
    if matches!(t.as_str(), "очередь" | "какая очередь" | "покажи очередь" | "что у тебя в очереди"
        | "что играет дальше" | "что дальше играет" | "что будет играть дальше" | "что дальше по очереди"
        | "какие треки дальше" | "какие песни дальше" | "какой следующий трек" | "какая следующая песня")
        || starts(&["что в очереди", "что сейчас в очереди", "что там в очереди"])
    {
        return simple("upcoming", "");
    }
    if starts(&[
        "что играет",
        "что сейчас играет",
        "что за пес",
        "что за трек",
        "кто поет",
        "как называется пес",
    ]) {
        return simple("status", "");
    }
    if matches!(t.as_str(), "сначала" | "с начала" | "в начало")
        || starts(&[
            "включи сначала",
            "поставь сначала",
            "сначала трек",
            "сначала песню",
            "сначала музыку",
            "сначала видео",
            "сначала ролик",
            "в начало трека",
            "в начало песни",
            "в начало видео",
            "в начало ролика",
        ])
    {
        return Some(("seek", json!({"delta":0,"abs":true}), "С начала."));
    }
    if starts(&[
        "перемот",
        "промот",
        "мотни",
        "вперед на",
        "назад на",
        "отмотай",
    ]) || ((starts(&["пропуст", "вперед "])) && has_seek_duration(&t))
    {
        let (delta, abs) = seek(&t);
        return Some(("seek", json!({"delta":delta,"abs":abs}), "Перемотал."));
    }
    if matches!(t.as_str(), "продолжи" | "продолжить" | "продолжай" | "продолжайте")
        || starts(&[
            "продолжи музык",
            "продолжить музык",
            "продолжить трек",
            "продолжить пес",
            "продолжить воспроизвед",
            "продолжить видео",
            "продолжить ролик",
            "продолжай музык",
            "продолжи трек",
            "продолжай трек",
            "продолжи пес",
            "продолжай пес",
            "продолжи воспроизвед",
            "продолжай воспроизвед",
            "продолжи игра",
            "продолжай игра",
            "продолжи видео",
            "продолжи ролик",
            "сними с пауз",
            "сними пауз",
            "играй дальше",
        ])
    {
        return simple("resume", "Продолжаю.");
    }
    if is_pause_command(text, &t) {
        return simple("pause", "Пауза.");
    }
    if starts(&["выключи музыку", "выключи песню", "выруби музыку"])
        || STOP_WORDS.contains(&t.as_str())
        || starts(&["выключить музыку", "выключи ютуб", "выключи youtube", "выключи подкаст", "выключи видео", "останови воспроизведение"])
    {
        return simple("stop", "Выключил.");
    }
    // Модель иногда шлёт команду одним словом или по-английски.
    match t.as_str() {
        "pause" | "пауза" => return simple("pause", "Пауза."),
        "resume" | "play" | "продолжить" => return simple("resume", "Продолжаю."),
        "next" | "skip" => return Some(("next", Value::Null, "Переключаю трек.")),
        "prev" | "previous" | "предыдущий" | "предыдущая" | "предыдущую" | "предыдущее"
            | "предыдущий трек" | "предыдущую песню" | "предыдущее видео" | "предыдущий ролик" =>
            return simple("prev", "Переключаю назад."),
        _ => {}
    }
    if starts(&[
        "на повтор",
        "на репит",
        "включи повтор",
        "поставь на повтор",
        "поставь на репит",
        "включи репит",
        "повтор трека",
        "повторяй",
    ]) {
        return Some(("repeat", json!({"on": true}), "Повтор включён."));
    }
    if starts(&[
        "выключи повтор",
        "убери повтор",
        "выключи репит",
        "убери репит",
        "без повтора",
        "отключи повтор",
        "не повторяй",
    ]) {
        return Some(("repeat", json!({"on": false}), "Повтор выключен."));
    }
    if onto_source(&t) {
        return None;
    }
    if matches!(
        t.as_str(),
        "переключи" | "переключить" | "дальше" | "следующий" | "следующая" | "следующую" | "следующее"
    ) || starts(&[
        "следующий трек",
        "следующую песню",
        "следующая песня",
        "следующую композицию",
        "следующее видео",
        "следующий ролик",
        "включи следующ",
        "поставь следующ",
        "другую песню",
        "другой трек",
        "переключи трек",
        "переключить трек",
        "переключи песню",
        "переключить песню",
        "переключи музыку",
        "переключить музыку",
        "переключи видео",
        "переключить видео",
        "переключи ролик",
        "переключить ролик",
        "переключи на следующ",
        "переключить на следующ",
        "переключи на друг",
        "переключить на друг",
        "переключи дальше",
        "переключи вперед",
        "дальше трек",
        "дальше песню",
        "дальше музыку",
        "пропусти трек",
        "пропусти песню",
    ]) {
        return Some(("next", Value::Null, "Переключаю трек."));
    }
    if starts(&[
        "включи похож",
        "поставь похож",
    ]) {
        return Some(("related", json!({"expected":""}), ""));
    }
    if starts(&[
        "поставь лайк",
        "лайкни",
        "нравится этот трек",
        "добавь в лайки",
        "добавь в понравившиеся",
    ]) || t == "лайк"
    {
        return Some(("like", json!({"liked": true}), "Поставил лайк."));
    }
    if starts(&[
        "убери лайк",
        "сними лайк",
        "удали лайк",
        "убери из лайков",
        "убери из понравившихся",
        "удали из лайков",
        "удали из понравившихся",
    ]) {
        return Some(("like", json!({"liked": false}), "Убрал лайк."));
    }
    if starts(&[
        "поставь дизлайк",
        "дизлайкни",
        "не нравится этот трек",
        "не нравится эта песня",
        "мне не нравится этот трек",
        "мне не нравится эта песня",
    ]) || t == "дизлайк"
    {
        return Some(("dislike", Value::Null, "Поставил дизлайк."));
    }
    if let Some(cmd) = parse_dont_recommend_command(text, &t) {
        return Some(cmd);
    }
    None
}

fn seek(t: &str) -> (f64, bool) {
    for word in t.split_whitespace() {
        if let Some((m, s)) = word.split_once(':') {
            if let (Ok(m), Ok(s)) = (m.parse::<u32>(), s.parse::<u32>()) {
                if s < 60 {
                    return ((m as f64) * 60.0 + s as f64, true);
                }
            }
        }
    }
    let words: Vec<_> = t.split_whitespace().collect();
    let mut total = 0.0;
    for (i, w) in words.iter().enumerate() {
        let n = match *w {
            "полминуты" => {
                total += 30.0;
                continue;
            }
            "минуту" if i == 0 || amount(words[i - 1]).is_none() => {
                total += 60.0;
                continue;
            }
            _ => amount(w),
        };
        if let Some(n) = n {
            let unit = words.get(i + 1).copied().unwrap_or("");
            total += n * if unit.starts_with("мин")
                || *w == "полторы"
                || (*w == "пару" && unit.is_empty())
            {
                60.0
            } else {
                1.0
            };
        }
    }
    if total == 0.0 {
        total = 30.0;
    }
    if t.contains("назад") || t.contains("отмотай") {
        total = -total;
    }
    (total, t.contains("на отметку") || t.contains("на позицию"))
}
fn has_seek_duration(t: &str) -> bool {
    t.split_whitespace().skip(1).any(|w| {
        amount(w).is_some()
            || matches!(w, "полминуты" | "минуту" | "секунду" | "секунд" | "минут")
            || w.split_once(':')
                .is_some_and(|(m, s)| m.parse::<u32>().is_ok() && s.parse::<u32>().is_ok())
    })
}
fn amount(w: &str) -> Option<f64> {
    Some(match w {
        "одну" | "один" => 1.0,
        "два" | "две" | "пару" => 2.0,
        "три" => 3.0,
        "четыре" => 4.0,
        "пять" => 5.0,
        "десять" => 10.0,
        "пятнадцать" => 15.0,
        "двадцать" => 20.0,
        "тридцать" => 30.0,
        "сорок" => 40.0,
        "пятьдесят" => 50.0,
        "полторы" => 1.5,
        _ => w.parse().ok()?,
    })
}

pub const MUSIC_MAX_GAIN: f64 = 0.95;
pub const MUSIC_DUCK_RATIO: f64 = 0.22;
pub const MUSIC_DUCK_MAX_GAIN: f64 = 0.18;

pub fn music_gain(percent: i64, duck: bool) -> f64 {
    let base = MUSIC_MAX_GAIN * (percent.clamp(10, 100) as f64 / 100.0);
    if duck {
        (base * MUSIC_DUCK_RATIO).min(MUSIC_DUCK_MAX_GAIN)
    } else {
        base
    }
}

/// Разрешать ли быструю передачу музыкальной команды Алисе (блокируем, если явно указан музыкальный плагин).
pub fn allow_alice_music(providers: &[MusicProvider], yandex_music: bool, text: &str) -> bool {
    yandex_music && match_source_hint(providers, text).is_none()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlarmStreamTarget {
    pub provider_id: &'static str,
    pub op: &'static str,
    pub args: Value,
    pub canonical_url: String,
}

fn youtube_short_selection(results: &Value) -> Vec<Value> {
    let mut ids = HashSet::new();
    results["items"].as_array().into_iter().flatten().filter_map(|item| {
        let id = item["ID"].as_str()?;
        if item["is_short"] != true || !valid_yt_id(id) || !ids.insert(id) {
            return None;
        }
        Some(json!({
            "ID": id,
            "Title": item["Title"].as_str().unwrap_or_default(),
            "Author": item["Author"].as_str().unwrap_or_default(),
        }))
    }).take(100).collect()
}

fn valid_yt_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn valid_yt_playlist_id(id: &str) -> bool {
    (2..=180).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn is_digits_id(id: &str) -> bool {
    (1..=24).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit())
}

fn valid_ym_owner(owner: &str) -> bool {
    (1..=128).contains(&owner.len())
        && owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

fn valid_ym_uuid(uuid: &str) -> bool {
    (1..=128).contains(&uuid.len())
        && uuid
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
}

/// Разбирает ссылку на YouTube или Яндекс Музыку для стриминга в будильнике.
pub fn parse_alarm_stream_url(raw: &str) -> Result<AlarmStreamTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Укажите ссылку на трек или плейлист.".into());
    }
    if trimmed.chars().count() > 512 || trimmed.chars().any(char::is_control) {
        return Err("Слишком длинная или некорректная ссылка.".into());
    }
    let url = reqwest::Url::parse(trimmed)
        .or_else(|_| reqwest::Url::parse(&format!("https://{trimmed}")))
        .map_err(|_| "Не удалось разобрать ссылку.".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Разрешены только обычные http/https ссылки без пароля.".into());
    }
    let Some(host_raw) = url.host_str() else {
        return Err("В ссылке отсутствует домен.".into());
    };
    let host = host_raw.to_ascii_lowercase();

    if host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com") {
        let segs: Vec<&str> = url
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();
        if host == "youtu.be" {
            if let Some(&id) = segs.first()
                && valid_yt_id(id)
            {
                return Ok(AlarmStreamTarget {
                    provider_id: "youtube",
                    op: "play_id",
                    args: json!({"id": id}),
                    canonical_url: format!("https://www.youtube.com/watch?v={id}"),
                });
            }
            return Err("Некорректная короткая ссылка YouTube.".into());
        }
        let path = url.path().trim_matches('/');
        let vid = if path == "watch" {
            url.query_pairs()
                .find(|(k, v)| k == "v" && valid_yt_id(v))
                .map(|(_, v)| v.into_owned())
        } else if segs.len() >= 2
            && matches!(segs[0], "shorts" | "live" | "embed")
            && valid_yt_id(segs[1])
        {
            Some(segs[1].to_string())
        } else {
            None
        };
        if let Some(id) = vid {
            let prefix = if host == "music.youtube.com" {
                "https://music.youtube.com/watch?v="
            } else {
                "https://www.youtube.com/watch?v="
            };
            return Ok(AlarmStreamTarget {
                provider_id: "youtube",
                op: "play_id",
                args: json!({"id": id}),
                canonical_url: format!("{prefix}{id}"),
            });
        }
        if path == "playlist" || path == "watch" {
            if let Some(pid) = url
                .query_pairs()
                .find(|(k, v)| k == "list" && valid_yt_playlist_id(v))
                .map(|(_, v)| v.into_owned())
            {
                return Ok(AlarmStreamTarget {
                    provider_id: "youtube",
                    op: "play_playlist",
                    args: json!({"id": pid}),
                    canonical_url: format!("https://www.youtube.com/playlist?list={pid}"),
                });
            }
        }
        return Err("Укажите ссылку на видео, трек или плейлист YouTube.".into());
    }

    if host.starts_with("music.yandex.") && host.len() > "music.yandex.".len() {
        let segs: Vec<&str> = url
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();
        match segs.as_slice() {
            ["album", aid, "track", tid, ..] if is_digits_id(aid) && is_digits_id(tid) => {
                return Ok(AlarmStreamTarget {
                    provider_id: "yandex-music",
                    op: "play_id",
                    args: json!({"id": tid}),
                    canonical_url: format!("https://music.yandex.ru/album/{aid}/track/{tid}"),
                });
            }
            ["track", tid, ..] if is_digits_id(tid) => {
                return Ok(AlarmStreamTarget {
                    provider_id: "yandex-music",
                    op: "play_id",
                    args: json!({"id": tid}),
                    canonical_url: format!("https://music.yandex.ru/track/{tid}"),
                });
            }
            ["album", aid, ..] if is_digits_id(aid) => {
                return Ok(AlarmStreamTarget {
                    provider_id: "yandex-music",
                    op: "play_album",
                    args: json!({"id": aid}),
                    canonical_url: format!("https://music.yandex.ru/album/{aid}"),
                });
            }
            ["users", owner, "playlists", kind, ..] if valid_ym_owner(owner) && is_digits_id(kind) => {
                return Ok(AlarmStreamTarget {
                    provider_id: "yandex-music",
                    op: "play_playlist",
                    args: json!({"owner": owner, "kind": kind}),
                    canonical_url: format!("https://music.yandex.ru/users/{owner}/playlists/{kind}"),
                });
            }
            ["playlists", uuid, ..] if valid_ym_uuid(uuid) => {
                return Ok(AlarmStreamTarget {
                    provider_id: "yandex-music",
                    op: "play_playlist",
                    args: json!({"uuid": uuid}),
                    canonical_url: format!("https://music.yandex.ru/playlists/{uuid}"),
                });
            }
            _ => {
                return Err("Укажите ссылку на трек, альбом или плейлист Яндекс Музыки.".into());
            }
        }
    }

    Err("Поддерживаются только ссылки на YouTube и Яндекс Музыку.".into())
}

/// Распознаёт голосовую команду «поставь эту песню на будильник» (и естественные вариации),
/// не перехватывая обычную установку будильника по времени («поставь будильник на 7 утра»).
pub fn is_set_current_track_as_alarm(text: &str) -> bool {
    let norm = fastcmd::strip_lead(&fastcmd::norm_text(text));
    let trimmed = norm
        .trim_start_matches("пожалуйста ")
        .trim_end_matches(" пожалуйста")
        .trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() < 3 || words.len() > 14 || !words.iter().any(|w| w.starts_with("будильник")) {
        return false;
    }
    const BLOCK_TIME_WORDS: &[&str] = &[
        "утра", "вечера", "ночи", "днем", "час", "часа", "часов", "через", "минут", "минуты",
        "минуту", "секунд", "секунды", "секунду", "завтра", "послезавтра", "будням", "выходным",
        "полчаса", "половине",
    ];
    if words.iter().any(|w| BLOCK_TIME_WORDS.contains(w)) {
        return false;
    }
    const SET_VERBS: &[&str] = &[
        "постав", "установ", "сдела", "назнач", "выбер", "сохран", "запиш", "зада", "привяж",
        "использу",
    ];
    if !words.iter().any(|w| SET_VERBS.iter().any(|v| w.starts_with(v))) {
        return false;
    }
    const DEMO_WORDS: &[&str] = &["эту", "этот", "эта", "ту", "текущ", "играющ", "данн", "такую"];
    const MUSIC_NOUNS: &[&str] = &["песн", "трек", "музык", "мелод", "композиц", "звук"];
    let has_demo = words.iter().any(|w| DEMO_WORDS.iter().any(|d| w.starts_with(d)));
    let has_music = words.iter().any(|w| MUSIC_NOUNS.iter().any(|m| w.starts_with(m)));
    if has_demo && has_music {
        return true;
    }
    let padded = format!(" {trimmed} ");
    [
        " это на будильник",
        " это будильником",
        " эту на будильник",
        " этот на будильник",
        " ее на будильник",
        " ее будильником",
        " его на будильник",
        " его будильником",
        " сейчас играет ",
        " что играет ",
        " которая играет ",
        " который играет ",
    ]
    .iter()
    .any(|p| padded.contains(p))
}

/// Извлекает каноническую ссылку (YouTube / Яндекс Музыка) и название для озвучки из текущего трека.
pub fn alarm_stream_from_track(provider_id: Option<&str>, cur: &Value) -> Result<(String, String), String> {
    let url = cur
        .get("Url")
        .or_else(|| cur.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let id = cur
        .get("ID")
        .or_else(|| cur.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let title_str = cur
        .get("Title")
        .or_else(|| cur.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let author_str = cur
        .get("Author")
        .or_else(|| cur.get("author"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let display_name = if !author_str.is_empty()
        && !title_str.is_empty()
        && !title_str.to_lowercase().contains(&author_str.to_lowercase())
    {
        format!("{author_str} — {title_str}")
    } else if !title_str.is_empty() {
        title_str.to_string()
    } else {
        "этот трек".to_string()
    };

    let candidate = if !url.is_empty() {
        if let Ok(target) = parse_alarm_stream_url(url) {
            return Ok((target.canonical_url, display_name));
        }
        String::new()
    } else {
        String::new()
    };
    let _ = candidate;

    match provider_id {
        Some("youtube") if !id.is_empty() => {
            let target = parse_alarm_stream_url(&format!("https://www.youtube.com/watch?v={id}"))?;
            Ok((target.canonical_url, display_name))
        }
        Some("yandex-music") if !id.is_empty() => {
            let target = parse_alarm_stream_url(&format!("https://music.yandex.ru/track/{id}"))?;
            Ok((target.canonical_url, display_name))
        }
        _ if id.is_empty() && url.is_empty() => {
            Err("Сейчас ничего не играет. Сначала включите песню из Яндекс Музыки или YouTube.".into())
        }
        _ => Err("На будильник можно поставить треки из YouTube или Яндекс Музыки.".into()),
    }
}

impl Music {
    /// Возвращает ссылку и название текущего (или недавно поставленного на паузу) трека для будильника.
    pub async fn current_alarm_stream(&self, host: &Host) -> Result<(String, String), String> {
        let mut provider_id = self.active_provider_id();
        check_prompt_access(provider_id.as_deref())?;
        let mut st = self.state();
        let active_or_recent = st.playing || st.paused || st.active || self.paused_recently();
        if active_or_recent
            && let Ok(found) = alarm_stream_from_track(provider_id.as_deref(), &st.cur)
        {
            return Ok(found);
        }
        if let Some(pid) = provider_id.clone()
            && let Some(target) = host.music_provider(&pid)
            && let Ok(out) = tokio::time::timeout(
                Duration::from_secs(3),
                target
                    .runtime
                    .request("music", json!({"op": "state", "args": Value::Null}), Duration::from_secs(3)),
            )
            .await
            .unwrap_or_else(|_| Err("timeout".into()))
        {
            let v = out.get("state").filter(|v| !v.is_null()).unwrap_or(&out);
            if let Ok(remote) = serde_json::from_value::<Remote>(v.clone()) {
                st = remote;
                if st.playing || st.paused || st.active {
                    provider_id = Some(pid);
                    if let Ok(found) = alarm_stream_from_track(provider_id.as_deref(), &st.cur) {
                        return Ok(found);
                    }
                }
            }
        }
        if self.alice.lock().unwrap().playing() {
            return Err("Сейчас играет музыка Алисы — для будильника включите трек в Яндекс Музыке или YouTube.".into());
        }
        if active_or_recent
            && let Err(e) = alarm_stream_from_track(provider_id.as_deref(), &st.cur)
        {
            return Err(e);
        }
        Err("Сейчас ничего не играет. Включите песню в Яндекс Музыке или YouTube и повторите.".into())
    }
}

/// Сохраняет текущую играющую песню как стандартную мелодию будильника по умолчанию.
pub async fn set_current_track_as_default_alarm(
    music: &Music,
    host: &Host,
    store: &crate::settings::Store,
    data_dir: &std::path::Path,
) -> String {
    let (canonical_url, display_name) = match music.current_alarm_stream(host).await {
        Ok(v) => v,
        Err(msg) => return msg,
    };
    // За время запроса состояния плеера владелец мог отозвать разрешение.
    if let Err(reason) = check_prompt_access(None) { return reason; }
    if let Err(e) = store.update(|s| -> std::io::Result<()> {
        s.alarm_stream_url = canonical_url.clone();
        Ok(())
    }) {
        log::warn!("будильник по умолчанию: не удалось сохранить ссылку ({e})");
        return "Не удалось сохранить мелодию будильника.".into();
    }
    let _ = crate::sounds::delete_alarm_sound(data_dir);
    log::info!("будильник по умолчанию: установлен трек «{display_name}» ({canonical_url})");
    format!("Поставил «{display_name}» на будильник по умолчанию.")
}

pub fn volume_loop(
    music: Arc<Music>,
    host: Arc<Host>,
    duck: impl Fn() -> bool + Send + 'static,
    music_volume: impl Fn() -> i64 + Send + 'static,
    gain_scale: impl Fn() -> f64 + Send + 'static,
) {
    let (reader, providers) = (music.clone(), host.clone());
    tokio::spawn(async move { reader.state_loop(&providers).await });
    tokio::spawn(async move {
        let mut playing_rx = music.playing_tx.subscribe();
        let mut active_rx = music.active_tx.subscribe();
        let mut last_vol: Option<(String, f64)> = None;
        let mut duck_unsupported: HashSet<String> = HashSet::new();
        loop {
            while !*playing_rx.borrow_and_update() && !*active_rx.borrow_and_update() {
                if last_vol.take().is_some() { crate::tone::set_plugin_gain(None); }
                tokio::select! {
                    r = playing_rx.changed() => if r.is_err() { return; },
                    r = active_rx.changed() => if r.is_err() { return; },
                }
            }
            let active_id = music.active_provider_id();
            let provider = active_id
                .as_deref()
                .and_then(|id| host.music_provider(id))
                .or_else(|| host.music_providers().into_iter().next());
            if last_vol.as_ref().is_some_and(|(id, _)| provider.as_ref().is_none_or(|p| p.id != *id)) {
                last_vol = None;
                crate::tone::set_plugin_gain(None);
            }
            if *playing_rx.borrow() {
                if let Some(ref p) = provider
                    && active_id.is_some()
                    && let Some(tid) = music.skip_target(&p.id)
                {
                    let (music, host, pid) = (music.clone(), host.clone(), p.id.clone());
                    tokio::spawn(async move {
                        let st = music.state();
                        if st.playing && track_id(&st.cur) == tid && music.active_provider_id().as_ref() == Some(&pid) {
                            let _ = music.call_provider(&host, &pid, "next", Value::Null).await;
                        }
                    });
                }
                let v = music_gain(music_volume(), duck()) * gain_scale().clamp(0.0, 1.0);
                if let Some(ref p) = provider
                    && !duck_unsupported.contains(&p.id)
                    && last_vol
                        .as_ref()
                        .is_none_or(|(id, prev)| id != &p.id || (*prev - v).abs() > 1e-4)
                {
                    match p.runtime.notify("volume", json!({"v": v})).await {
                        Ok(()) => {
                            crate::tone::set_plugin_gain(Some((&p.id, v)));
                            last_vol = Some((p.id.clone(), v));
                        }
                        Err(err) if is_unsupported_op(&err) => {
                            duck_unsupported.insert(p.id.clone());
                        }
                        Err(_) => {}
                    }
                }
            } else if last_vol.take().is_some() {
                crate::tone::set_plugin_gain(None);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
}

/// Музыка Алисы на время разговора с Джарвисом становится тише (громкостью её плеера
/// Джарвис не управляет, поэтому убавляется Master, а голос Джарвиса идёт мимо него).
pub fn alice_duck_loop(music: Arc<Music>, talking: impl Fn() -> bool + Send + 'static, enabled: impl Fn() -> bool + Send + 'static) {
    tokio::spawn(async move {
        let mut hold = AliceDuck::default();
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let alice_playing = music.alice.lock().unwrap().playing();
            let own_music = music.state().playing;
            let ducked = crate::speakervol::is_ducked();
            match hold.step(enabled(), talking(), alice_playing, own_music, ducked, Instant::now()) {
                Some(DuckAction::Duck) => {
                    if tokio::task::spawn_blocking(crate::speakervol::duck_begin).await.unwrap_or(false) {
                        log::info!("музыка Алисы: тише на время разговора");
                    }
                }
                Some(DuckAction::Restore) => {
                    crate::speakervol::duck_release();
                    log::info!("музыка Алисы: разговор закончен, плавно возвращаю громкость");
                }
                None => {}
            }
        }
    });
}

#[derive(Debug, PartialEq)]
enum DuckAction {
    Duck,
    Restore,
}

#[derive(Default)]
struct AliceDuck {
    talking: bool,
    idle_since: Option<Instant>,
}

impl AliceDuck {
    const RESTORE_AFTER: Duration = Duration::from_millis(1000);

    /// Приглушаем только в начале разговора: музыку, которую Алиса включила по просьбе
    /// в этом же разговоре, не трогаем. Громкость возвращаем, когда разговор закончился
    /// (приглушить мог и плеер Джарвиса перед первой фразой — смотрим на `ducked`).
    /// `enabled` — настройка «Приглушать музыку Алисы»: выключена — не приглушаем,
    /// а если уже приглушено (настройку выключили на лету) — сразу возвращаем.
    fn step(&mut self, enabled: bool, talking: bool, alice_playing: bool, own_music: bool, ducked: bool, now: Instant) -> Option<DuckAction> {
        let started = talking && !self.talking;
        self.talking = talking;
        if !enabled {
            self.idle_since = None;
            return ducked.then_some(DuckAction::Restore);
        }
        if talking {
            self.idle_since = None;
            return (started && alice_playing && !own_music && !ducked).then_some(DuckAction::Duck);
        }
        if !ducked {
            self.idle_since = None;
            return None;
        }
        let since = *self.idle_since.get_or_insert(now);
        if now.duration_since(since) < Self::RESTORE_AFTER {
            return None;
        }
        self.idle_since = None;
        Some(DuckAction::Restore)
    }
}

pub fn played_music_title(tool_name: &str, result: &str) -> Option<String> {
    match tool_name {
        "play_music" => {
            for prefix in [
                "Включил с YouTube:",
                "Включил понравившиеся с YouTube:",
                "Включил плейлист с YouTube:",
                "Включил:",
            ] {
                if let Some(rest) = result.strip_prefix(prefix) {
                    return Some(rest.trim().trim_end_matches('.').to_string());
                }
            }
            for prefix in [
                "Включил Мою волну (",
                "Включил (",
                "Включил понравившиеся (",
                "Включил плейлист (",
            ] {
                if let Some((_, rest)) = result.strip_prefix(prefix).and_then(|s| s.split_once("):")) {
                    return Some(rest.trim().trim_end_matches('.').to_string());
                }
            }
            if let Some(rest) = result.strip_prefix("Включил Мою волну:") {
                return Some(rest.trim().trim_end_matches('.').to_string());
            }
            if let Some(rest) = result.strip_prefix("Включил плейлист «") {
                if let Some((_, title)) = rest.split_once("»:") {
                    return Some(title.trim().trim_end_matches('.').to_string());
                }
                if let Some((_, after)) = rest.split_once("» (")
                    && let Some((_, title)) = after.split_once("):")
                {
                    return Some(title.trim().trim_end_matches('.').to_string());
                }
            }
            None
        }
        "music_control" => result
            .strip_prefix("Включил «")
            .and_then(|s| s.strip_suffix("».").or_else(|| s.strip_suffix('»')))
            .map(|s| s.trim().to_string()),
        _ => None,
    }
}

pub fn wants_keep_talking(text: &str) -> bool {
    let lower = text.to_lowercase().replace('ё', "е");
    lower.contains('?')
        || [
            "не отключай",
            "не выключай",
            "не закрывай",
            "останься",
            "поболта",
            "поговори",
            "расскажи",
            "объясни",
            "подскажи",
            "какая погода",
            "сколько врем",
            "что такое",
            "кто такой",
            "кто такая",
            "почему ",
            "зачем ",
            "как сдела",
        ]
        .iter()
        .any(|p| lower.contains(p))
}

pub fn should_auto_close_after_music(
    played_title: Option<&str>,
    other_tools: bool,
    keep_talking: bool,
    answer: &str,
) -> bool {
    let Some(title) = played_title else {
        return false;
    };
    !other_tools
        && !keep_talking
        && !answer.contains('?')
        && answer.chars().count() <= title.chars().count() + 100
}

#[derive(Default)]
pub struct MusicTurnTracker {
    played_title: Option<String>,
    other_tools: bool,
    keep_talking: bool,
    media_action: bool,
}

// Учитываем только точные ответы успешных операций ядра. Ошибки, вопросы
// о плеере и незнакомые ответы плагинов сохраняют обычное окно продолжения.
fn confirmed_media_action(name: &str, args: &str, result: &str) -> bool {
    if !matches!(name, "music_control" | "set_speaker_volume") {
        return false;
    }
    let Ok(fields) = serde_json::from_str::<Value>(args) else { return false };
    if name == "set_speaker_volume" {
        return fields["level"].as_i64().is_some_and(|level|
            (0..=10).contains(&level) && result == format!("Громкость колонки {level} из 10."));
    }
    fields["command"].as_str().and_then(command).is_some_and(|(op, _, reply)| {
        matches!(op, "next" | "prev" | "pause" | "resume" | "stop" | "toggle")
            && !reply.is_empty() && result == reply
    })
}

impl MusicTurnTracker {
    pub fn note_other(&mut self) {
        self.other_tools = true;
    }

    pub fn observe_tool(&mut self, name: &str, args: &str, result: &str) {
        if confirmed_media_action(name, args, result) {
            self.media_action = true;
            self.keep_talking |= serde_json::from_str::<Value>(args)
                .is_ok_and(|v| v["keep_talking"] == true);
            return;
        }
        if name == "play_music" || name == "music_control" {
            if let Ok(v) = serde_json::from_str::<Value>(args)
                && v.get("keep_talking").and_then(Value::as_bool) == Some(true)
            {
                self.keep_talking = true;
            }
            if let Some(title) = played_music_title(name, result) {
                if !self.other_tools {
                    self.played_title = Some(title);
                }
            } else {
                self.other_tools = true;
            }
        } else {
            self.other_tools = true;
        }
    }

    pub fn should_close(&self, answer: &str) -> bool {
        if self.media_action && self.played_title.is_none() {
            return !self.other_tools && !self.keep_talking
                && !answer.contains('?') && answer.chars().count() <= 100;
        }
        should_auto_close_after_music(
            self.played_title.as_deref(),
            self.other_tools,
            self.keep_talking,
            answer,
        )
    }
}

#[test]
fn confirmed_media_action_respects_followup_and_mixed_turns() {
    let next = r#"{"command":"дальше"}"#;
    let ok = "Переключаю трек.";
    for (name, args, result, close) in [
        ("music_control", next, ok, true),
        ("music_control", next, "Не получилось.", false),
        ("music_control", r#"{"command":"дальше","keep_talking":true}"#, ok, false),
        ("music_control", r#"{"command":"что играет"}"#, ok, false),
        ("music_control", "{}", ok, false),
        ("set_speaker_volume", r#"{"level":3}"#, "Громкость колонки 3 из 10.", true),
        ("set_speaker_volume", r#"{"level":3}"#, "Не удалось изменить громкость.", false),
    ] {
        let mut tr = MusicTurnTracker::default();
        tr.observe_tool(name, args, result);
        assert_eq!(tr.should_close("Готово."), close, "{args} {result}");
        assert!(!tr.should_close("Продолжим?"));
        tr.note_other();
        assert!(!tr.should_close("Готово."));
    }
}

fn load_recent_entries(path: &Path) -> Vec<RecentEntry> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<RecentEntry>>(&bytes).ok())
        .map(|mut list| {
            list.retain(|e| !e.source.trim().is_empty() && !track_id(&e.track).is_empty());
            list.truncate(RECENT_HISTORY_MAX);
            list
        })
        .unwrap_or_default()
}

fn default_source_name(id: &str) -> String {
    match id {
        "youtube" => "YouTube".into(),
        "yandex-music" => "Яндекс Музыка".into(),
        other => other.to_string(),
    }
}

fn str_field<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> &'a str {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str).map(str::trim)
            && !s.is_empty()
        {
            return s;
        }
    }
    ""
}

fn track_id(v: &Value) -> String {
    let Some(obj) = v.as_object() else {
        return String::new();
    };
    let s = str_field(obj, &["ID", "id"]);
    if !s.is_empty() {
        return s.to_owned();
    }
    if let Some(n) = obj.get("ID").or_else(|| obj.get("id")).and_then(Value::as_i64) {
        return n.to_string();
    }
    String::new()
}

/// Что сейчас играет, словами для модели: в статусе плагина обычно одно название,
/// и на «кто поёт?» отвечать было нечем (#338).
fn now_playing(state: &Remote) -> String {
    let Some(cur) = state.cur.as_object() else { return state.status.clone() };
    let title = str_field(cur, &["Title", "title"]);
    let author = str_field(cur, &["Author", "author"]);
    let album = str_field(cur, &["Album", "album"]);
    if title.is_empty() || !state.status.contains(title) || author.is_empty() || state.status.contains(author) {
        return state.status.clone();
    }
    with_artist(state.status.trim_end_matches('.'), author, album)
}

pub(crate) fn with_artist(playing: &str, author: &str, album: &str) -> String {
    let album = album.trim_matches(|c| matches!(c, '«' | '»' | '"' | ' '));
    match (author.is_empty(), album.is_empty()) {
        (true, _) => format!("{playing}."),
        (_, true) => format!("{playing}, исполнитель {author}."),
        _ => format!("{playing}, исполнитель {author}, альбом «{album}»."),
    }
}

fn track_title(v: &Value) -> String {
    v.as_object()
        .map(|obj| str_field(obj, &["Title", "title"]).to_owned())
        .unwrap_or_default()
}

fn normalize_history_track(v: &Value) -> Option<Value> {
    let id = track_id(v);
    let title = track_title(v);
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let src = v.as_object()?;
    let mut map = Map::new();
    map.insert("ID".into(), Value::String(id));
    map.insert("Title".into(), Value::String(title));
    let author = str_field(src, &["Author", "author"]);
    if !author.is_empty() {
        map.insert("Author".into(), Value::String(author.to_owned()));
    }
    let album = str_field(src, &["Album", "album"]);
    if !album.is_empty() {
        map.insert("Album".into(), Value::String(album.to_owned()));
    }
    let art = str_field(src, &["Art", "art", "Thumb", "thumb"]);
    if !art.is_empty() {
        map.insert("Art".into(), Value::String(art.to_owned()));
    }
    let url = str_field(src, &["Url", "url"]);
    if !url.is_empty() {
        map.insert("Url".into(), Value::String(url.to_owned()));
    }
    if let Some(dur) = src.get("Duration").or_else(|| src.get("duration")).filter(|d| !d.is_null()) {
        map.insert("Duration".into(), dur.clone());
    }
    if let Some(upd) = src.get("Updated").or_else(|| src.get("updated")).filter(|u| !u.is_null()) {
        map.insert("Updated".into(), upd.clone());
    }
    Some(Value::Object(map))
}

fn merge_track_fields(dst: &mut Value, src: &Value, prefer_src: bool) -> bool {
    let (Some(d_obj), Some(s_obj)) = (dst.as_object_mut(), src.as_object()) else {
        return false;
    };
    let mut changed = false;
    for key in ["Title", "Author", "Album", "Art", "Thumb", "Url"] {
        let s_val = s_obj.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("");
        if s_val.is_empty() {
            continue;
        }
        let d_val = d_obj.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("");
        if d_val.is_empty() || (prefer_src && d_val != s_val) {
            d_obj.insert(key.into(), Value::String(s_val.to_owned()));
            changed = true;
        }
    }
    if d_obj.get("Duration").and_then(Value::as_u64).unwrap_or(0) == 0
        && let Some(dur) = s_obj.get("Duration").and_then(Value::as_u64).filter(|&d| d > 0)
    {
        d_obj.insert("Duration".into(), json!(dur));
        changed = true;
    }
    changed
}

/// Эфир: у радио и прямой трансляции нет длины, перематывать и повторять нечего. Плагин говорит об этом сам (`live`),
/// а если промолчал — верим длине ноль. У обычной песни она бывает нулевой только в первые секунды.
fn live_stream(state: &Value) -> bool {
    let on = |key: &str| state[key] == true;
    if !on("playing") && !on("paused") {
        return false;
    }
    if let Some(live) = state["live"].as_bool() {
        return live;
    }
    let track = &state["track"];
    let lengths = [&state["dur"], &state["total_dur"], &track["Duration"], &track["duration"], &track["durationMs"], &track["duration_ms"]];
    let zero = lengths.iter().any(|v| v.as_f64() == Some(0.0));
    let known = lengths.iter().any(|v| v.as_f64().is_some_and(|d| d > 0.0) || v.as_str().is_some_and(|d| d.chars().any(|c| ('1'..='9').contains(&c))));
    zero && !known && !on("loading") && (on("paused") || state["pos"].as_f64().unwrap_or(0.0) >= 3.0)
}

fn snapshot_likes(snapshot: &Value) -> Value {
    if snapshot["can_like"] != true { return Value::Null; }
    let ids = snapshot["liked_ids"].as_array().into_iter().flatten().filter_map(|id| {
        if id.is_number() { Some(id.to_string()) } else { id.as_str().map(str::to_owned) }
    }).collect::<Vec<_>>();
    json!({"ids":ids})
}

fn extract_snapshot_history(out: &Value) -> Vec<Value> {
    out.get("value")
        .and_then(|v| v.get("history"))
        .or_else(|| out.get("history"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn parse_history_timestamp_ms(v: &Value) -> i64 {
    let Some(obj) = v.as_object() else {
        return 0;
    };
    for key in ["Updated", "updated", "UpdatedAt", "updated_at", "played_at"] {
        let Some(raw) = obj.get(key) else {
            continue;
        };
        if let Some(s) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(ts) = jiff::Timestamp::from_str(s) {
                return ts.as_millisecond();
            }
            if let Ok(n) = s.parse::<i64>() {
                return if n >= 100_000_000_000 { n } else if n > 0 { n * 1000 } else { 0 };
            }
        } else if let Some(n) = raw.as_i64() {
            if n >= 100_000_000_000 {
                return n;
            }
            if n > 0 {
                return n * 1000;
            }
        } else if let Some(f) = raw.as_f64() && f.is_finite() && f > 0.0 {
            let n = f.round() as i64;
            return if n >= 100_000_000_000 { n } else { n * 1000 };
        }
    }
    0
}

fn merge_histories(
    ledger: &[RecentEntry],
    providers: &[(String, String, Vec<Value>)],
    limit: usize,
) -> Vec<Value> {
    struct Item {
        ts_ms: i64,
        rank: usize,
        id: String,
        track: Value,
    }

    let mut by_key: BTreeMap<(String, String), Item> = BTreeMap::new();
    let mut insert_candidate = |source: &str, source_name: &str, raw_track: &Value, forced_ts_ms: i64, rank: usize| {
        let Some(mut normalized) = normalize_history_track(raw_track) else {
            return;
        };
        let id = track_id(&normalized);
        let parsed_ts = parse_history_timestamp_ms(&normalized);
        let ts_ms = forced_ts_ms.max(parsed_ts);
        if let Some(obj) = normalized.as_object_mut() {
            obj.insert("source".into(), json!(source));
            obj.insert("source_name".into(), json!(source_name));
            if ts_ms > 0 {
                obj.insert("Updated".into(), json!(ts_ms));
            }
        }
        let key = (source.to_owned(), id.clone());
        match by_key.get_mut(&key) {
            Some(existing) => {
                let newer = ts_ms > existing.ts_ms;
                merge_track_fields(&mut existing.track, &normalized, newer);
                if newer {
                    existing.ts_ms = ts_ms;
                    if let Some(obj) = existing.track.as_object_mut() {
                        obj.insert("Updated".into(), json!(ts_ms));
                    }
                }
                existing.rank = existing.rank.min(rank);
            }
            None => {
                by_key.insert(key, Item { ts_ms, rank, id, track: normalized });
            }
        }
    };

    for (idx, entry) in ledger.iter().enumerate() {
        let s_name = if entry.source_name.trim().is_empty() {
            default_source_name(&entry.source)
        } else {
            entry.source_name.clone()
        };
        insert_candidate(&entry.source, &s_name, &entry.track, entry.updated_ms, idx);
    }

    for (provider_id, provider_name, items) in providers {
        let s_name = if provider_name.trim().is_empty() {
            default_source_name(provider_id)
        } else {
            provider_name.clone()
        };
        for (idx, raw) in items.iter().enumerate() {
            insert_candidate(provider_id, &s_name, raw, 0, idx);
        }
    }

    let (mut dated, mut legacy): (Vec<Item>, Vec<Item>) =
        by_key.into_values().partition(|item| item.ts_ms > 0);
    dated.sort_by(|a, b| {
        b.ts_ms
            .cmp(&a.ts_ms)
            .then_with(|| a.rank.cmp(&b.rank))
            .then_with(|| a.id.cmp(&b.id))
    });
    legacy.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.id.cmp(&b.id)));

    if legacy.is_empty() {
        return dated.into_iter().take(limit).map(|i| i.track).collect();
    }
    if dated.is_empty() {
        return legacy.into_iter().take(limit).map(|i| i.track).collect();
    }

    let legacy_reserve = legacy.len().min(limit / 3);
    let dated_cap = limit.saturating_sub(legacy_reserve).max(limit.min(dated.len()).min(limit - legacy_reserve));
    let mut out: Vec<Value> = dated.into_iter().take(dated_cap).map(|i| i.track).collect();
    let remaining = limit.saturating_sub(out.len());
    out.extend(legacy.into_iter().take(remaining).map(|i| i.track));
    out
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn alice_start_wait_ends_when_music_starts_or_after_the_window() {
        use super::*;
        use std::sync::atomic::{AtomicBool, Ordering};
        // #159: ждём музыку Алисы не дольше окна и выходим сразу, как она заиграла.
        let playing = Arc::new(AtomicBool::new(false));
        let flag = playing.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            flag.store(true, Ordering::SeqCst);
        });
        let t0 = Instant::now();
        assert!(wait_until(Duration::from_secs(5), || playing.load(Ordering::SeqCst)).await);
        assert!(t0.elapsed() < Duration::from_secs(2));
        let t0 = Instant::now();
        assert!(!wait_until(Duration::from_millis(400), || false).await);
        assert!(t0.elapsed() >= Duration::from_millis(400));
        assert!(!Music::default().wait_alice_start(Duration::from_millis(100)).await);
    }

    #[tokio::test]
    async fn now_playing_names_the_artist_and_album() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("jarvis-now-playing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let ask = |state: Value| {
            let m = Music::default();
            m.event_from("yandex-music", "music.state", state);
            let host = host.clone();
            async move { m.control(&host, "что играет").await.unwrap() }
        };
        let song = |status: &str, cur: Value| json!({"active": true, "playing": true, "status": status, "cur": cur});
        // #338: плагин пишет в статус только название, на «кто поёт?» модель отвечать нечем.
        let queen = json!({"ID": "1", "Title": "I Want To Break Free", "Author": "Queen", "Album": "«Богемская рапсодия»"});
        assert_eq!(
            ask(song("Играет «I Want To Break Free»", queen.clone())).await,
            "Играет «I Want To Break Free», исполнитель Queen, альбом «Богемская рапсодия»."
        );
        assert_eq!(
            ask(song("На паузе «I Want To Break Free»", queen.clone())).await,
            "На паузе «I Want To Break Free», исполнитель Queen, альбом «Богемская рапсодия»."
        );
        // Плагин уже назвал исполнителя сам, или статус не про эту песню: не повторяем и не добавляем.
        assert_eq!(ask(song("Играет Queen: I Want To Break Free", queen.clone())).await, "Играет Queen: I Want To Break Free");
        assert_eq!(ask(song("Загружаю", queen)).await, "Загружаю");
        // Исполнителя или альбома нет: лишних слов нет.
        assert_eq!(ask(song("Играет «Шум дождя»", json!({"ID": "2", "Title": "Шум дождя"}))).await, "Играет «Шум дождя»");
        assert_eq!(
            ask(song("Играет «Кукла»", json!({"ID": "3", "Title": "Кукла", "Author": "Кино", "Album": ""}))).await,
            "Играет «Кукла», исполнитель Кино."
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn delayed_stop_is_not_run_at_once() {
        for phrase in [
            "выключи музыку через 30 минут", "Джарвис, выключи музыку через час", "выключи музыку минут через пять",
            "останови музыку через полчаса", "выключи музыку в 23:00", "выключи музыку в одиннадцать часов",
            "пауза через 2 минуты", "выключи музыку после этой песни",
        ] {
            assert!(super::deferred_stop(phrase), "{phrase}");
        }
        for phrase in [
            "выключи музыку", "стоп", "пауза", "выключи музыку в спальне", "выключи музыку через колонку",
            "поставь на паузу", "выключи все", "выключи свет через 5 минут", "перемотай вперед на 30 секунд",
        ] {
            assert!(!super::deferred_stop(phrase), "{phrase}");
        }
    }

    #[test]
    fn reads_cover_from_a_plugin_player_snapshot_and_ignores_stale_tracks() {
        let player = serde_json::json!({
            "playing": true,
            "track": {"ID": 42, "Thumb": "https://cdn.example.net/fallback.jpg"},
            "cover": "https://cdn.example.net/album.jpg",
        });
        assert_eq!(super::snapshot_cover(&player, "42").as_deref(), Some("https://cdn.example.net/album.jpg"));
        assert_eq!(super::snapshot_cover(&player, "43"), None);
        let paused = serde_json::json!({
            "playing": false,
            "track": {"ID": 42, "Art": "https://cdn.example.net/album.jpg"},
        });
        assert_eq!(super::snapshot_cover(&paused, "42"), None);
    }

    use super::*;

    #[test]
    fn alice_music_ducks_for_talk_and_restores_after() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut h = AliceDuck::default();
        assert_eq!(h.step(true, true, true, false, false, at(0)), Some(DuckAction::Duck));
        assert_eq!(h.step(true, true, true, false, true, at(100)), None);
        // короткий провал между репликами громкость не возвращает
        assert_eq!(h.step(true, false, true, false, true, at(200)), None);
        assert_eq!(h.step(true, true, true, false, true, at(700)), None);
        assert_eq!(h.step(true, false, true, false, true, at(800)), None);
        assert_eq!(h.step(true, false, true, false, true, at(1900)), Some(DuckAction::Restore));
        assert_eq!(h.step(true, false, true, false, false, at(2000)), None);
        // «выключи музыку» в разговоре: громкость всё равно возвращается
        assert_eq!(h.step(true, true, true, false, false, at(4000)), Some(DuckAction::Duck));
        assert_eq!(h.step(true, false, false, false, true, at(4100)), None);
        assert_eq!(h.step(true, false, false, false, true, at(5200)), Some(DuckAction::Restore));
    }

    #[test]
    fn alice_duck_disabled_never_ducks_and_restores_at_once() {
        let t0 = Instant::now();
        let mut h = AliceDuck::default();
        assert_eq!(h.step(false, true, true, false, false, t0), None);
        assert_eq!(h.step(false, true, true, false, false, t0 + Duration::from_millis(100)), None);
        assert_eq!(h.step(false, false, true, false, false, t0 + Duration::from_secs(3)), None);
        // настройку выключили, пока музыка приглушена: громкость возвращается сразу
        let mut h = AliceDuck::default();
        assert_eq!(h.step(true, true, true, false, false, t0), Some(DuckAction::Duck));
        assert_eq!(h.step(false, true, true, false, true, t0 + Duration::from_millis(100)), Some(DuckAction::Restore));
        // включили обратно в том же разговоре: заново не приглушаем до следующего
        assert_eq!(h.step(true, true, true, false, false, t0 + Duration::from_millis(200)), None);
    }

    #[test]
    fn alice_music_ducked_by_player_is_restored_after_talk() {
        let t0 = Instant::now();
        let mut h = AliceDuck::default();
        // плеер Джарвиса приглушил сам перед «Да?»: цикл второй раз не приглушает, но возвращает
        assert_eq!(h.step(true, true, true, false, true, t0), None);
        assert_eq!(h.step(true, false, true, false, true, t0 + Duration::from_millis(100)), None);
        assert_eq!(h.step(true, false, true, false, true, t0 + Duration::from_millis(1200)), Some(DuckAction::Restore));
    }

    #[test]
    fn alice_music_started_during_talk_is_left_alone() {
        let t0 = Instant::now();
        let mut h = AliceDuck::default();
        assert_eq!(h.step(true, true, false, false, false, t0), None);
        // «Джарвис, включи мою волну»: Алиса заиграла посреди разговора
        assert_eq!(h.step(true, true, true, false, false, t0 + Duration::from_millis(500)), None);
        assert_eq!(h.step(true, false, true, false, false, t0 + Duration::from_secs(3)), None);
        // играет музыка Джарвиса: её приглушает свой плеер, Master не трогаем
        let mut h = AliceDuck::default();
        assert_eq!(h.step(true, true, true, true, false, t0), None);
        // не удалось приглушить (другая колонка): возвращать нечего
        let mut h = AliceDuck::default();
        assert_eq!(h.step(true, true, true, false, false, t0), Some(DuckAction::Duck));
        assert_eq!(h.step(true, false, true, false, false, t0 + Duration::from_secs(3)), None);
    }

    #[test]
    fn parses_controls_without_catching_questions() {
        assert!(command("расскажи как перемотать фильм").is_none());
        // Источник звука меняет плагин колонки, а не команда «следующий трек».
        for text in [
            "Джарвис, переключи музыку на Spotify", "переключить музыку на спотифай", "переключи музыку на Яндекс Музыку",
            "переключи музыку на Алису", "переключись на Spotify", "режим Спотифай", "режим Яндекс",
            "музыку на Спотифай", "музыку на Яндекс", "вернись на Алису",
        ] {
            assert!(command(text).is_none() && parse_play_intent(text).is_none(), "{text}");
            assert!(!crate::multiroom::house::matches(text) && crate::led::lamp_voice(text).is_none(), "{text}");
        }
        for text in ["переключи музыку", "переключи музыку на следующую", "переключи музыку на другую",
            "переключи музыку на ютубе", "переключи трек", "переключи песню на Spotify"] {
            assert_eq!(command(text).unwrap().0, "next", "{text}");
        }
        assert_eq!(
            command("Джарвис, перемотай назад на 2 минуты 15 секунд")
                .unwrap()
                .1,
            json!({"delta":-135.0,"abs":false})
        );
        assert_eq!(
            command("перемотай на 2:05").unwrap().1,
            json!({"delta":125.0,"abs":true})
        );
        assert_eq!(command("перемотай на полминуты").unwrap().1["delta"], 30.0);
        assert_eq!(command("пауза").unwrap().0, "pause");
    }
    #[test]
    fn resets_state_on_exit() {
        let m = Music::default();
        m.event("music.state", json!({"active":true,"playing":true}));
        assert!(m.state().playing);
        m.event("exit", Value::Null);
        assert!(!m.state().active);
    }

    #[test]
    fn foreground_player_owns_controls() {
        let m = Music::default();
        m.alice.lock().unwrap().main_log(r#"event=track_start, payload={"id":"42"}"#);
        assert!(m.use_alice());
        m.event("music.state", json!({"playing":true,"active":true}));
        assert!(!m.use_alice());
        m.event("music.state", json!({"paused":true,"active":true}));
        assert!(m.use_alice());
        // Алису остановили последней: «продолжи» и «дальше» достаются ей, а не старой паузе плагина.
        tick();
        m.alice.lock().unwrap().media_log("[audio stream=42] pause (position 2000)");
        assert!(m.use_alice());
        // Предложенный плагином трек ждёт ответа «да» или «дальше».
        m.event("music.state", json!({"paused":true,"active":true,"proposal":true}));
        assert!(!m.use_alice());
    }

    /// Часы Windows не различают соседние мгновения.
    fn tick() {
        std::thread::sleep(Duration::from_millis(20));
    }

    #[test]
    fn last_paused_player_gets_the_commands() {
        let play = r#"event=track_start, payload={"id":"42"}"#;
        let pause = "[audio stream=42] pause (position 2000)";
        let m = Music::default();
        let own = |v: Value| m.event("music.state", v);
        let alice = |line: &str| {
            let mut a = m.alice.lock().unwrap();
            a.main_log(line);
            a.media_log(line);
        };
        // Сначала остановили Алису, потом плагин.
        alice(play);
        alice(pause);
        tick();
        own(json!({"playing":true,"active":true}));
        own(json!({"paused":true,"active":true}));
        assert!(!m.use_alice());
        // Повторы о старых паузах порядок не меняют, чьи бы они ни были.
        tick();
        alice("[audio stream=42] Notification: Paused");
        alice(r#"event=track_finished, payload={"id":"42","reason":"cancel"}"#);
        assert!(!m.use_alice());
        // Теперь наоборот: последней замолчала Алиса.
        alice(play);
        assert!(m.use_alice());
        alice(pause);
        assert!(m.use_alice());
        tick();
        own(json!({"paused":true,"active":true,"pos":5}));
        assert!(m.use_alice());
        // Плагин ещё готовит трек: он главнее чужой паузы.
        own(json!({"active":true}));
        assert!(!m.use_alice());
        own(json!({}));
        assert!(m.use_alice());
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn continue_leaves_the_plugin_alone_when_alice_was_paused_last() {
        let dir = std::env::temp_dir().join(format!("jarvis-last-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins/spotify");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            json!({"id":"spotify","name":"Spotify","version":"0.1.0","kind":"lua","category":"media",
                "main":"main.lua","provides":["music"]}).to_string(),
        ).unwrap();
        std::fs::write(pdir.join("main.lua"), r#"
            local s = {active=true, paused=true, cur={ID="1", Title="Трек"}}
            return { music = function(req)
                if req.op == "resume" then s.playing = true; s.paused = false
                elseif req.op == "pause" then s.playing = false; s.paused = true end
                return {state=s}
            end }
        "#).unwrap();
        std::fs::write(dir.join("plugins.json"), r#"{"spotify":{"enabled":true}}"#).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let m = Music::default();
        m.call(&host, "pause", Value::Null).await.unwrap();
        assert!(m.state().paused);
        tick();
        {
            let mut alice = m.alice.lock().unwrap();
            alice.main_log(r#"event=track_start, payload={"id":"42"}"#);
            alice.media_log("[audio stream=42] pause (position 2000)");
        }
        // Алисы рядом с тестами нет, поэтому сам ответ не важен: плагин должен молчать.
        for op in ["resume", "next", "prev"] {
            let _ = m.transport(&host, op, Value::Null).await;
            assert!(m.state().paused && !m.state().playing, "{op}");
        }
        for text in ["Джарвис, продолжи", "продолжить", "продолжить музыку", "дальше", "предыдущий трек"] {
            assert!(m.control(&host, text).await.is_some(), "{text}");
            assert!(m.state().paused && !m.state().playing, "{text}");
        }
        assert_eq!(m.control(&host, "что играет").await.unwrap(), "На паузе Яндекс Музыка.");
        // Плагин остановили позже: теперь продолжает он.
        m.call(&host, "resume", Value::Null).await.unwrap();
        tick();
        m.call(&host, "pause", Value::Null).await.unwrap();
        for text in ["Джарвис, продолжи", "продолжить"] {
            assert_eq!(m.control(&host, text).await.as_deref(), Some("Продолжаю."), "{text}");
            assert!(m.state().playing, "{text}");
            m.call(&host, "pause", Value::Null).await.unwrap();
        }
        m.transport(&host, "resume", Value::Null).await.unwrap();
        assert!(m.state().playing);
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn model_stop_words_stop_music_but_not_other_devices() {
        for word in ["выключить", "Выключи.", "выруби", "хватит", "выключить музыку", "выключи ютуб"] {
            assert_eq!(command(word).unwrap().0, "stop", "{word}");
        }
        assert_eq!(command("stop").unwrap().0, "pause");
        assert_eq!(command("стоп").unwrap().0, "pause");
        assert!(command("выключи свет").is_none());
        assert!(command("выключи телевизор").is_none());
        assert_eq!(command("выключи повтор").unwrap().0, "repeat");
        assert_eq!(command("pause").unwrap().0, "pause");
        assert_eq!(command("resume").unwrap().0, "resume");
        assert_eq!(command("next").unwrap().0, "next");
        assert_eq!(command("включи похожее").unwrap().0, "related");
    }

    #[test]
    fn repeat_voice_commands_toggle_on_and_off() {
        assert_eq!(command("поставь на повтор").unwrap().1, json!({"on": true}));
        assert_eq!(command("на репит").unwrap().1, json!({"on": true}));
        assert_eq!(command("включи повтор").unwrap().0, "repeat");
        assert_eq!(command("выключи повтор").unwrap().1, json!({"on": false}));
        assert_eq!(command("не повторяй").unwrap().1, json!({"on": false}));
        assert!(command("повтори что ты сказал").is_none());
    }

    #[test]
    fn like_voice_commands_toggle_like() {
        assert_eq!(command("лайк").unwrap(), ("like", json!({"liked": true}), "Поставил лайк."));
        assert_eq!(command("поставь лайк").unwrap(), ("like", json!({"liked": true}), "Поставил лайк."));
        assert_eq!(command("Джарвис, лайкни этот трек").unwrap().1, json!({"liked": true}));
        assert_eq!(command("убери лайк").unwrap(), ("like", json!({"liked": false}), "Убрал лайк."));
        assert_eq!(command("удали из понравившихся").unwrap().1, json!({"liked": false}));
        assert_eq!(command("дизлайк").unwrap(), ("dislike", Value::Null, "Поставил дизлайк."));
        assert_eq!(command("поставь дизлайк").unwrap(), ("dislike", Value::Null, "Поставил дизлайк."));
        assert_eq!(command("дизлайкни").unwrap(), ("dislike", Value::Null, "Поставил дизлайк."));
        assert_eq!(command("не нравится этот трек").unwrap(), ("dislike", Value::Null, "Поставил дизлайк."));
    }

    #[test]
    fn auto_close_after_music_only_triggers_for_single_intent_play() {
        assert_eq!(played_music_title("play_music", "Включил с YouTube: Сало.").as_deref(), Some("Сало"));
        assert_eq!(
            played_music_title("play_music", "Включил понравившиеся с YouTube: Сало.").as_deref(),
            Some("Сало")
        );
        assert_eq!(
            played_music_title("play_music", "Включил плейлист «Lo-Fi»: Сало.").as_deref(),
            Some("Сало")
        );
        assert_eq!(
            played_music_title("play_music", "Включил плейлист с YouTube: Сало.").as_deref(),
            Some("Сало")
        );
        assert_eq!(
            played_music_title("play_music", "Включил (Яндекс Музыка): Лавина.").as_deref(),
            Some("Лавина")
        );
        assert_eq!(
            played_music_title("play_music", "Включил Мою волну (Яндекс Музыка): Лавина.").as_deref(),
            Some("Лавина")
        );
        assert_eq!(
            played_music_title("play_music", "Включил Мою волну (Яндекс Музыка, Аня): Лавина.").as_deref(),
            Some("Лавина")
        );
        assert_eq!(
            played_music_title("play_music", "Включил (Яндекс Музыка, Дима): Лавина.").as_deref(),
            Some("Лавина")
        );
        assert_eq!(
            played_music_title("play_music", "Включил понравившиеся (Яндекс Музыка, Аня): Лавина.").as_deref(),
            Some("Лавина")
        );
        assert_eq!(
            played_music_title("play_music", "Включил плейлист «Дорога» (Аня): Лавина.").as_deref(),
            Some("Лавина")
        );
        assert_eq!(
            played_music_title("play_music", "Включил Мою волну: Лавина.").as_deref(),
            Some("Лавина")
        );
        assert_eq!(
            played_music_title("play_music", "Включил понравившиеся (VK Музыка): Трек.").as_deref(),
            Some("Трек")
        );
        assert_eq!(
            played_music_title("music_control", "Включил «Сало».").as_deref(),
            Some("Сало")
        );
        assert!(played_music_title("play_music", "В очереди: Сало.").is_none());
        assert!(
            played_music_title(
                "play_music",
                "Нашёл «Сало». Послушаем? Ролик ещё не включён."
            )
            .is_none()
        );
        assert!(played_music_title("play_music", "Не получилось: ошибка").is_none());
        assert!(played_music_title("music_control", "Пауза.").is_none());

        assert!(wants_keep_talking("Включи Сало и расскажи новости"));
        assert!(wants_keep_talking("Включи музыку?"));
        assert!(!wants_keep_talking("Включи на ютубе Сало"));

        let mut tr = MusicTurnTracker::default();
        tr.observe_tool("play_music", r#"{"query":"Сало"}"#, "Включил с YouTube: Сало.");
        assert!(tr.should_close("Включил трек «Сало» с YouTube."));
        assert!(!tr.should_close("Включил трек «Сало». Что ещё сделать?"));

        let mut tr_keep = MusicTurnTracker::default();
        tr_keep.observe_tool(
            "play_music",
            r#"{"query":"Сало","keep_talking":true}"#,
            "Включил с YouTube: Сало.",
        );
        assert!(!tr_keep.should_close("Включил Сало."));

        let mut tr_multi = MusicTurnTracker::default();
        tr_multi.observe_tool("play_music", r#"{"query":"Сало"}"#, "Включил с YouTube: Сало.");
        tr_multi.observe_tool("smart_home", r#"{"on":false}"#, "Готово.");
        assert!(!tr_multi.should_close("Включил Сало и выключил свет."));
    }

    #[test]
    fn parses_liked_and_playlist_voice_intents() {
        assert_eq!(
            parse_play_intent("Джарвис, включи мои лайки"),
            Some(PlayIntent::Liked { shuffle: false })
        );
        assert_eq!(
            parse_play_intent("включи понравившиеся треки вперемешку"),
            Some(PlayIntent::Liked { shuffle: true })
        );
        assert_eq!(
            parse_play_intent("Джарвис, включи мои лайки на ютубе"),
            Some(PlayIntent::Liked { shuffle: false })
        );
        assert_eq!(
            parse_play_intent("Джарвис, проиграй мои лайки на ютубе"),
            Some(PlayIntent::Liked { shuffle: false })
        );
        assert_eq!(
            parse_play_intent("Джарвис, поставь плейлист lo-fi"),
            Some(PlayIntent::Playlist {
                query: "lo fi".into(),
                shuffle: false
            })
        );
        assert_eq!(
            parse_play_intent("поставь мой плейлист в машину"),
            Some(PlayIntent::Playlist {
                query: "в машину".into(),
                shuffle: false
            })
        );
        assert_eq!(
            parse_play_intent("включи плейлист lo-fi на ютубе вперемешку"),
            Some(PlayIntent::Playlist {
                query: "lo fi".into(),
                shuffle: true
            })
        );

        assert!(parse_play_intent("поставь плейлист дня на яндекс музыке").is_none());
        assert!(parse_play_intent("включи мои лайки и расскажи новости").is_none());
        assert!(parse_play_intent("включи плейлист").is_none());
        assert!(parse_play_intent("включи плейлист на ютубе").is_none());

        assert_eq!(
            parse_query_intent("мои лайки"),
            Some(PlayIntent::Liked { shuffle: false })
        );
        assert_eq!(
            parse_query_intent("плейлист Synthwave"),
            Some(PlayIntent::Playlist {
                query: "synthwave".into(),
                shuffle: false
            })
        );

        for liked in [
            "моё любимое",
            "Моё любимое",
            "Мне нравится",
            "плейлист Мне нравится",
            "избранное",
            "мои любимые треки",
        ] {
            assert_eq!(
                parse_query_intent(liked),
                Some(PlayIntent::Liked { shuffle: false }),
                "{liked}"
            );
        }
        assert_eq!(
            parse_query_intent("плейлист «Моё любимое» вперемешку"),
            Some(PlayIntent::Liked { shuffle: true })
        );
        assert!(parse_query_intent("Елена Темникова Моё любимое").is_none());
        assert!(parse_query_intent("MOLLY Мне нравится").is_none());

        assert_eq!(
            parse_play_intent("Джарвис, включи плейлист Мне нравится"),
            Some(PlayIntent::Liked { shuffle: false })
        );
        assert_eq!(
            parse_play_intent("Jarvis, включи моё любимое"),
            Some(PlayIntent::Liked { shuffle: false })
        );
        assert_eq!(
            parse_play_intent_any_source("Jarvis, включи плейлист Мне нравится на Яндекс.Музыке"),
            Some(PlayIntent::Liked { shuffle: false })
        );
    }

    #[test]
    fn supports_generic_music_titles_source_hints_and_provider_isolation() {
        assert_eq!(
            played_music_title("play_music", "Включил (VK Музыка): Цой - Кукушка.").as_deref(),
            Some("Цой - Кукушка")
        );
        assert_eq!(
            played_music_title("play_music", "Включил понравившиеся (VK Музыка): Мой трек.").as_deref(),
            Some("Мой трек")
        );
        assert_eq!(
            played_music_title("play_music", "Включил плейлист (VK Музыка): Рок.").as_deref(),
            Some("Рок")
        );
        assert_eq!(
            played_music_title("play_music", "Включил: Простой трек.").as_deref(),
            Some("Простой трек")
        );

        let m = Music::default();
        m.event_from("youtube", "music.state", json!({"active":true,"playing":true,"status":"YouTube"}));
        assert_eq!(m.active_provider_id().as_deref(), Some("youtube"));
        // Idle state update from another provider must not clobber the active provider.
        m.event_from("vkpymusic", "music.state", json!({"active":false,"playing":false}));
        assert_eq!(m.active_provider_id().as_deref(), Some("youtube"));
        assert!(m.state().playing);
        // Exit of inactive provider is ignored; exit of active provider resets state.
        m.event_from("vkpymusic", "exit", Value::Null);
        assert!(m.state().active);
        m.event_from("youtube", "exit", Value::Null);
        assert!(!m.state().active);
        assert_eq!(m.active_provider_id(), None);
    }

    /// #424: Spotify включили с телефона, пока играла Яндекс Музыка, и звучали обе.
    #[test]
    fn source_started_by_itself_stops_the_playing_one() {
        let m = Music::default();
        let playing = |on: bool| json!({"active": true, "playing": on, "paused": !on});
        assert_eq!(m.event_from("yandex-music", "music.state", playing(true)), None);
        assert_eq!(m.event_from("spotify", "music.state", playing(true)).as_deref(), Some("yandex-music"));
        assert_eq!(m.event_from("spotify", "music.state", playing(true)), None);
        // Яндекс ещё не остановился: Spotify от его доклада не замолкает.
        assert_eq!(m.event_from("yandex-music", "music.state", playing(true)), None);
        assert_eq!(m.active_provider_id().as_deref(), Some("spotify"));
        // Остановился, а потом его снова включили.
        assert_eq!(m.event_from("yandex-music", "music.state", playing(false)), None);
        assert_eq!(m.event_from("yandex-music", "music.state", playing(true)).as_deref(), Some("spotify"));
        // «Стоп» не помог, и Spotify играет дальше: Яндекс от этого не замолкает, а Spotify останавливаем снова.
        m.left.lock().unwrap().as_mut().unwrap().1 = Instant::now().checked_sub(Duration::from_secs(6)).unwrap();
        assert_eq!(m.event_from("spotify", "music.state", playing(true)), None);
        assert_eq!(m.event_from("yandex-music", "music.state", playing(true)).as_deref(), Some("spotify"));
        // Играющему на паузе уступать нечего.
        let m = Music::default();
        m.event_from("yandex-music", "music.state", playing(false));
        assert_eq!(m.event_from("spotify", "music.state", playing(true)), None);
    }

    #[test]
    fn paused_source_does_not_replace_the_playing_one() {
        let m = Music::default();
        m.event_from("yandex-music", "music.state", json!({"active":true,"playing":true}));
        m.event_from("spotify", "music.state", json!({"active":true,"playing":false,"paused":true}));
        assert_eq!(m.active_provider_id().as_deref(), Some("yandex-music"));
        assert!(m.playing());
        // Заиграл сам — теперь главный он.
        m.event_from("spotify", "music.state", json!({"active":true,"playing":true}));
        assert_eq!(m.active_provider_id().as_deref(), Some("spotify"));
        // Прежний на паузе уступает и паузе другого источника.
        m.event_from("spotify", "music.state", json!({"active":true,"playing":false,"paused":true}));
        m.event_from("yandex-music", "music.state", json!({"active":true,"playing":false,"paused":true}));
        assert_eq!(m.active_provider_id().as_deref(), Some("yandex-music"));
    }

    /// Плейлист Spotify включили из его библиотеки, пока играла Яндекс Музыка: звучали обе.
    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn browsing_a_paused_source_does_not_hide_the_playing_one() {
        let dir = std::env::temp_dir().join(format!("jarvis-switch-{}", crate::settings::rand_hex(6)));
        let mut installed = json!({});
        for id in ["spotify", "yandex-music"] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            installed[id] = json!({"enabled":true});
            std::fs::write(
                pdir.join("plugin.json"),
                json!({"id":id,"name":id,"version":"0.1.0","kind":"lua","category":"media",
                    "main":"main.lua","provides":["music"]}).to_string(),
            ).unwrap();
            // Как Spotify: после «стоп» источник остаётся активным, но на паузе.
            std::fs::write(pdir.join("main.lua"), format!(r#"
                local s = {{active=false}}
                return {{ music = function(req)
                    if req.op:find("^play") then s = {{active=true, playing=true, cur={{ID="{id}"}}}}
                    elseif req.op == "stop" then s = {{active=true, playing=false, paused=true, cur={{ID="{id}"}}}} end
                    return {{state=s}}
                end }}
            "#)).unwrap();
        }
        std::fs::write(dir.join("plugins.json"), installed.to_string()).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let music = Music::default();
        let playing = async |id: &str| {
            let reply = host.music_provider(id).unwrap().runtime
                .request("music", json!({"op":"state","args":null}), Duration::from_secs(3)).await.unwrap();
            reply["state"]["playing"] == true
        };
        music.call_provider(&host, "spotify", "play_playlist", Value::Null).await.unwrap();
        music.call_provider(&host, "spotify", "stop", Value::Null).await.unwrap();
        music.call_provider(&host, "yandex-music", "play", Value::Null).await.unwrap();
        music.call_provider(&host, "spotify", "library", Value::Null).await.unwrap();
        assert_eq!(music.active_provider_id().as_deref(), Some("yandex-music"));
        assert!(music.playing());
        music.call_provider(&host, "spotify", "play_playlist", Value::Null).await.unwrap();
        assert!(playing("spotify").await);
        assert!(!playing("yandex-music").await, "прежний источник продолжает играть");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn volume_targets_follow_playback_without_changing_the_speaker() {
        use crate::speakervol::{Channel::{Music as Song, Voice}, ChannelVolume::{Step, Set}, VolumeAction::{Channel, StationStep, Mute}};
        let music = Music::default();
        let dir = std::env::temp_dir().join(format!("jarvis-volume-{}", crate::settings::rand_hex(6)));
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        assert_eq!(music.volume_action("тише"), Some(Channel(Step(Voice, -1))));
        music.event_from("demo", "music.state", json!({"active":true,"playing":true,"mixed":true}));
        assert_eq!(music.volume_action("сделай потише"), Some(Channel(Step(Song, -1))));
        assert_eq!(music.volume_action("говори тише"), Some(Channel(Step(Voice, -1))));
        assert_eq!(music.volume_action("громче на колонке"), Some(StationStep(1)));
        assert_eq!(music.volume_action("выключи звук"), Some(Mute(true)));
        music.event_from("demo", "music.state", json!({"active":true,"paused":true}));
        assert_eq!(music.volume_action("тише"), Some(Channel(Step(Voice, -1))));
        assert_eq!(music.volume_action("музыку погромче"), Some(Channel(Step(Song, 1))));
        let voice = store.voice_volume();
        for (action, expected) in [
            (Set(Song, 25), 25), (Step(Song, -1), 20), (Set(Song, 10), 10),
            (Step(Song, -1), 10), (Set(Song, 100), 100), (Step(Song, 1), 100),
        ] {
            assert_eq!(action.apply(&store).unwrap(), expected);
            assert_eq!(store.with(|s| s.music_volume), expected);
            assert_eq!(store.voice_volume(), voice);
        }
        store.update::<std::io::Error>(|s| {
            s.profiles[0].volume = 0;
            s.profiles.push(crate::settings::Profile { id: "second".into(), volume: 35, ..Default::default() });
            Ok(())
        }).unwrap();
        Set(Voice, 45).apply(&store).unwrap();
        assert_eq!(store.with(|s| (s.volume, s.profiles[0].volume)), (45, 0));
        store.set_dialog_profile(Some("second".into()));
        assert_eq!(Step(Voice, -1).apply(&store).unwrap(), 30);
        assert_eq!(Step(Song, -1).apply(&store).unwrap(), 95);
        let saved = crate::settings::Store::open(dir.join("settings.json")).unwrap().get();
        // При загрузке штатная миграция заполняет нулевой уровень общим.
        assert_eq!((saved.volume, saved.profiles[0].volume, saved.profiles[1].volume, saved.music_volume), (45, 45, 30, 95));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn music_gain_scales_with_user_volume_and_ducking() {
        assert!((music_gain(50, false) - 0.475).abs() < 1e-6);
        assert!((music_gain(100, false) - 0.95).abs() < 1e-6);
        assert!((music_gain(10, false) - 0.095).abs() < 1e-6);
        assert!((music_gain(0, false) - 0.095).abs() < 1e-6);
        assert!((music_gain(150, false) - 0.95).abs() < 1e-6);

        let d10 = music_gain(10, true);
        let d50 = music_gain(50, true);
        let d100 = music_gain(100, true);
        assert!(d10 < music_gain(10, false) && d10 <= MUSIC_DUCK_MAX_GAIN);
        assert!(d50 < music_gain(50, false) && d50 <= MUSIC_DUCK_MAX_GAIN);
        assert!(d100 < music_gain(100, false) && (d100 - MUSIC_DUCK_MAX_GAIN).abs() < 1e-6);
    }

    #[tokio::test]
    async fn allow_alice_music_blocks_explicit_third_party_source_hint() {
        let dir = std::env::temp_dir().join(format!("jarvis-malice-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins").join("soundcloud");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(
            pdir.join("plugin.json"),
            r#"{"id":"soundcloud","name":"SoundCloud","version":"0.1.0","kind":"lua","category":"media","main":"main.lua","provides":["music"]}"#,
        )
        .unwrap();
        std::fs::write(pdir.join("main.lua"), "return { music = function() return {} end }").unwrap();
        std::fs::write(dir.join("plugins.json"), r#"{"soundcloud":{"enabled":true}}"#).unwrap();

        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let providers = host.music_providers();
        assert!(providers.iter().any(|p| p.id == "soundcloud"), "{:?}", providers.iter().map(|p| &p.id).collect::<Vec<_>>());

        assert!(allow_alice_music(&providers, true, "включи музыку"));
        assert!(!allow_alice_music(&providers, true, "включи музыку на саундклауде"));
        assert!(!allow_alice_music(&providers, true, "включи музыку на soundcloud"));
        assert!(!allow_alice_music(&providers, false, "включи музыку"));
        assert_eq!(
            crate::fastcmd::alice_skill_for(
                "включи музыку на саундклауде",
                allow_alice_music(&providers, true, "включи музыку на саундклауде"),
            ),
            None
        );
        assert_eq!(
            crate::fastcmd::alice_skill_for(
                "включи музыку на soundcloud",
                allow_alice_music(&providers, true, "включи музыку на soundcloud"),
            ),
            None
        );
        assert!(
            crate::fastcmd::alice_skill_for(
                "включи музыку",
                allow_alice_music(&providers, true, "включи музыку"),
            )
            .is_some()
        );

        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn empty_play_uses_wave_then_youtube_then_plugin_default_and_preserves_a_pause() {
        let dir = std::env::temp_dir().join(format!("jarvis-start-{}", crate::settings::rand_hex(6)));
        let mut installed = json!({});
        for id in ["alpha", "youtube", "yandex-music"] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            installed[id] = json!({"enabled":true});
            std::fs::write(
                pdir.join("plugin.json"),
                json!({"id":id,"name":id,"version":"0.1.0","kind":"lua","category":"media",
                    "main":"main.lua","provides":["music"]}).to_string(),
            ).unwrap();
            // Each provider can start once. A second attempt models e.g. an expired subscription.
            std::fs::write(pdir.join("main.lua"), format!(r#"
                local used = false
                local s = {{}}
                return {{ music = function(req)
                    if req.op == "play" then
                        if used or req.args.autoplay ~= true then return {{error = "Нет доступа"}} end
                        used = true
                        local title = "{id}" == "alpha" and "Моя подборка" or req.args.query
                        s = {{active=true, playing=true, cur={{ID="{id}", Title=title}}}}
                    elseif req.op == "pause" then s.playing = false; s.paused = true
                    elseif req.op == "resume" then s.playing = true; s.paused = false
                    elseif req.op == "stop" then s = {{active=false}} end
                    return {{state=s}}
                end }}
            "#)).unwrap();
        }
        std::fs::write(dir.join("plugins.json"), installed.to_string()).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let music = Music::default();
        assert!(music.start_default(&host).await.is_err());
        host.load().await;
        music.start_default(&host).await.unwrap();
        assert_eq!(music.state().cur["Title"], "Моя волна");
        music.start_default(&host).await.unwrap();
        music.transport(&host, "pause", Value::Null).await.unwrap();
        assert!(music.state().paused);
        music.start_default(&host).await.unwrap();
        assert!(music.playing());
        assert_eq!(music.active_provider_id().as_deref(), Some("yandex-music"));
        music.transport(&host, "stop", Value::Null).await.unwrap();
        music.start_default(&host).await.unwrap();
        assert_eq!(music.active_provider_id().as_deref(), Some("youtube"));
        music.transport(&host, "stop", Value::Null).await.unwrap();
        music.start_default(&host).await.unwrap();
        assert_eq!(music.state().cur["Title"], "Моя подборка");
        music.transport(&host, "stop", Value::Null).await.unwrap();
        assert_eq!(music.start_default(&host).await.unwrap_err(), "Нет доступа");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn asking_about_the_queue_is_not_a_track_change() {
        for text in ["Что в очереди?", "Джарвис, что играет дальше?", "Какой следующий трек", "покажи очередь"] {
            assert_eq!(command(text).unwrap().0, "upcoming", "{text}");
        }
        assert_eq!(command("что играет").unwrap().0, "status");
        assert_ne!(command("следующий трек").unwrap().0, "upcoming");
        // Обычный разговор под музыку очередью не считаем.
        assert!(command("что дальше").is_none() && command("что будет дальше в этой истории").is_none());
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn queue_is_read_out_even_if_the_plugin_loads_it_late() {
        let dir = std::env::temp_dir().join(format!("jarvis-queue-{}", crate::settings::rand_hex(6)));
        let pdir = dir.join("plugins/spotify");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join("plugin.json"), json!({"id":"spotify","name":"Spotify","version":"0.1.0","kind":"lua",
            "category":"media","main":"main.lua","provides":["music"]}).to_string()).unwrap();
        std::fs::write(pdir.join("main.lua"), r#"
            local asked, full = 0, true
            return { music = function(req)
                if req.op == "play" then full = req.args.query == "Кино" asked = 0 end
                if req.op ~= "snapshot" then return {state={active=true, playing=true, cur={ID="a"}}} end
                asked = asked + 1
                if asked < 2 or not full then return {value={next={}}} end
                return {value={next={{Title="Спокойная ночь", Author="Kino"}, {Title=""}, {Title="Кукушка", Author="Kino"}}}}
            end }
        "#).unwrap();
        std::fs::write(dir.join("plugins.json"), r#"{"spotify":{"enabled":true}}"#).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let music = Music::default();
        assert!(music.control(&host, "что в очереди").await.is_none(), "музыка не играет");
        music.call(&host, "play", json!({"query": "Кино"})).await.unwrap();
        let answer = music.control(&host, "Джарвис, что в очереди?").await.unwrap();
        assert!(answer.starts_with("Дальше: ") && answer.contains("Спокойная ночь") && answer.contains("; ") && answer.contains("Кукушка"), "{answer}");
        assert!(music.playing());
        music.call(&host, "play", json!({"query": "один трек"})).await.unwrap();
        assert_eq!(music.control(&host, "что в очереди").await.unwrap(), "Дальше ничего не стоит: очередь пуста.");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn distinguishes_shuffled_playback_from_shuffling_the_current_queue() {
        let start = "Джарвис, включи музыку с перемешиванием";
        assert!(plain_music_query(start));
        assert!(command(start).is_none());
        assert_eq!(parse_play_intent("поставь плейлист Джаз с перемешиванием"),
            Some(PlayIntent::Playlist { query: "джаз".into(), shuffle: true }));
        assert_eq!(parse_play_intent("включи мои лайки с перемешиванием"),
            Some(PlayIntent::Liked { shuffle: true }));
        assert_eq!(split_shuffle_suffix("https://www.youtube.com/playlist?list=PLxY с перемешиванием."),
            ("https://www.youtube.com/playlist?list=PLxY", true));
        assert_eq!(command("Джарвис, включи перемешивание").unwrap().0, "shuffle");
    }

    #[test]
    fn waits_for_the_object_of_a_voice_stop_verb() {
        assert!(unfinished_stop("Джарвис, выключи"));
        assert!(unfinished_stop("Выключи, отключи"));
        assert!(!unfinished_stop("Стоп"));
        assert!(!unfinished_stop("Выключи музыку"));
        let text = "Выключи, отключи перемешивание";
        assert!(!unfinished_stop(text));
        let (op, args, _) = command(text).unwrap();
        assert_eq!((op, args), ("shuffle", json!({"on": false})));
    }

    #[test]
    fn plain_music_and_wave_queries() {
        for text in ["музыка", "включи музыку", "занимаюсь. Включи музыку.", "Джарвис, включи мне какую-нибудь музыку, пожалуйста"] {
            assert!(plain_music_query(text), "{text}");
        }
        for text in ["", "включи", "включи музыку для сна", "музыка нас связала", "включи музыку на ютубе", "включи мою волну"] {
            assert!(!plain_music_query(text), "{text}");
        }
        assert!(wave_query("моя волна") && wave_query("Включи мою волну"));
        assert!(!wave_query("моя волна кино"));
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn main_source_wins_over_a_paused_one() {
        let dir = std::env::temp_dir().join(format!("jarvis-main-{}", crate::settings::rand_hex(6)));
        let mut installed = json!({});
        for id in ["youtube", "yandex-music"] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            installed[id] = json!({"enabled":true});
            std::fs::write(
                pdir.join("plugin.json"),
                json!({"id":id,"name":id,"version":"0.1.0","kind":"lua","category":"media",
                    "main":"main.lua","provides":["music"]}).to_string(),
            ).unwrap();
            std::fs::write(pdir.join("main.lua"), format!(r#"
                local s = {{}}
                return {{ music = function(req)
                    local op = req.op
                    if op == "play" or op == "play_liked" or op == "play_playlist" then
                        s = {{active=true, playing=true, cur={{ID="{id}", Title=req.args.query or op}}}}
                        return {{state=s, value={{ID="{id}", Title=s.cur.Title}}}}
                    elseif op == "enqueue" then return {{state=s, value={{ID="{id}", Title="{id}"}}}}
                    elseif op == "pause" then s.playing = false; s.paused = true
                    elseif op == "stop" then s = {{active=false}} end
                    return {{state=s}}
                end }}
            "#)).unwrap();
        }
        std::fs::write(dir.join("plugins.json"), installed.to_string()).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let music = Music::default();
        let main = Arc::new(Mutex::new("youtube".to_string()));
        {
            let main = main.clone();
            music.set_preferred_source(Box::new(move || main.lock().unwrap().clone()));
        }
        let played = |m: &Music| (m.active_provider_id().unwrap(), m.state().cur["Title"].as_str().unwrap().to_string());
        let hits = ("youtube".to_string(), "Популярные музыкальные хиты".to_string());
        // «Моя волна» есть только в Яндекс Музыке, поэтому названная прямо идёт туда.
        for query in ["музыка", "Кино", "мои лайки", "плейлист В дорогу"] {
            music.play(&host, "моя волна", false).await;
            assert_eq!(played(&music), ("yandex-music".into(), "моя волна".into()));
            music.transport(&host, "pause", Value::Null).await.unwrap();
            // Очередь остаётся за тем, чей трек стоит на паузе.
            assert!(music.play(&host, "Кино", true).await.contains("yandex-music"));
            music.play(&host, query, false).await;
            assert_eq!(music.active_provider_id().as_deref(), Some("youtube"), "{query}");
        }
        music.play(&host, "включи музыку", false).await;
        assert_eq!(played(&music), hits);
        // Просто «включи музыку»: паузу основного источника продолжаем, чужую нет.
        music.transport(&host, "pause", Value::Null).await.unwrap();
        music.start_default(&host).await.unwrap();
        assert_eq!(music.active_provider_id().as_deref(), Some("youtube"));
        music.play(&host, "моя волна", false).await;
        music.transport(&host, "pause", Value::Null).await.unwrap();
        music.start_default(&host).await.unwrap();
        assert_eq!(played(&music), hits);
        // В YouTube «Моей волны» нет: вместо поиска по этим словам играет подборка.
        music.play_with_source(&host, "моя волна", Some("youtube"), false).await;
        assert_eq!(played(&music), hits);
        // Удалённый основной источник не мешает: дальше решает прежний порядок.
        *main.lock().unwrap() = "gone".into();
        music.play(&host, "Кино", false).await;
        assert_eq!(music.active_provider_id().as_deref(), Some("youtube"));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn yandex_music_aliases_matching_and_default_preference() {
        let dir = std::env::temp_dir().join(format!("jarvis-ym-{}", crate::settings::rand_hex(6)));
        for (id, name) in [("youtube", "YouTube"), ("yandex-music", "Яндекс Музыка")] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(
                pdir.join("plugin.json"),
                json!({
                    "id": id,
                    "name": name,
                    "version": "0.1.0",
                    "kind": "lua",
                    "category": "media",
                    "main": "main.lua",
                    "provides": ["music"],
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(pdir.join("main.lua"), "return { music = function() return {} end }").unwrap();
        }
        std::fs::write(
            dir.join("plugins.json"),
            r#"{"youtube":{"enabled":true},"yandex-music":{"enabled":true}}"#,
        )
        .unwrap();

        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let providers = host.music_providers();
        let ym = providers.iter().find(|p| p.id == "yandex-music").unwrap();

        assert_eq!(
            match_source_hint(&providers, "включи трек на яндекс музыке").as_deref(),
            Some("yandex-music")
        );
        assert_eq!(
            match_source_hint(&providers, "включи мою волну через яндекс музыку").as_deref(),
            Some("yandex-music")
        );
        assert_eq!(
            match_source_hint(&providers, "включи на ютубе").as_deref(),
            Some("youtube")
        );
        assert_eq!(
            strip_source_phrases("включи плейлист дня на яндекс музыке", &providers),
            "включи плейлист дня"
        );
        assert!(matches_requested_source(ym, "Яндекс Музыка"));
        assert!(matches_requested_source(ym, "ямузыка"));
        assert!(matches_requested_source(ym, "yandex"));

        let music = Music::default();
        assert_eq!(music.resolve_provider(&host, None).unwrap().id, "yandex-music");
        assert_eq!(music.resolve_provider(&host, Some("youtube")).unwrap().id, "youtube");
        assert_eq!(music.resolve_provider(&host, Some("яндекс")).unwrap().id, "yandex-music");

        let mut providers = host.music_providers();
        assert_eq!(default_provider(providers.clone(), "youtube").id, "youtube");
        assert_eq!(default_provider(providers.clone(), "").id, "yandex-music");
        assert_eq!(default_provider(providers.clone(), "alice").id, "yandex-music");
        // Без явного выбора неподключённый источник пропускается, но явный выбор пользователя (например ВК) всегда уважается.
        providers.iter_mut().filter(|p| p.id == "yandex-music").for_each(|p| p.ready = false);
        assert_eq!(default_provider(providers.clone(), "").id, "youtube");
        assert_eq!(default_provider(providers.clone(), "yandex-music").id, "yandex-music");
        let mut with_vk = providers.clone();
        with_vk.push(MusicProvider {
            id: "vk-music".into(),
            name: "VK Музыка".into(),
            pushes_state: false,
            ready: false,
            hidden: false,
            runtime: providers[0].runtime.clone(),
        });
        assert_eq!(default_provider(with_vk, "vk-music").id, "vk-music");

        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn passive_music_provider_is_hidden_from_sources_but_active_when_playing() {
        let dir = std::env::temp_dir().join(format!("jarvis-hidden-music-{}", crate::settings::rand_hex(6)));
        for (id, name, category, types) in [
            ("audio-bridge", "Аудиомост", "system", json!(["other", "widget"])),
            ("radio", "Радио", "media", json!(["other"])),
        ] {
            let pdir = dir.join("plugins").join(id);
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(
                pdir.join("plugin.json"),
                json!({
                    "id": id,
                    "name": name,
                    "version": "0.6.0",
                    "description": name,
                    "kind": "lua",
                    "category": category,
                    "types": types,
                    "music_receiver": id == "audio-bridge",
                    "main": "main.lua",
                    "provides": ["music"],
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(
                pdir.join("main.lua"),
                "return { music = function() return { value = { playing = true } } end }",
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("plugins.json"),
            r#"{"audio-bridge":{"enabled":true},"radio":{"enabled":true}}"#,
        )
        .unwrap();

        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;

        let visible: Vec<_> = host.music_providers().into_iter().map(|p| p.id).collect();
        assert_eq!(visible, vec!["radio"]);
        assert!(host.music_provider("audio-bridge").is_some_and(|p| p.hidden));

        let music = Music::default();
        assert_eq!(music.resolve_provider(&host, None).unwrap().id, "radio");

        music.event_from("audio-bridge", "music.state", json!({
            "playing": true,
            "active": true,
            "cur": {"ID": "bridge:pc", "Title": "Звук с ПК", "Author": "Аудиомост"}
        }));
        assert_eq!(music.resolve_provider(&host, None).unwrap().id, "audio-bridge");
        assert_eq!(music.resolve_start(&host, None, false).unwrap().id, "radio");
        assert!(music.resolve_start(&host, Some("audio-bridge"), false).is_err());

        let snap = music.snapshot(&host).await;
        assert_eq!(snap["source"], "audio-bridge");
        let source_ids: Vec<&str> = snap["sources"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert_eq!(source_ids, vec!["radio"]);

        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn format_related_reply_normalizes_bare_titles_and_objects() {
        let bare = format_related_reply(json!("Killer, Baby"), false, "");
        assert_eq!(bare, "Включил «Killer, Baby».");

        let mut tr = MusicTurnTracker::default();
        tr.observe_tool("music_control", r#"{"command":"следующее"}"#, &bare);
        assert!(tr.should_close("Включил."));

        assert_eq!(
            format_related_reply(json!({"Title": "Track"}), false, ""),
            "Включил «Track»."
        );
        assert_eq!(
            format_related_reply(json!("Нашёл «Ролик». Послушаем?"), true, ""),
            "Нашёл «Ролик». Послушаем?"
        );
        assert_eq!(
            format_related_reply(json!("Остановлено."), false, ""),
            "Остановлено."
        );
        assert_eq!(
            format_related_reply(json!("Включил «Уже»."), false, ""),
            "Включил «Уже»."
        );
    }

    #[test]
    fn transport_prefixes_do_not_hijack_profile_or_general_requests() {
        for phrase in [
            "переключи",
            "переключи пожалуйста",
            "переключи трек",
            "переключи песню",
            "переключи на следующую",
            "переключи на другой трек",
            "дальше",
            "следующий",
            "следующий трек",
            "следующее",
            "пропусти трек",
        ] {
            assert_eq!(command(phrase).map(|(op, _, _)| op), Some("next"), "{phrase}");
        }
        assert_eq!(command("сначала").map(|(op, _, _)| op), Some("seek"));
        assert_eq!(command("продолжи").map(|(op, _, _)| op), Some("resume"));
        assert_eq!(command("продолжить").map(|(op, _, _)| op), Some("resume"));
        assert_eq!(command("продолжить музыку").map(|(op, _, _)| op), Some("resume"));
        assert_eq!(command("продолжить рассказ"), None);
        assert_eq!(command("продолжи музыку").map(|(op, _, _)| op), Some("resume"));

        for non_music in [
            "переключи на аниме тян",
            "переключись на аниме тян",
            "переключи свет в зале",
            "переключи режим пылесоса",
            "дальше расскажи про историю",
            "следующий вопрос",
            "сначала включи свет",
            "продолжи рассказ",
            "Стоп-кран в машине какого цвета?",
            "Стоп-кран в самолёте какого цвета",
            "Стоп, кран в машине какого цвета?",
            "Стоп-сигнал не работает",
            "Пауза в музыке называется фермата?",
            "Приостановка работы сервиса",
        ] {
            assert!(command(non_music).is_none(), "must NOT treat as music control: {non_music}");
        }

        for pause_phrase in [
            "пауза",
            "Стоп.",
            "Джарвис, стоп",
            "Стоп, музыка",
            "стоп трек",
            "на паузу",
            "поставь на паузу",
            "останови музыку",
            "приостанови",
            "приостанови музыку",
            "приостановить воспроизведение",
            "пауза через 2 минуты",
            "стоп через 10 минут",
            "пауза в 23:00",
            "пауза после этой песни",
        ] {
            assert_eq!(command(pause_phrase).map(|(op, _, _)| op), Some("pause"), "{pause_phrase}");
        }
    }

    #[test]
    fn paused_recently_expires_without_refreshing_on_heartbeats() {
        let music = Music::default();
        assert!(!music.paused_recently());

        let paused_state = Remote {
            playing: false,
            active: true,
            paused: true,
            ..Default::default()
        };
        music.set_remote(paused_state.clone());
        assert!(music.paused_recently());
        let first_at = *music.paused_at.lock().unwrap();
        assert!(first_at.is_some());

        std::thread::sleep(Duration::from_millis(15));
        music.set_remote(paused_state);
        assert_eq!(*music.paused_at.lock().unwrap(), first_at);

        *music.paused_at.lock().unwrap() = Some(Instant::now() - Duration::from_secs(301));
        assert!(music.state().paused);
        assert!(!music.paused_recently());

        music.set_remote(Remote {
            playing: true,
            active: true,
            paused: false,
            ..Default::default()
        });
        assert!(music.paused_at.lock().unwrap().is_none());
        assert!(!music.paused_recently());
    }

    #[test]
    fn youtube_shorts_selection_keeps_only_distinct_shorts_in_search_order() {
        let items = json!({"items": [
            {"ID": "not_a_short"},
            {"ID": "invalid", "is_short": true},
            {"ID": "valid_short", "Title": "Первый", "is_short": true},
            {"ID": "valid_short", "is_short": true},
            {"ID": "other_short", "is_short": true}
        ]});
        let tracks = youtube_short_selection(&items);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0]["ID"], "valid_short");
        assert_eq!(tracks[0]["Title"], "Первый");
        assert_eq!(tracks[1]["ID"], "other_short");
        assert!(youtube_short_selection(&json!({"items": []})).is_empty());
    }

    #[test]
    fn parse_alarm_stream_url_supports_youtube_and_yandex_links() {
        let yt_short = parse_alarm_stream_url("https://youtu.be/dQw4w9WgXcQ?t=43").unwrap();
        assert_eq!(yt_short.provider_id, "youtube");
        assert_eq!(yt_short.op, "play_id");
        assert_eq!(yt_short.args, json!({"id": "dQw4w9WgXcQ"}));
        assert_eq!(yt_short.canonical_url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");

        let yt_music = parse_alarm_stream_url("https://music.youtube.com/watch?v=dQw4w9WgXcQ&si=abc").unwrap();
        assert_eq!(yt_music.provider_id, "youtube");
        assert_eq!(yt_music.op, "play_id");
        assert_eq!(yt_music.canonical_url, "https://music.youtube.com/watch?v=dQw4w9WgXcQ");

        let yt_shorts = parse_alarm_stream_url("youtube.com/shorts/dQw4w9WgXcQ").unwrap();
        assert_eq!(yt_shorts.op, "play_id");
        assert_eq!(yt_shorts.args, json!({"id": "dQw4w9WgXcQ"}));

        let yt_live = parse_alarm_stream_url("https://www.youtube.com/live/dQw4w9WgXcQ").unwrap();
        assert_eq!(yt_live.op, "play_id");
        assert_eq!(yt_live.args, json!({"id": "dQw4w9WgXcQ"}));

        let yt_pl = parse_alarm_stream_url("https://www.youtube.com/playlist?list=PL1234567890").unwrap();
        assert_eq!(yt_pl.provider_id, "youtube");
        assert_eq!(yt_pl.op, "play_playlist");
        assert_eq!(yt_pl.args, json!({"id": "PL1234567890"}));
        assert_eq!(yt_pl.canonical_url, "https://www.youtube.com/playlist?list=PL1234567890");

        let ym_album_track = parse_alarm_stream_url("https://music.yandex.ru/album/12345/track/67890?from=serp").unwrap();
        assert_eq!(ym_album_track.provider_id, "yandex-music");
        assert_eq!(ym_album_track.op, "play_id");
        assert_eq!(ym_album_track.args, json!({"id": "67890"}));
        assert_eq!(ym_album_track.canonical_url, "https://music.yandex.ru/album/12345/track/67890");

        let ym_track = parse_alarm_stream_url("https://music.yandex.com/track/67890").unwrap();
        assert_eq!(ym_track.provider_id, "yandex-music");
        assert_eq!(ym_track.op, "play_id");
        assert_eq!(ym_track.args, json!({"id": "67890"}));
        assert_eq!(ym_track.canonical_url, "https://music.yandex.ru/track/67890");

        let ym_album = parse_alarm_stream_url("https://music.yandex.ru/album/12345").unwrap();
        assert_eq!(ym_album.provider_id, "yandex-music");
        assert_eq!(ym_album.op, "play_album");
        assert_eq!(ym_album.args, json!({"id": "12345"}));
        assert_eq!(ym_album.canonical_url, "https://music.yandex.ru/album/12345");

        let ym_user_pl = parse_alarm_stream_url("https://music.yandex.ru/users/yamusic-daily/playlists/1003").unwrap();
        assert_eq!(ym_user_pl.provider_id, "yandex-music");
        assert_eq!(ym_user_pl.op, "play_playlist");
        assert_eq!(ym_user_pl.args, json!({"owner": "yamusic-daily", "kind": "1003"}));
        assert_eq!(ym_user_pl.canonical_url, "https://music.yandex.ru/users/yamusic-daily/playlists/1003");

        let ym_uuid_pl = parse_alarm_stream_url("https://music.yandex.ru/playlists/lk.ab12cd34-ef56").unwrap();
        assert_eq!(ym_uuid_pl.provider_id, "yandex-music");
        assert_eq!(ym_uuid_pl.op, "play_playlist");
        assert_eq!(ym_uuid_pl.args, json!({"uuid": "lk.ab12cd34-ef56"}));
        assert_eq!(ym_uuid_pl.canonical_url, "https://music.yandex.ru/playlists/lk.ab12cd34-ef56");

        assert!(parse_alarm_stream_url("").is_err());
        assert!(parse_alarm_stream_url("https://user:pass@youtube.com/watch?v=dQw4w9WgXcQ").is_err());
        assert!(parse_alarm_stream_url("ftp://youtube.com/watch?v=dQw4w9WgXcQ").is_err());
        assert!(parse_alarm_stream_url("https://example.com/song.mp3").is_err());
        assert!(parse_alarm_stream_url("https://youtube.com/watch?v=bad").is_err());
        assert!(parse_alarm_stream_url("https://music.yandex.ru/artist/123").is_err());
    }

    #[test]
    fn recognizes_set_current_track_as_alarm_phrases() {
        for phrase in [
            "Джарвис, поставь эту песню на будильник",
            "поставь этот трек на стандарт как будильник",
            "поставь эту музыку на будильник по умолчанию",
            "сделай эту песню будильником",
            "установи текущий трек на будильник",
            "поставь это на будильник",
            "поставь песню которая сейчас играет на будильник",
        ] {
            assert!(is_set_current_track_as_alarm(phrase), "{phrase}");
        }
        for other in [
            "поставь будильник на 7 утра",
            "поставь будильник на восемь часов",
            "поставь таймер на 5 минут",
            "включи эту песню",
            "поставь следующую песню",
            "выключи будильник",
            "какая песня стоит на будильнике",
        ] {
            assert!(!is_set_current_track_as_alarm(other), "{other}");
        }
    }

    #[test]
    fn alarm_stream_from_track_supports_youtube_and_yandex_and_rejects_others() {
        let yt = json!({"ID": "dQw4w9WgXcQ", "Title": "Never Gonna Give You Up", "Author": "Rick Astley"});
        let (url, name) = alarm_stream_from_track(Some("youtube"), &yt).unwrap();
        assert_eq!(url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(name, "Rick Astley — Never Gonna Give You Up");

        let ym = json!({
            "ID": "67890",
            "Title": "Группа крови",
            "Author": "КИНО",
            "Url": "https://music.yandex.ru/album/12345/track/67890"
        });
        let (ym_url, ym_name) = alarm_stream_from_track(Some("yandex-music"), &ym).unwrap();
        assert_eq!(ym_url, "https://music.yandex.ru/album/12345/track/67890");
        assert_eq!(ym_name, "КИНО — Группа крови");

        let sc = json!({"ID": "999", "Title": "Track"});
        assert!(alarm_stream_from_track(Some("soundcloud"), &sc).is_err());
        assert!(alarm_stream_from_track(Some("youtube"), &json!({})).is_err());
    }

    #[tokio::test]
    async fn set_current_track_as_default_alarm_updates_store_and_clears_custom_file() {
        let dir = std::env::temp_dir().join(format!("jarvis-alarm-track-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let music = Music::default();
        std::fs::write(dir.join("alarm-sound.bin"), b"RIFF").unwrap();
        music.event_from(
            "youtube",
            "music.state",
            json!({
                "playing": true,
                "active": true,
                "cur": {"ID": "dQw4w9WgXcQ", "Title": "Never Gonna Give You Up", "Author": "Rick Astley"}
            }),
        );

        let access = crate::plugins::dialog_access::PromptAccess::new(&host, "removed", Default::default());
        let refused = PROMPT_ACCESS.scope(access, set_current_track_as_default_alarm(&music, &host, &store, &dir)).await;
        assert!(refused.contains("отозвано"), "{refused}");
        assert!(store.get().alarm_stream_url.is_empty() && crate::sounds::has_custom_alarm_sound(&dir));

        let reply = set_current_track_as_default_alarm(&music, &host, &store, &dir).await;
        assert_eq!(reply, "Поставил «Rick Astley — Never Gonna Give You Up» на будильник по умолчанию.");
        assert_eq!(store.get().alarm_stream_url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert!(!crate::sounds::has_custom_alarm_sound(&dir));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn seek_without_back_always_moves_forward_and_supports_skip_duration() {
        for phrase in [
            "перемотай на 10 секунд",
            "Джарвис, перемотай на 10 секунд",
            "промотай на 10 секунд",
            "перемотай вперёд на 10 секунд",
            "пропусти 10 секунд",
        ] {
            let (op, args, _) = command(phrase).expect(phrase);
            assert_eq!(op, "seek", "{phrase}");
            assert_eq!(args["delta"], 10.0, "{phrase}");
            assert_eq!(args["abs"], false, "{phrase}");
        }
        assert_eq!(command("перемотай на минуту").unwrap().1, json!({"delta": 60.0, "abs": false}));
        assert_eq!(command("перемотай назад на 10 секунд").unwrap().1, json!({"delta": -10.0, "abs": false}));
        assert_eq!(command("отмотай на 15 секунд").unwrap().1, json!({"delta": -15.0, "abs": false}));
        // «пропусти» без длительности не уходит в seek
        assert_eq!(command("пропусти трек").unwrap().0, "next");
    }

    #[test]
    fn provider_likes_preserve_ids_and_require_explicit_support() {
        assert_eq!(snapshot_likes(&json!({"liked_ids":[7]})), Value::Null);
        assert_eq!(snapshot_likes(&json!({"can_like":true, "liked_ids":[7,"07",null]})),
            json!({"ids":["7","07"]}));
    }

    #[test]
    fn merge_histories_combines_and_deduplicates_sources_chronologically() {
        let ledger = vec![RecentEntry {
            source: "soundcloud".into(),
            source_name: "SoundCloud".into(),
            track: json!({"ID": "sc-1", "Title": "SC Track", "Author": "Artist"}),
            updated_ms: 1_900_000_020_000,
        }];
        let providers = vec![
            (
                "youtube".into(),
                "YouTube".into(),
                vec![
                    json!({"ID": "yt-old", "Title": "YT Old", "Updated": "2026-12-08T10:00:00Z"}),
                    json!({"ID": "dQw4w9WgXcQ", "Title": "YT New", "Updated": "2026-12-09T18:20:00Z"}),
                ],
            ),
            (
                "yandex-music".into(),
                "Яндекс Музыка".into(),
                vec![
                    json!({"ID": "1001", "Title": "YM Fresh", "Author": "Кино", "Updated": 1_900_000_050_000_i64}),
                    json!({"ID": "1002", "Title": "YM Legacy", "Author": "Ария"}),
                ],
            ),
        ];

        let merged = merge_histories(&ledger, &providers, 30);
        assert_eq!(merged.len(), 5);
        assert_eq!(merged[0]["ID"], "1001");
        assert_eq!(merged[0]["source"], "yandex-music");
        assert_eq!(merged[0]["source_name"], "Яндекс Музыка");
        assert_eq!(merged[1]["ID"], "sc-1");
        assert_eq!(merged[1]["source"], "soundcloud");
        assert_eq!(merged[2]["ID"], "dQw4w9WgXcQ");
        assert_eq!(merged[2]["source"], "youtube");
        assert_eq!(merged[3]["ID"], "yt-old");
        assert_eq!(merged[4]["ID"], "1002");
        assert_eq!(merged[4]["source"], "yandex-music");
    }

    #[test]
    fn voice_pause_needs_real_status_and_honors_pcm_release() {
        let mut reply = json!({"state":{"playing":false, "active":true, "paused":true, "cur":{"ID":"t1"}}});
        assert!(voice_pause_ack(&json!({"ok":true}), "t1").is_none());
        assert!(voice_pause_ack(&reply, "t2").is_none());
        assert!(voice_pause_ack(&reply, "t1").is_some());
        reply["state"]["pcm_released"] = false.into();
        assert!(voice_pause_ack(&reply, "t1").is_none());
        reply["state"]["pcm_released"] = true.into();
        assert!(voice_pause_ack(&reply, "t1").is_some());
        reply["state"]["playing"] = true.into();
        assert!(voice_pause_ack(&reply, "t1").is_none());
    }

    #[test]
    fn voice_pause_token_invalidated_by_user_transport_or_track_change() {
        let m = Music::default();
        *m.active_provider.lock().unwrap() = Some("vkpymusic".into());
        m.set_remote(Remote {
            playing: true,
            active: true,
            paused: false,
            cur: json!({"ID": "trk-1", "Title": "One"}),
            ..Default::default()
        });
        let seq0 = m.transport_seq.load(Ordering::Acquire);
        let tok = VoicePauseToken { provider: "vkpymusic".into(), track_id: "trk-1".into(), seq: seq0 };
        *m.voice_pause.lock().unwrap() = Some(tok.clone());
        m.set_remote(Remote { active: true, paused: true, cur: json!({"ID":"trk-1"}), ..Default::default() });
        assert_eq!(m.step_channel(), Some(crate::speakervol::Channel::Music));

        // User stops/pauses -> seq bumps and token clears
        let seq1 = m.bump_transport_seq();
        assert!(seq1 > seq0);
        assert!(m.voice_pause.lock().unwrap().is_none());
        assert_eq!(m.step_channel(), Some(crate::speakervol::Channel::Voice));

        // Re-arm token, then simulate plugin reporting another track
        *m.voice_pause.lock().unwrap() = Some(VoicePauseToken { provider: "vkpymusic".into(), track_id: "trk-1".into(), seq: seq1 });
        m.event_from("vkpymusic", "music.state", json!({
            "playing": false, "active": true, "paused": true,
            "cur": {"ID": "trk-2", "Title": "Two"}
        }));
        assert!(m.voice_pause.lock().unwrap().is_none());
    }

    #[test]
    fn a_stream_without_length_is_live() {
        let radio = json!({"playing": true, "paused": false, "pos": 42.0, "dur": 0, "track": {"ID": "r", "Title": "Радио", "Duration": 0}});
        let with = |patch: Value| {
            let mut state = radio.clone();
            for (key, value) in patch.as_object().unwrap() { state[key.as_str()] = value.clone(); }
            live_stream(&state)
        };
        assert!(with(json!({})));
        // На паузе эфир остаётся эфиром, хотя счёт начнётся заново.
        assert!(with(json!({"playing": false, "paused": true, "pos": 0})));
        assert!(!with(json!({"playing": false})), "ничего не играет");
        // Песня ещё открывается: длина вот-вот появится.
        assert!(!with(json!({"pos": 1.0})) && !with(json!({"loading": true})));
        assert!(!with(json!({"dur": 210})) && !with(json!({"track": {"Duration": 210}})) && !with(json!({"track": {"duration": "3:30"}})));
        // Плагин длину не сообщает вовсе (AirPlay): это ещё не радио.
        assert!(!live_stream(&json!({"playing": true, "pos": 42.0, "track": {"ID": "a"}})));
        // Слово плагина важнее догадки.
        assert!(!with(json!({"live": false})) && with(json!({"live": true, "pos": 0.0, "dur": 3600})));
    }

    #[test]
    fn stale_player_state_does_not_freeze_track_time_on_the_display() {
        // Плагин перестал сообщать о себе: 00:23 так и висело на часах вместо времени.
        let m = Music::default();
        m.set_remote(Remote { playing: true, active: true, cur: json!({"ID": "t1"}), pos: 18.0, dur: Some(200.0), ..Default::default() });
        let age = |s: u64| *m.remote_at.lock().unwrap() = Instant::now().checked_sub(Duration::from_secs(s));
        age(12);
        assert!(m.playing_progress().is_some());
        age(21);
        assert!(m.playing_progress().is_none());
    }

    #[test]
    fn playing_progress_reads_remote_book_fields_and_falls_back_to_track_duration() {
        let m = Music::default();
        assert!(m.playing_progress().is_none());

        // Обычный плагин без dur/total_*/chapter: длительность берётся из cur.Duration.
        m.set_remote(Remote {
            playing: true,
            active: true,
            cur: json!({"ID": "t1", "Title": "Track", "Duration": 210}),
            pos: 45.0,
            ..Default::default()
        });
        let p = m.playing_progress().unwrap();
        assert!((p.pos - 45.0).abs() < 1.0);
        assert_eq!(p.dur, 210.0);
        assert!(p.total_pos.is_none() && p.total_dur.is_none() && p.chapter.is_none() && p.chapters.is_none());

        // Плагин аудиокниг передаёт общий прогресс, номер главы и своё переопределение экрана.
        m.event_from("knigavuhe", "music.state", json!({
            "playing": true,
            "active": true,
            "cur": {"ID": "book:5230:2", "Title": "Глава 2"},
            "pos": 75.0,
            "dur": 300.0,
            "total_pos": 3660.0,
            "total_dur": 36000.0,
            "chapter": 2,
            "chapters": 16,
            "display": {
                "mode": "total_remaining",
                "chapter": false
            }
        }));
        let b = m.playing_progress().unwrap();
        assert_eq!(b.dur, 300.0);
        assert!(b.total_pos.unwrap() >= 3660.0);
        assert_eq!(b.total_dur, Some(36000.0));
        assert_eq!(b.chapter, Some(2));
        assert_eq!(b.chapters, Some(16));
        assert_eq!(b.style_override, Some(PluginDisplayMode::TotalRemaining));
        assert_eq!(b.show_chapter, Some(false));
        assert_eq!(m.playing_display().and_then(|d| d.mode), Some(PluginDisplayMode::TotalRemaining));
    }

    #[test]
    fn strict_playback_ack_allows_buffering_and_rejects_empty_or_paused() {
        let confirmed = |out: Value| confirms_playback(&out, parse_music_response_state(&out).unwrap().as_ref());
        // Активный или буферизующийся плеер подтверждает старт.
        assert!(confirmed(json!({"state":{"playing":true}})));
        assert!(confirmed(json!({"state":{"active":true,"playing":false,"paused":false}})));
        // Старые плееры без state: достаточно непустого ID или Title.
        assert!(confirmed(json!({"value":{"track":{"ID":"fixture-1","Title":"Fixture track"}}})));
        assert!(confirmed(json!({"value":{"title":"Only title"}})));
        assert!(confirmed(json!({"value":{"id":"only-id"}})));
        // Неподтверждённый запуск: пауза, пустой ответ или неактивный state.
        assert!(!confirmed(json!({"value":null})));
        assert!(!confirmed(json!({"value":{}})));
        assert!(!confirmed(json!({"state":{"active":false,"playing":false}})));
        assert!(!confirmed(json!({"state":{"playing":false,"paused":true},"value":{"id":"fixture-2","title":"Track"}})));
        assert!(!confirmed(json!({"state":{"playing":true,"paused":true}})));
        assert_eq!(
            unconfirmed_start_error(&json!({"value":"Ничего не найдено.","state":{"active":false,"playing":false}})),
            "Ничего не найдено."
        );
        assert_eq!(unconfirmed_start_error(&json!({"value":null})), "Плеер не подтвердил запуск");
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn unconfirmed_start_clears_active_provider_instead_of_leaking_it() {
        let dir = std::env::temp_dir().join(format!("jarvis-unconf-{}", crate::settings::rand_hex(6)));
        let p1 = dir.join("plugins").join("prev");
        let p2 = dir.join("plugins").join("next");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        for (pdir, id, body) in [
            (
                &p1,
                "prev",
                "return { music = function(req) if req.op == 'stop' then return {state={active=false,playing=false}} end return {state={active=true,playing=true,cur={ID='1',Title='One'}}} end }",
            ),
            (
                &p2,
                "next",
                "return { music = function(req) if req.op == 'account_wave' then return {value=nil} end return {state={active=false,playing=false}} end }",
            ),
        ] {
            std::fs::write(
                pdir.join("plugin.json"),
                format!(r#"{{"id":"{id}","name":"{id}","version":"0.1.0","kind":"lua","category":"media","main":"main.lua","provides":["music"]}}"#),
            ).unwrap();
            std::fs::write(pdir.join("main.lua"), body).unwrap();
        }
        std::fs::write(dir.join("plugins.json"), r#"{"prev":{"enabled":true},"next":{"enabled":true}}"#).unwrap();

        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let music = Music::default();

        // Случай 1: переход на второй плагин, который вернул неактивное state без playing.
        music.call_provider(&host, "prev", "play", Value::Null).await.unwrap();
        assert_eq!(music.active_provider_id().as_deref(), Some("prev"));
        let err = music.call_provider(&host, "next", "play", Value::Null).await.unwrap_err();
        assert_eq!(err, "Плеер не подтвердил запуск");
        assert_eq!(music.active_provider_id(), None);
        assert!(!music.playing());

        // Случай 2: переход на account_wave без конверта state и без метаданных трека.
        music.call_provider(&host, "prev", "play", Value::Null).await.unwrap();
        assert_eq!(music.active_provider_id().as_deref(), Some("prev"));
        let err = music.call_provider(&host, "next", "account_wave", Value::Null).await.unwrap_err();
        assert_eq!(err, "Плеер не подтвердил запуск");
        assert_eq!(music.active_provider_id(), None);
        assert!(!music.playing());

        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
