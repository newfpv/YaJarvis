//! Инструменты для модели: умный дом (Яндекс, Home Assistant, Xiaomi, Smart Life — всё живёт в плагине
//! «Умный дом»), команды Алисе, инструменты плагинов. Простые команды колонка делает без модели (fastcmd).

use crate::{fastcmd, plugins::{Host, dialog_access::PromptAccess}, settings::Store};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

mod vacuum;

pub(crate) fn volume_tool(name: &str, args: &str) -> bool {
    name == "set_speaker_volume" || (name == "music_control" && serde_json::from_str::<Value>(args).ok()
        .and_then(|a| crate::speakervol::parse_volume_command(a["command"].as_str()?)).is_some())
}

pub(crate) fn ha_starts_cleaning(name: &str, args: &str) -> bool {
    name == "home_assistant" && serde_json::from_str(args).is_ok_and(|v| vacuum::starts_cleaning(&v))
}

/// Детский разговор: только эти инструменты. Остального, в том числе инструментов плагинов, у модели нет.
const CHILD_TOOLS: &[&str] = &[
    "set_speaker_volume", "get_speaker_volume", "get_battery_status", "music_control", "play_music", "schedule",
    "set_lamp", "show_mood", "show_eyes", "end_conversation", "not_for_me", "get_context", "get_time",
];
const CHILD_DENIED: &str = "Это нельзя по детскому режиму. Ничего не выполняй, предложи позвать взрослого.";
const CHILD_NOTE: &str = "\n\nС тобой говорит ребёнок. Говори простыми словами, без страшного и взрослых тем. Про покупки, адреса, пароли и деньги отвечай: «спроси у взрослых». Сказку рассказывай охотно.";
const CHILD_NIGHT: &str = " Сейчас ночь: мягко предложи спать, музыку не включай.";

/// Можно ли ребёнку этот инструмент. Ночью музыку не включаем.
fn child_allows(name: &str, night: bool) -> bool {
    CHILD_TOOLS.contains(&name) && !(night && name == "play_music")
}

static DEFS: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("tooldefs.json")).unwrap());

fn def(name: &str) -> Value {
    DEFS.get(name).cloned().unwrap_or(Value::Null)
}

fn lamp_ids(lamps: &[crate::led_scene::Lamp]) -> Vec<&'static str> {
    lamps.iter().map(|lamp| lamp.id()).collect()
}

/// Лампы этой колонки. Про ночник и свечу модель не знает там, где их нет: иначе она не позовёт умный дом.
fn lamp_def(lamps: &[crate::led_scene::Lamp]) -> Option<Value> {
    if lamps.is_empty() { return None; }
    let mut def = def("set_lamp");
    if lamps != crate::led_scene::Lamp::ALL {
        let ids: Vec<&str> = lamp_ids(lamps).into_iter().chain(["off"]).collect();
        def["parameters"]["properties"]["lamp"]["enum"] = json!(ids);
        let names: Vec<&str> = lamps.iter().map(|lamp| lamp.title()).collect();
        def["description"] = json!(format!("Лампа на светодиодах самой колонки: {}. off — выключить. Ночник, свеча и другие лампы сюда не относятся.", names.join(", ")));
    }
    Some(def)
}

#[derive(Clone, Debug, Default)]
pub struct MusicPlayRequest {
    pub query: String,
    pub shorts: bool,
    pub source: Option<String>,
    pub account: Option<String>,
    pub speaker: Option<crate::bio::SpeakerMatch>,
}

pub type MusicPlayFn = Arc<dyn Fn(MusicPlayRequest) -> crate::plugins::BoxFut<String> + Send + Sync>;
pub type MusicFn = Arc<dyn Fn(String) -> crate::plugins::BoxFut<String> + Send + Sync>;
pub type MusicFastFn=Arc<dyn Fn(String)->crate::plugins::BoxFut<Option<String>>+Send+Sync>;

#[derive(Clone)]
pub struct ActiveWake {
    pub wake_id: String,
    pub profile_id: String,
    pub clip: Vec<i16>,
    pub prob: f32,
}

pub type StopIntentVerifier = Arc<dyn Fn(String) -> crate::plugins::BoxFut<Result<bool, String>> + Send + Sync>;

#[derive(Clone)]
pub struct VoiceSessionContext {
    pub wake_phrase: String,
    pub close_after_reply: Arc<dyn Fn() + Send + Sync>,
    pub stop_session: Arc<dyn Fn() + Send + Sync>,
    pub stop_requested: Arc<std::sync::atomic::AtomicBool>,
    pub user_turn: Arc<dyn Fn() -> crate::session::UserTurnSnapshot + Send + Sync>,
    /// Занять команду расписания за моделью; false — её уже выполняет колонка или она повторная.
    pub claim_schedule: Arc<dyn Fn(String) -> bool + Send + Sync>,
    pub verify_stop_intent: Option<StopIntentVerifier>,
    /// Имя прозвучало, но звали не нас: закончить молча. `false` — по тексту видно, что звали.
    pub not_called: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Имя ещё ищут в расшифровке: пока ответа нет, инструменты ждут. `None` — проверять нечего.
    pub called: Option<Arc<std::sync::OnceLock<bool>>>,
    pub wake: Option<ActiveWake>,
    pub speaker: Option<crate::bio::SpeakerSlot>,
}

pub struct VoiceSessionGuard {
    slot: Arc<Mutex<Option<VoiceSessionContext>>>,
    denied: Arc<Mutex<Option<(i64, String)>>>,
}

impl Drop for VoiceSessionGuard {
    fn drop(&mut self) {
        *self.slot.lock().unwrap() = None;
        *self.denied.lock().unwrap() = None;
    }
}

#[derive(Clone)]
pub struct Tools {
    pub host: Arc<Host>,
    pub store: Store,
    /// Включить музыку через плагин (None — нельзя).
    pub music: Option<MusicPlayFn>,
    /// Управлять тем, что играет в плеере.
    pub music_ctl: Option<MusicFn>,
    pub music_fast:Option<MusicFastFn>,
    /// Добавить в очередь музыкального плагина.
    pub music_queue: Option<MusicPlayFn>,
    /// Отменить незавершённый запуск музыки (например, по тайм-ауту инструмента).
    pub music_cancel: Option<Arc<dyn Fn() -> crate::plugins::BoxFut<()> + Send + Sync>>,
    /// Обновляет подсветку после явного выбора ассистента в Home Assistant.
    pub on_profile_switch: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Общая память: «вспомни», «забудь/запомни».
    pub memory: Option<Arc<crate::memory::Memory>>,
    /// Ограничения одного разговора с инструкциями плагина.
    prompt_access: Option<PromptAccess>,
    /// Локальные таймеры, будильники и напоминания.
    pub timers: Option<Arc<crate::timers::Timers>>,
    /// Инструменты внешних серверов MCP.
    pub mcp: Option<Arc<crate::mcp::Mcp>>,
    /// Поставить текущую играющую песню стандартной мелодией будильника.
    pub set_default_alarm_music: Option<Arc<dyn Fn() -> crate::plugins::BoxFut<String> + Send + Sync>>,
    /// Общий пул ключей/лимитов Gemini (устанавливается при создании Engine).
    pub gemini_pool: Arc<std::sync::OnceLock<Arc<crate::gemini_pool::GeminiPool>>>,
    session_ctx: Arc<Mutex<Option<VoiceSessionContext>>>,
    last_stop_denied: Arc<Mutex<Option<(i64, String)>>>,
}

const DAYS: [&str; 7] = ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"];

fn room_line(room: &str) -> String {
    format!(
        "\nКолонка стоит в комнате «{room}». Если хозяин не назвал комнату («выключи свет», «включи кондиционер») — \
имеется в виду эта комната; «весь свет» — все лампы и выключатели света во всём доме."
    )
}

fn as_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn clean_profile_query(query: &str) -> String {
    let norm = fastcmd::norm_text(query);
    let cleaned = norm
        .split_whitespace()
        .filter(|w| {
            !matches!(
                *w,
                "профиль"
                    | "профиля"
                    | "профилю"
                    | "профиле"
                    | "режим"
                    | "режима"
                    | "режиме"
                    | "ассистент"
                    | "ассистента"
                    | "ассистенту"
                    | "на"
                    | "в"
                    | "для"
                    | "пожалуйста"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() { norm } else { cleaned }
}

fn shared_stem_match(a: &str, b: &str) -> bool {
    let wa: Vec<&str> = a.split_whitespace().collect();
    let wb: Vec<&str> = b.split_whitespace().collect();
    if wa.is_empty() || wb.is_empty() {
        return false;
    }
    wa.iter().all(|pa| {
        let ca: Vec<char> = pa.chars().collect();
        wb.iter().any(|pb| {
            let cb: Vec<char> = pb.chars().collect();
            if ca == cb {
                return true;
            }
            let common = ca.iter().zip(&cb).take_while(|(x, y)| x == y).count();
            common >= 4 && common + 3 >= ca.len().max(cb.len())
        })
    })
}

fn match_profile<'a>(
    profiles: &'a [crate::settings::Profile],
    query: &str,
) -> Result<&'a crate::settings::Profile, String> {
    let q_trim = query.trim();
    if q_trim.is_empty() {
        return Err("Скажи, на какой профиль переключить.".into());
    }
    if let Some(p) = profiles.iter().find(|p| p.id.eq_ignore_ascii_case(q_trim)) {
        return Ok(p);
    }
    let clean_q = clean_profile_query(q_trim);
    if let Some(p) = profiles.iter().find(|p| fastcmd::norm_text(&p.name) == clean_q) {
        return Ok(p);
    }
    let partial: Vec<&crate::settings::Profile> = profiles
        .iter()
        .filter(|p| {
            let pn = fastcmd::norm_text(&p.name);
            !pn.is_empty()
                && (pn.contains(&clean_q)
                    || clean_q.contains(&pn)
                    || shared_stem_match(&clean_q, &pn))
        })
        .collect();
    match partial.as_slice() {
        [only] => Ok(*only),
        [] => {
            let names = profiles
                .iter()
                .map(|p| format!("«{}»", p.name))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("Профиль «{q_trim}» не найден. Доступны: {names}."))
        }
        many => {
            let names = many
                .iter()
                .map(|p| format!("«{}»", p.name))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("Подойдут несколько профилей: {names}. Уточни название."))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FastHomeReply {
    pub route: &'static str,
    pub answer: String,
    pub ok: bool,
    pub silent: bool,
}

fn fast_answer_is_error(answer: &str) -> bool {
    answer.starts_with("Не ")
        || answer.starts_with("Ошибка")
        || answer.starts_with("Команда не")
        || answer.starts_with("Устройство ")
        || answer.starts_with("Такое ")
        || answer.starts_with("Сценарий ")
        || answer.starts_with("Часть ")
        || answer.starts_with("Xiaomi не")
}

/// Столько обычная фраза разговора ждёт умный дом. Пока он решает, его ли это команда, готовый ответ
/// модели не звучит: «как дела» с медленным Home Assistant стоило 8 с тишины.
const TALK_WAIT: Duration = Duration::from_secs(2);

/// Команду дому ждём, сколько нужно, а разговор — недолго.
async fn unless_talking(text: &str, reply: impl Future<Output = Option<FastHomeReply>>) -> Option<FastHomeReply> {
    let reply = Box::pin(reply);
    if crate::fastcmd::home_request(text) {
        return reply.await;
    }
    tokio::time::timeout(TALK_WAIT, reply).await.unwrap_or_else(|_| {
        log::info!("умный дом: долго думает, отвечаю без него");
        None
    })
}

pub(crate) fn parse_fast_reply(route: &'static str, v: &Value) -> Option<FastHomeReply> {
    if !v.get("handled").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let answer = as_str(&v["answer"]);
    let ok = v
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| !fast_answer_is_error(&answer));
    let silent = v
        .get("silent")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| ok && answer == "Готово.");
    Some(FastHomeReply {
        route,
        answer,
        ok,
        silent,
    })
}

fn live_home_reply(route: &'static str, result: Result<Value, String>) -> Option<FastHomeReply> {
    match result {
        Ok(v) if v["handled"] == false => None,
        Ok(v) if v["handled"] == true => parse_fast_reply(route, &v),
        _ => Some(FastHomeReply {
            route, ok: false, silent: false,
            answer: format!("Не удалось подтвердить результат в {route}."),
        }),
    }
}

/// Анимация дисплея Миди на включение и выключение света/устройств по быстрой команде.
fn home_light_event(text: &str, reply: Option<&FastHomeReply>) {
    if let Some(event) = reply.filter(|r| r.ok).and_then(|_| home_event_from_text(text)) {
        crate::led::fire_event(event);
    }
}

pub(crate) fn home_event_from_text(text: &str) -> Option<&'static str> {
    let text = text.to_lowercase();
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).collect();
    let has = |stems: &[&str]| words.iter().any(|w| stems.iter().any(|s| w.starts_with(s)));
    if has(&["выключ", "погас", "отключ", "потуш"]) {
        Some("home_off")
    } else if has(&["включ", "зажг", "зажеч"]) {
        Some("home_on")
    } else {
        None
    }
}

/// Включение/выключение в аргументах инструмента умного дома от модели.
pub(crate) fn home_event_from_args(args: &Value) -> Option<&'static str> {
    let raw = args.to_string().to_lowercase();
    if raw.contains("turn_off") || raw.contains("\"on\":false") || raw.contains("\"state\":\"off\"") || raw.contains(":false") && raw.contains("switch") {
        Some("home_off")
    } else if raw.contains("turn_on") || raw.contains("\"on\":true") || raw.contains("\"state\":\"on\"") || raw.contains(":true") && raw.contains("switch") {
        Some("home_on")
    } else {
        None
    }
}

pub(crate) fn split_compound_home(text: &str) -> Option<(&str, &str)> {
    const VERBS: &[&str] = &[
        "включи",
        "выключи",
        "погаси",
        "отключи",
        "зажги",
        "запусти",
        "останови",
        "сделай",
        "поставь",
        "убавь",
        "прибавь",
        "увеличь",
        "уменьши",
        "открой",
        "закрой",
        "отправь",
        "верни",
        "переключи",
        "измени",
        "смени",
    ];
    let mut split_at = None;
    for (i, ch) in text.char_indices() {
        if ch == ' ' {
            let rest = &text[i + 1..];
            if let Some(next) = rest.chars().next()
                && (next == 'и' || next == 'И')
                && rest[next.len_utf8()..].starts_with(' ')
            {
                if split_at.is_some() {
                    return None;
                }
                split_at = Some((i, 1 + next.len_utf8() + 1));
            }
        }
    }
    let (pos, sep_len) = split_at?;
    let a = text[..pos].trim();
    let b = text[pos + sep_len..].trim();
    if a.split_whitespace().count() < 2 || b.split_whitespace().count() < 2 {
        return None;
    }
    let norm_a = fastcmd::strip_lead(&fastcmd::norm_text(a));
    let norm_b = fastcmd::norm_text(b);
    let first_a = norm_a.split_whitespace().next()?;
    let first_b = norm_b.split_whitespace().next()?;
    (VERBS.contains(&first_a) && VERBS.contains(&first_b)).then_some((a, b))
}

pub(crate) fn combine_fast_replies(r1: FastHomeReply, r2: FastHomeReply) -> FastHomeReply {
    let route = if r1.route == r2.route { r1.route } else { "Умный дом" };
    let ok = r1.ok && r2.ok;
    let silent = ok && r1.silent && r2.silent;
    let a1 = r1.answer.trim();
    let a2 = r2.answer.trim();
    let answer = if a1.is_empty() {
        a2.to_string()
    } else if a2.is_empty() || a1 == a2 {
        a1.to_string()
    } else {
        format!("{a1} {a2}")
    };
    FastHomeReply {
        route,
        answer,
        ok,
        silent,
    }
}

pub(crate) fn waits_for_local_command(name: &str) -> bool {
    matches!(name, "schedule" | "delayed_action" | "set_lamp" | "set_ambilight")
}

impl Tools {
    pub fn new(host: Arc<Host>, store: Store) -> Tools {
        Tools {
            host,
            store,
            music: None,
            music_ctl: None,
            music_fast: None,
            music_queue: None,
            music_cancel: None,
            on_profile_switch: None,
            memory: None,
            prompt_access: None,
            timers: None,
            mcp: None,
            set_default_alarm_music: None,
            gemini_pool: Arc::default(),
            session_ctx: Arc::default(),
            last_stop_denied: Arc::default(),
        }
    }

    /// Память в таких разговорах — только факты в инструкциях модели.
    /// Ни запрос контекста, ни инструменты не должны открывать журнал или менять досье.
    pub(crate) fn for_prompt(&self, access: PromptAccess) -> Arc<Self> {
        Arc::new(Self { memory: None, prompt_access: Some(access), ..self.clone() })
    }

    pub(crate) fn prompt_access(&self) -> Option<&PromptAccess> {
        self.prompt_access.as_ref()
    }

    fn prompt_denied(&self) -> bool {
        self.prompt_access().is_some_and(|a| !a.options().tools || a.revoked())
    }

    async fn music_call<T>(&self, request: crate::plugins::BoxFut<T>) -> T {
        match self.prompt_access() {
            Some(access) => crate::music::PROMPT_ACCESS.scope(access.clone(), request).await,
            None => request.await,
        }
    }

    pub fn enter_voice_session(&self, ctx: VoiceSessionContext) -> VoiceSessionGuard {
        *self.last_stop_denied.lock().unwrap() = None;
        *self.session_ctx.lock().unwrap() = Some(ctx);
        VoiceSessionGuard {
            slot: self.session_ctx.clone(),
            denied: self.last_stop_denied.clone(),
        }
    }

    pub fn has_voice_session(&self) -> bool {
        self.session_ctx.lock().unwrap().is_some()
    }

    /// Предел громкости, если голосовой разговор начал уверенно узнанный ребёнок.
    /// Просьбы из чата и Telegram (и любые вне голосового разговора) не ограничиваются.
    pub(crate) fn child_limit(&self) -> Option<i64> {
        if ASKED.try_with(|_| ()).is_ok() || !self.has_voice_session() {
            return None;
        }
        self.store.dialog_speaker().and_then(|m| m.child_limit())
    }

    pub async fn wait_session_speaker(&self, timeout: Duration) -> Option<crate::bio::SpeakerMatch> {
        let slot = self
            .session_ctx
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|ctx| ctx.speaker.clone())?;
        slot.wait(timeout).await
    }

    pub fn is_stop_requested(&self) -> bool {
        self.session_ctx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ctx| ctx.stop_requested.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn request_close_after_reply(&self) {
        let cb = self
            .session_ctx
            .lock()
            .unwrap()
            .as_ref()
            .map(|ctx| ctx.close_after_reply.clone());
        if let Some(cb) = cb {
            cb();
        }
    }

    /// Только для явного действия profile в /api/ha/action.
    pub(crate) fn select_profile_from_ha(&self, query: &str) -> Result<String, String> {
        let (target_id, target_name, already_active) = self.store.with(|s| {
            if s.profiles.len() <= 1 {
                return Err(String::from("На колонке настроен только один профиль."));
            }
            let target = match_profile(&s.profiles, query)?;
            Ok((target.id.clone(), target.name.clone(), s.active == target.id))
        })?;
        if already_active {
            return Ok(format!("Профиль «{target_name}» уже активен."));
        }
        self.store
            .update(|s| -> std::io::Result<()> {
                if s.profiles.iter().any(|p| p.id == target_id) {
                    s.active = target_id.clone();
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        if let Some(cb) = &self.on_profile_switch {
            cb();
        }
        self.request_close_after_reply();
        log::info!("Home Assistant выбрал профиль «{target_name}» ({target_id})");
        Ok(format!("Переключил на профиль «{target_name}»."))
    }

    pub fn has_active_wake_review(&self) -> bool {
        self.store.train_voice_review()
            && self.host.provider("training").is_ok()
            && self
                .session_ctx
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|ctx| ctx.wake.is_some())
    }
    pub async fn cancel_loading_music(&self) {
        if let Some(cancel) = &self.music_cancel {
            self.music_call(cancel()).await;
        }
    }
    /// Каталог из контекста определяет доступность инструментов уже в первой реплике.
    pub async fn prepare(&self)->(String,Vec<Value>) {
        self.prepare_except(None).await
    }

    pub async fn prepare_except(&self, skip_plugin: Option<&str>) -> (String, Vec<Value>) {
        if self.prompt_denied() { return (String::new(), vec![]); }
        let context = self.context().await;
        let definitions = self.definitions_except(skip_plugin).await;
        (context, definitions)
    }

    // Встроенный инструмент тоже может обращаться к плагину-инициатору,
    // например если тот предоставляет сервис умного дома под другим именем.
    fn provider(&self, cap: &str) -> Result<crate::plugins::Runtime, String> {
        let (id, provider) = self.host.provider_named(cap)?;
        if self.prompt_access().is_some_and(|a| a.plugin() == id) {
            return Err("Сервис инициатора недоступен в этом разговоре.".into());
        }
        Ok(provider)
    }

    /// Запрос к плагину, который даёт возможность cap.
    pub async fn service(&self, cap: &str, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let n = self.provider(cap)?;
        if self.prompt_denied() { return Err("Разрешение на разговор отозвано.".into()); }
        n.request(method, params, timeout).await
    }

    /// Галочка «через что управлять домом» и плагин на месте.
    pub fn use_ch(&self, ch: &str) -> bool {
        if ch == "yandex" && self.provider("yandexhome").is_err() {
            return false;
        }
        self.store.with(|s| s.use_home(ch))
    }

    fn ready(&self, ch: &str) -> bool {
        let cap = match ch {
            "homeassistant" | "xiaomi" | "smartlife" => ch,
            _ => return false,
        };
        self.store.with(|s| s.home_connected(ch)) && self.provider(cap).is_ok()
    }

    /// Подключён хотя бы один умный дом: команду есть кому выполнить.
    pub(crate) fn home_ready(&self) -> bool {
        ["homeassistant", "smartlife", "xiaomi"].into_iter().any(|ch| self.ready(ch) && self.use_ch(ch)) || self.use_ch("yandex")
    }

    fn room(&self) -> String {
        self.store.with(|s| s.speaker_room.trim().to_string())
    }

    async fn yandex(&self, op: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        let (token, alice) = (self.store.with(|s| s.yandex_token.clone()), self.use_ch("alice"));
        self.service("yandexhome", "yandexhome", json!({"op": op, "args": args, "token": token, "room": self.room(), "alice": alice}), timeout).await
    }

    async fn vendor(&self, ch: &str, op: &str, args: Value, timeout: Duration) -> Result<Value, String> {
        let mut p = json!({"op": op, "args": args, "room": self.room()});
        if ch == "homeassistant" {
            p["config"] = self.store.with(|s| s.home_assistant.clone());
        }
        self.service(ch, ch, p, timeout).await
    }

    fn has_token(&self) -> bool {
        self.store.with(|s| !s.yandex_token.is_empty())
    }

    async fn has_catalog(&self) -> bool {
        self.yandex("has-catalog", Value::Null, Duration::from_secs(1)).await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    pub async fn prewarm(&self) {
        if self.has_token() && self.use_ch("yandex") {
            let _ = self.yandex("prewarm", Value::Null, Duration::from_secs(6)).await;
        }
    }

    /// Быстрая команда Яндекс Умного дома без модели.
    pub async fn fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.has_token() || !self.use_ch("yandex") {
            return None;
        }
        let v = self.yandex("fast", text.into(), Duration::from_secs(6)).await.ok()?;
        parse_fast_reply("Яндекс Умный дом", &v)
    }

    /// Smart Life без модели.
    pub async fn smartlife_fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.ready("smartlife") || !self.use_ch("smartlife") {
            return None;
        }
        match self.vendor("smartlife", "fast", text.into(), Duration::from_secs(6)).await {
            Err(e) => Some(FastHomeReply {
                route: "Smart Life",
                answer: e,
                ok: false,
                silent: false,
            }),
            Ok(v) => parse_fast_reply("Smart Life", &v),
        }
    }

    /// Home Assistant без модели.
    pub async fn ha_fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.ready("homeassistant") || !self.use_ch("homeassistant") {
            return None;
        }
        let v = self.vendor("homeassistant", "fast", text.into(), Duration::from_secs(6)).await
            .inspect_err(|e| log::warn!("Home Assistant: быстрая команда не выполнена: {e}")).ok()?;
        parse_fast_reply("Home Assistant", &v)
    }

    pub(crate) fn local_home_enabled(&self) -> bool {
        crate::home::get().is_some() || ["homeassistant", "smartlife", "xiaomi"]
            .into_iter().any(|ch| self.ready(ch) && self.use_ch(ch))
    }

    /// A provider can already have switched the device when its response is lost.
    /// Only a definite miss permits delegation. Never split into partial writes.
    pub(crate) async fn live_home_command(&self, text: &str) -> Option<FastHomeReply> {
        let mut reply = self.native_fast(text).await;
        for (ch, route) in [("homeassistant", "Home Assistant"), ("smartlife", "Smart Life"), ("xiaomi", "Xiaomi Home")] {
            if reply.is_some() { break; }
            if !self.ready(ch) || !self.use_ch(ch) { continue; }
            let result = self.vendor(ch, "fast", text.into(), Duration::from_secs(6)).await;
            reply = live_home_reply(route, result);
        }
        home_light_event(text, reply.as_ref());
        reply
    }

    /// Xiaomi Home без модели.
    pub async fn xiaomi_fast(&self, text: &str) -> Option<FastHomeReply> {
        if !self.ready("xiaomi") || !self.use_ch("xiaomi") {
            return None;
        }
        let v = self.vendor("xiaomi", "fast", text.into(), Duration::from_secs(6)).await.ok()?;
        parse_fast_reply("Xiaomi Home", &v)
    }

    /// Свой умный дом Джарвиса (Zigbee и сценарии) — первым: он локальный и мгновенный.
    pub async fn native_fast(&self, text: &str) -> Option<FastHomeReply> {
        let home = crate::home::get()?;
        let (text, room) = (text.to_string(), self.room());
        let r = tokio::task::spawn_blocking(move || crate::home::voice::fast(&home, &text, &room)).await.ok()??;
        Some(FastHomeReply { route: "Умный дом Джарвиса", answer: r.answer, ok: r.ok, silent: r.silent })
    }

    async fn fast_local_single(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.native_fast(text).await {
            return Some(r);
        }
        if let Some(r) = self.ha_fast(text).await {
            return Some(r);
        }
        if let Some(r) = self.smartlife_fast(text).await {
            return Some(r);
        }
        if let Some(r) = self.xiaomi_fast(text).await {
            return Some(r);
        }
        None
    }

    /// Локальный быстрый путь умного дома без Яндекса/Алисы: HA -> Smart Life -> Xiaomi (+ безопасный split по «и»).
    pub async fn fast_local_smart_home(&self, text: &str) -> Option<FastHomeReply> {
        let reply = unless_talking(text, self.fast_local_smart_home_inner(text)).await;
        home_light_event(text, reply.as_ref());
        reply
    }

    async fn fast_local_smart_home_inner(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.fast_local_single(text).await {
            return Some(r);
        }
        if let Some((a, b)) = split_compound_home(text)
            && let Some(r1) = self.fast_local_single(a).await
            && let Some(r2) = self.fast_local_single(b).await
        {
            return Some(combine_fast_replies(r1, r2));
        }
        None
    }

    async fn fast_smart_home_single(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.fast_local_single(text).await {
            return Some(r);
        }
        if let Some(r) = self.fast(text).await {
            return Some(r);
        }
        None
    }

    /// Последовательный локальный быстрый путь умного дома без LLM: HA -> Smart Life -> Xiaomi -> Яндекс.
    pub async fn fast_smart_home(&self, text: &str) -> Option<FastHomeReply> {
        let reply = unless_talking(text, self.fast_smart_home_inner(text)).await;
        home_light_event(text, reply.as_ref());
        reply
    }

    async fn fast_smart_home_inner(&self, text: &str) -> Option<FastHomeReply> {
        if let Some(r) = self.fast_smart_home_single(text).await {
            return Some(r);
        }
        if let Some((a, b)) = split_compound_home(text)
            && let Some(r1) = self.fast_smart_home_single(a).await
            && let Some(r2) = self.fast_smart_home_single(b).await
        {
            return Some(combine_fast_replies(r1, r2));
        }
        None
    }

    pub async fn ha_alive(&self) -> bool {
        self.ready("homeassistant")
            && self.vendor("homeassistant", "alive", Value::Null, Duration::from_secs(2)).await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// Сценарии HA с фразами-активаторами: [{entity_id, name, phrases}].
    pub async fn ha_phrases(&self, force: bool) -> Result<Value, String> {
        if !self.ready("homeassistant") {
            return Err("Home Assistant не подключён".into());
        }
        self.vendor("homeassistant", "phrases", json!(force), Duration::from_secs(20)).await
    }

    pub async fn ha_local_phrases(&self) -> Result<Value, String> {
        if !self.ready("homeassistant") { return Ok(json!([])); }
        self.vendor("homeassistant", "local_phrases", Value::Null, Duration::from_secs(4)).await
    }

    pub async fn ha_sounds(&self, target: &str) -> Result<Value, String> {
        self.vendor("homeassistant", "sounds", target.into(), Duration::from_secs(2)).await
    }

    /// Выполнить фразу-активатор: Home Assistant сам запустит сценарий с этим предложением.
    pub async fn ha_run_phrase(&self, phrase: &str) -> Result<(String, bool), String> {
        let v = self.vendor("homeassistant", "run_phrase", phrase.into(), Duration::from_secs(8)).await?;
        Ok((v["speech"].as_str().unwrap_or("").to_string(), v["feedback"] == true))
    }

    fn ha_room_action(&self, text: &str) -> Option<Result<Value, &'static str>> {
        self.store.with(|s| {
            if !s.use_home("homeassistant") { return None; }
            vacuum::room_request(text, &s.home_assistant)
        }).filter(|_| self.provider("homeassistant").is_ok())
    }

    pub(crate) fn local_vacuum_room(&self, text: &str) -> bool {
        self.ha_room_action(text).is_some()
    }

    /// Пылесос в Home Assistant — быстрым путём, без модели.
    pub async fn ha_vacuum(&self, text: &str) -> Option<String> {
        if !self.ready("homeassistant") || !self.use_ch("homeassistant") {
            return None;
        }
        if let Some(action) = self.ha_room_action(text) {
            let args = match action {
                Ok(a) => a.to_string(),
                Err(reason) => return Some(reason.into()),
            };
            return Some(match self.vendor("homeassistant", "control", args.into(), Duration::from_secs(20)).await {
                Ok(v) => vacuum::feedback(as_str(&v)),
                Err(e) => e,
            });
        }
        let intent = self.vendor("homeassistant", "intent", text.into(), Duration::from_secs(1)).await.ok().and_then(|v| v.as_bool()).unwrap_or(false);
        if !intent || !self.ha_alive().await {
            return None;
        }
        Some(match self.vendor("homeassistant", "command", text.into(), Duration::from_secs(20)).await {
            Ok(v) => vacuum::feedback(as_str(&v)),
            Err(e) => e,
        })
    }

    /// Короткая команда умного дома или фраза сценария — её можно отдать Алисе целиком.
    pub async fn home_command(&self, text: &str) -> Option<String> {
        if fastcmd::youtube_request(text) || fastcmd::clarification(text).is_some() {
            return None;
        }
        // Иначе «включи плейлист» проходит как «включи <устройство>» после отказа alice_skill_for_opts.
        let bare = fastcmd::strip_lead(&fastcmd::norm_text(text));
        if fastcmd::music_intent(&bare) {
            return None;
        }
        if self.direct_home_owns(text).await {
            return None;
        }
        if let Some(b) = fastcmd::home_command_local(text) {
            return Some(b);
        }
        if bare.is_empty() || bare.split_whitespace().count() > 9 || !self.has_token() {
            return None;
        }
        let m = self.yandex("scenario-match", bare.clone().into(), Duration::from_secs(6)).await.ok()?;
        (m.as_bool() == Some(true)).then_some(bare)
    }

    async fn direct_home_owns(&self, text: &str) -> bool {
        if self.ready("xiaomi") && self.use_ch("xiaomi") {
            if let Ok(Value::Array(devices)) =
                self.vendor("xiaomi", "devices", Value::Null, Duration::from_millis(600)).await
                && devices.iter().any(|d| device_matches_command(text, d))
            {
                return true;
            }
        }
        if self.use_ch("homeassistant") && self.ha_alive().await {
            if let Ok(Value::Array(entities)) =
                self.vendor("homeassistant", "catalog", json!(false), Duration::from_millis(600)).await
                && entities.iter().any(|d| device_matches_command(text, d))
            {
                return true;
            }
        }
        false
    }

    /// Та же область, что у начальных инструкций и архива реплик.
    pub(crate) fn dialog_memory(&self, s: &crate::settings::Settings, profile_id: &str) -> Option<Arc<crate::memory::Memory>> {
        let root = self.memory.as_ref()?;
        let scope = crate::memory::memory_scope(&self.store, s, profile_id);
        Some(root.scoped(scope.as_deref()))
    }

    fn time_context(&self) -> String {
        let now = self.store.with(|s| s.now());
        format!("Сейчас {}, {}.", now.strftime("%d.%m.%Y %H:%M"), DAYS[now.weekday().to_sunday_zero_offset() as usize])
    }

    async fn smart_home_context(&self) -> String {
        let ha=async{if self.use_ch("homeassistant") && self.ha_alive().await{as_str(&self.vendor("homeassistant","context",Value::Null,Duration::from_secs(4)).await.unwrap_or_default())}else{String::new()}};
        let vendor=|ch|async move{if self.use_ch(ch) && self.ready(ch){as_str(&self.vendor(ch,"context",Value::Null,Duration::from_secs(5)).await.unwrap_or_default())}else{String::new()}};
        let yandex=async{if self.use_ch("yandex"){self.yandex("context",Value::Null,Duration::from_secs(5)).await.map(|v|as_str(&v)).unwrap_or_default()}else{String::new()}};
        let (ha,xiaomi,smartlife,yandex)=tokio::join!(ha,vendor("xiaomi"),vendor("smartlife"),yandex);
        let mut b = String::new();
        b += &ha;
        b += &xiaomi;
        b += &smartlife;
        if let Some(home) = crate::home::get() {
            b += &home.context();
        }
        if self.use_ch("yandex") {
            b += &yandex;
        }
        b
    }

    async fn static_meta_context(&self, force_room: bool) -> String {
        let mut b = String::new();
        if let crate::plugins::YandexAccounts::Known(list) = self.host.yandex_accounts(Duration::from_millis(250)).await
            && let Some(arr) = list["accounts"].as_array()
            && arr.len() > 1
        {
            let items: Vec<String> = arr
                .iter()
                .map(|acc| {
                    let label = acc["label"].as_str().unwrap_or("").trim();
                    let display = acc["display_name"].as_str().unwrap_or("").trim();
                    let login = acc["login"].as_str().unwrap_or("").trim();
                    let name = if !label.is_empty() {
                        label
                    } else if !display.is_empty() {
                        display
                    } else if !login.is_empty() {
                        login
                    } else {
                        "Аккаунт"
                    };
                    let mut meta = Vec::new();
                    if acc["active"] == true {
                        meta.push("основной".to_string());
                    }
                    if let Some(aliases) = acc["aliases"].as_array() {
                        let al: Vec<&str> = aliases
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .collect();
                        if !al.is_empty() {
                            meta.push(format!("алиасы: {}", al.join(", ")));
                        }
                    }
                    if meta.is_empty() {
                        format!("«{name}»")
                    } else {
                        format!("«{name}» ({})", meta.join(", "))
                    }
                })
                .collect();
            b += &format!(
                "\nАккаунты Яндекс Музыки (передавай в play_music.account при явном упоминании владельца): {}.",
                items.join(", ")
            );
        }
        if force_room || !self.use_ch("yandex") {
            let room = self.room();
            if !room.is_empty() {
                b += &room_line(&room);
            }
        }
        if self.store.with(|s| s.profiles.len() > 1) {
            b += "\nДругого ассистента вызывают его словом активации или выбирают в панели. Не обещай переключить ассистента по просьбе в разговоре.";
        }
        b
    }

    /// Текст для инструкций бэкенда: время, устройства с возможностями, сценарии с фразами.
    pub async fn context(&self) -> String {
        let child = match self.child_limit() {
            Some(_) if self.store.is_night() => format!("{CHILD_NOTE}{CHILD_NIGHT}"),
            Some(_) => CHILD_NOTE.to_string(),
            None => String::new(),
        };
        let ctx_cfg = self.store.with(|s| s.context.clone());
        if ctx_cfg.dynamic_via_tool {
            return self.static_meta_context(true).await + &child;
        }
        let mut b = String::new();
        if ctx_cfg.include_time {
            b += "\n\n";
            b += &self.time_context();
        }
        if ctx_cfg.include_smart_home {
            b += &self.smart_home_context().await;
        }
        b += &self.static_meta_context(!ctx_cfg.include_smart_home).await;
        b + &child
    }

    pub async fn definitions(&self) -> Vec<Value> {
        self.definitions_except(None).await
    }

    pub async fn definitions_except(&self, skip_plugin: Option<&str>) -> Vec<Value> {
        if self.prompt_denied() { return vec![]; }
        let mut defs = vec![def("set_speaker_volume"), def("get_speaker_volume")];
        if crate::hardware::has_battery() {
            defs.push(def("get_battery_status"));
        }
        if crate::home::get().is_some_and(|h| h.has_anything()) {
            defs.push(crate::home::voice::tool_def());
        }
        if crate::home::get().is_some() {
            defs.push(crate::home::manage::tool_def());
        }
        let dialog_id = self.store.dialog_profile_id();
        let use_gemini_agent = self.store.with(|s| {
            let p = dialog_id
                .as_deref()
                .and_then(|id| s.profiles.iter().find(|p| p.id == id))
                .cloned()
                .unwrap_or_else(|| s.active_profile());
            p.engine == "gemini" && !p.is_classic() && !p.gemini_agent_id.trim().is_empty()
        });
        if use_gemini_agent {
            defs.push(def("ask_gemini_agent"));
        }
        let available=|ch|async move {self.ready(ch) && self.use_ch(ch) && self.vendor(ch,"devices",Value::Null,Duration::from_secs(5)).await.ok().and_then(|v|v.as_array().map(Vec::len)).unwrap_or(0)>0};
        let (ha,xiaomi,smartlife)=tokio::join!(async{self.use_ch("homeassistant") && self.ha_alive().await},available("xiaomi"),available("smartlife"));
        if ha {
            defs.push(def("home_assistant"));
        }
        for (available,name) in [(xiaomi,"xiaomi_home"),(smartlife,"smart_life")] {
            if available{defs.push(def(name));}
        }
        let mut music_providers = self.host.music_providers();
        if let Some(access) = self.prompt_access() {
            music_providers.retain(|p| p.id != access.plugin());
        }
        let has_music = !music_providers.is_empty();
        let only_youtube = music_providers.len() == 1 && music_providers[0].id == "youtube";
        let standalone = self.store.with(|s| s.standalone_no_alice);
        let has_yandex_music = music_providers.iter().any(|p| p.id == "yandex-music");
        let main_source = self.store.with(|s| s.music_source.clone());
        let main_music = music_providers.iter().find(|p| p.id == main_source);
        if self.music.is_some() && has_music {
            let who = if standalone {
                if let Some(main) = main_music {
                    format!("Режим без Алисы: любую музыку, лайки и плейлисты включай инструментом play_music. Основной сервис хозяина: {}. Играй в нём и не передавай source, пока хозяин сам не назвал другой сервис.", main.name)
                } else if has_yandex_music {
                    "Режим без Алисы: для любой музыки, «Моей волны», лайков и плейлистов используй play_music (по умолчанию — «Яндекс Музыка»; если просят YouTube — передай source: \"youtube\").".to_string()
                } else {
                    "Режим без Алисы: любую музыку, песню или радио включай только инструментом play_music.".to_string()
                }
            } else if self.store.with(|s| s.alice_music_enabled()) {
                if only_youtube {
                    "Обычную музыку по названию включает Алиса. Но если просят YouTube, свои лайки/понравившиеся или плейлист (и не упомянули Яндекс/Алису), всегда используй play_music, а не alice_command.".to_string()
                } else {
                    "Обычную музыку на Яндексе включает Алиса. Но если просят любой установленный музыкальный плагин, свои лайки/понравившиеся или плейлист (и не упомянули Яндекс/Алису), всегда используй play_music, а не alice_command.".to_string()
                }
            } else {
                let main = main_music.map(|p| format!(" Основной сервис хозяина: {}. Играй в нём и не передавай source, пока хозяин сам не назвал другой сервис.", p.name)).unwrap_or_default();
                format!("Музыка через Алису выключена в настройках: любую музыку, песню или радио включай только этим инструментом, сразу.{main}")
            };
            let (desc, mut props) = if only_youtube {
                (
                    format!("Найти по всему YouTube и включить звук видео, плейлиста или лайков аккаунта на колонке: любой ролик, кавер, ремикс, концерт, подкаст, песню, сохранённый/публичный плейлист или понравившиеся треки. {who} Для любимых треков / раздела «Мне нравится» / «моё любимое» / «избранное» передавай в query \"мои лайки\" (или \"мои лайки вперемешку\"). Для запуска с перемешиванием дописывай «вперемешку» в query. «Включи перемешивание» и «выключи перемешивание» для текущего плеера передавай в music_control. Если просят включить плейлист — ОБЯЗАТЕЛЬНО сохраняй слово «плейлист» в начале query (например, \"плейлист В дорогу\"), иначе найдётся отдельный трек. На общую просьбу «включи музыку» / «включи мне музыку» передавай \"музыка\": колонка сама включит подборку. \"моя волна\" передавай, только если просят именно Мою волну. Если сказали только «включи на YouTube трек», сначала спроси название или исполнителя. Подбирай сам, когда об этом попросили. Не обещай «сейчас поищу» без вызова. Включай только когда хозяин прямо просит что-то включить или поставить (музыку, песню, видео, подкаст, YouTube). «Расскажи что-нибудь», «поговори со мной», «давай пообщаемся» — это просьба рассказать самому, голосом: ничего не включай. «Следующий», «дальше», «другой трек», «переключи», пока музыка играет, — это music_control «следующее», а не play_music."),
                    json!({
                        "query": {"type": "string", "description": "что искать или включить: исполнитель и название, «мои лайки» / «мои лайки вперемешку» (для «Мне нравится», «моё любимое», «избранное»), «музыка» для просьбы без названия, «моя волна», только если её назвали, или ОБЯЗАТЕЛЬНО с префиксом «плейлист <название>» при запросе плейлиста (не отбрасывай слово «плейлист»!)"},
                        "queue": {"type": "boolean", "description": "true — не включать сразу, а добавить в очередь после того, что играет («добавь в очередь», «потом включи»)"},
                        "keep_talking": {"type": "boolean", "description": "true — если кроме включения музыки хозяин попросил ещё о чём-то (ответить на вопрос, рассказать, не отключаться)"}
                    }),
                )
            } else {
                let sources_list: Vec<String> = music_providers
                    .iter()
                    .map(|p| format!("{} (id: {})", p.name, p.id))
                    .collect();
                let ids_list: Vec<&str> = music_providers.iter().map(|p| p.id.as_str()).collect();
                (
                    format!(
                        "Найти и включить трек, песню, подкаст, плейлист или понравившиеся треки на колонке через установленные музыкальные плагины ({}). {who} Для любимых треков / раздела «Мне нравится» / «моё любимое» / «избранное» передавай в query \"мои лайки\" (или \"мои лайки вперемешку\"). Для запуска с перемешиванием дописывай «вперемешку» в query. «Включи перемешивание» и «выключи перемешивание» для текущего плеера передавай в music_control. Если просят включить плейлист — ОБЯЗАТЕЛЬНО сохраняй слово «плейлист» в начале query (например, \"плейлист В дорогу\"), иначе вместо плейлиста найдётся отдельный трек с похожим названием. На общую просьбу «включи музыку» / «включи мне музыку» передавай \"музыка\": колонка сама включит подборку. \"моя волна\" передавай, только если просят именно Мою волну. Если пользователь указал конкретный сервис (например, YouTube или другой плагин), передай его id в source. Если попросили просто «включи трек», сначала спроси название или исполнителя. Подбирай сам, когда об этом попросили. Не обещай «сейчас поищу» без вызова. Включай только когда хозяин прямо просит что-то включить или поставить (музыку, песню, видео, подкаст, YouTube). «Расскажи что-нибудь», «поговори со мной», «давай пообщаемся» — это просьба рассказать самому, голосом: ничего не включай. «Следующий», «дальше», «другой трек», «переключи», пока музыка играет, — это music_control «следующее», а не play_music.",
                        sources_list.join(", ")
                    ),
                    json!({
                        "query": {"type": "string", "description": "что искать или включить: исполнитель и название, «мои лайки» / «мои лайки вперемешку» (для «Мне нравится», «моё любимое», «избранное»), «музыка» для просьбы без названия, «моя волна», только если её назвали, или ОБЯЗАТЕЛЬНО с префиксом «плейлист <название>» при запросе плейлиста (не отбрасывай слово «плейлист»!)"},
                        "source": {"type": "string", "description": format!("id источника музыки, если указан конкретный сервис (доступны: {})", ids_list.join(", "))},
                        "account": {"type": "string", "description": "имя владельца/аккаунта, если пользователь явно назвал чей аккаунт, волну, лайки или плейлист включить (например, «Аня» для «включи волну Ани»). Если не указано — не передавай."},
                        "queue": {"type": "boolean", "description": "true — не включать сразу, а добавить в очередь после того, что играет («добавь в очередь», «потом включи»)"},
                        "keep_talking": {"type": "boolean", "description": "true — если кроме включения музыки хозяин попросил ещё о чём-то (ответить на вопрос, рассказать, не отключаться)"}
                    }),
                )
            };
            if music_providers.iter().any(|p| p.id == "youtube") {
                props["shorts"] = json!({
                    "type": "boolean",
                    "description": "true, если просят найти и включить YouTube Shorts (шортс, шортсы). В query передай тему или название ролика."
                });
            }
            defs.push(json!({
                "type": "function",
                "name": "play_music",
                "description": desc,
                "parameters": {"type": "object", "properties": props, "required": ["query"]}
            }));
        }
        let phone_controls = cfg!(unix) && self.store.with(|s| s.bt_mode != "source");
        if self.music_ctl.is_some() && (has_music || phone_controls) {
            let desc = if !has_music {
                ""
            } else if only_youtube {
                "Управлять тем, что сейчас играет с YouTube: пауза, продолжить, перемотка вперёд/назад, с начала, следующее видео, похожее (радио), повтор (на репит), поставь лайк, убери лайк, не рекомендуй этот трек, не рекомендуй этого исполнителя, не рекомендуй исполнителя <имя>, верни в рекомендации исполнителя <имя>, выключить, что играет, что в очереди, «включи перемешивание» и «выключи перемешивание» со следующего трека. Передавай слово «перемешивание» целиком, эти команды меняют порядок очереди. «Выключи музыку» останавливает воспроизведение. ВАЖНО: в русском языке «перемотай на N секунд/минут» без слова «назад»/«отмотай» ВСЕГДА означает перемотку ВПЕРЁД — передавай «перемотай вперёд на N секунд/минут»; передавай «назад на ...» только если явно сказали «назад», «обратно» или «отмотай»."
            } else {
                "Управлять тем, что сейчас играет в музыкальном плеере (YouTube или музыкальные плагины): пауза, продолжить, перемотка вперёд/назад, с начала, следующее, похожее (радио), повтор (на репит), поставь лайк, убери лайк, не рекомендуй этот трек, не рекомендуй этого исполнителя, не рекомендуй исполнителя <имя>, верни в рекомендации исполнителя <имя>, выключить, что играет, что в очереди, «включи перемешивание» и «выключи перемешивание» со следующего трека. Передавай слово «перемешивание» целиком, эти команды меняют порядок очереди. «Выключи музыку» останавливает воспроизведение. ВАЖНО: в русском языке «перемотай на N секунд/минут» без слова «назад»/«отмотай» ВСЕГДА означает перемотку ВПЕРЁД — передавай «перемотай вперёд на N секунд/минут»; передавай «назад на ...» только если явно сказали «назад», «обратно» или «отмотай»."
            };
            let desc = if phone_controls {
                format!("Управлять плеером телефона по Bluetooth: «пауза», «продолжи», «дальше» (следующий трек), «предыдущий». {desc}")
            } else { desc.to_owned() };
            let desc = if has_music {
                format!("{desc} Уровни музыки и голоса (10–100%): «музыку тише», «говори громче», «громкость музыки 25%», «громкость голоса 30%». Короткое «тише» или «громче» передавай дословно. Для самой колонки используй set_speaker_volume.")
            } else { desc };
            defs.push(json!({"type": "function", "name": "music_control",
                "description": desc,
                "parameters": {"type": "object", "properties": {
                    "command": {"type": "string", "description": "команда по-русски, например «пауза», «продолжи», «перемотай вперёд на 10 секунд», «перемотай вперёд на 2 минуты», «назад на 30 секунд» (ТОЛЬКО если сказали «назад»/«отмотай»/«обратно»), «сначала», «следующее», «включи похожее», «включи повтор», «выключи повтор», «поставь лайк», «убери лайк», «не рекомендуй этот трек», «не рекомендуй этого исполнителя», «не рекомендуй исполнителя <имя>», «верни в рекомендации исполнителя <имя>», «включи перемешивание», «выключи перемешивание», «выключи музыку», «что играет», «что в очереди»"}},
                    "required": ["command"]}}));
        }
        let local_timers = self.timers.is_some() && self.store.with(|s| s.native_timers || s.standalone_no_alice);
        if local_timers {
            defs.push(def("schedule"));
        }
        if crate::delayed::get().is_some() {
            defs.push(def("delayed_action"));
        }
        if cfg!(unix) || self.store.with(|s| s.standalone_no_alice) {
            defs.push(def("bluetooth"));
        }
        let alice_home = self.use_ch("alice");
        let alice_music = self.store.with(|s| s.alice_music_enabled());
        if !self.store.with(|s| s.standalone_no_alice) && (alice_home || alice_music) {
            let mut alice_tool = def("alice_command");
            if !alice_home {
                alice_tool["description"] = Value::String(
                    "Передать музыкальную команду штатной Алисе на этой колонке (например, «включи музыку» или название песни). Умный дом, таймеры и будильники сюда НЕ передавай.".to_string(),
                );
            } else if local_timers {
                alice_tool["description"] = Value::String(
                    "Передать команду штатной Алисе на этой колонке — она выполнит то, что подключено к Яндексу: свет, шторы, розетки, сценарии. Таймеры, будильники и напоминания сюда НЕ передавай — они работают локально через инструмент schedule. Пиши команду коротко, как её сказали бы Алисе: «закрой шторы».".to_string(),
                );
            }
            if self.music.is_some()
                && has_music
                && let Some(desc) = alice_tool.get("description").and_then(Value::as_str)
            {
                let hint = if only_youtube {
                    "Лайки и плейлисты YouTube не передавай сюда — для них используй play_music."
                } else {
                    "Музыку из установленных музыкальных плагинов, лайки и плейлисты не передавай сюда — для них используй play_music."
                };
                alice_tool["description"] = Value::String(format!("{desc} {hint}"));
            }
            defs.push(alice_tool);
        }
        if self.memory.as_ref().is_some_and(|m| m.enabled()) {
            defs.push(def("recall_conversation"));
            defs.push(def("edit_memory"));
        }
        // Время из инструкций стареет, а без него модель выдумывает и час, и день недели (#515).
        if self.store.with(|s| s.context.dynamic_via_tool) {
            let mut context = def("get_context");
            if self.prompt_access.is_some() {
                context["description"] = json!("Получить время (time), данные умного дома (home) или оба раздела (all).");
                context["parameters"]["properties"]["section"]["enum"] = json!(["time", "home", "all"]);
            }
            defs.push(context);
        } else {
            defs.push(def("get_time"));
        }
        if self.has_active_wake_review() {
            defs.push(def("review_current_wake"));
        }
        if self.has_voice_session() {
            defs.push(def("end_conversation"));
        }
        if self.session_ctx.lock().unwrap().as_ref().is_some_and(|c| c.not_called.is_some()) {
            defs.push(def("not_for_me"));
        }
        if self.store.with(|s| s.led.enabled && s.led.moods) && crate::led::moods_available() {
            defs.push(def("show_mood"));
        }
        // Мини 2: глазки на часах по прямой просьбе показываем и тогда, когда анимация во время разговора выключена.
        if self.store.with(|s| s.led.enabled) && crate::led::eyes_on_request_available() {
            defs.push(def("show_eyes"));
        }
        defs.extend(lamp_def(crate::led::lamps()));
        if has_music {
            defs.push(def("equalizer"));
        }
        if let Some(access) = self.prompt_access() {
            defs.extend(self.host.tools_excluding(skip_plugin, Some(access.plugin())));
            defs.retain(|d| !matches!(d["name"].as_str(), Some("recall_conversation" | "edit_memory")));
        } else {
            if crate::ambilight::available() {
                defs.push(def("set_ambilight"));
            }
            defs.extend(self.host.tools_except(skip_plugin));
        }
        defs.extend(self.mcp.iter().flat_map(|mcp| mcp.definitions()));
        if !defs.iter().any(|d| d["name"] == "get_skill")
            && let Some(skill) = self.host.skill_definition(skip_plugin, self.prompt_access().map(|a| a.plugin()))
        {
            defs.push(skill);
        }
        if self.has_token() && self.use_ch("yandex") && self.has_catalog().await {
            defs.push(def("smart_home"));
        }
        if self.child_limit().is_some() {
            let night = self.store.is_night();
            defs.retain(|d| d["name"].as_str().is_some_and(|n| child_allows(n, night)));
        }
        defs
    }

    /// Realtime models can call a tool before the destination at the end of
    /// the transcript arrives. Only the local command loop owns these actions.
    pub(crate) fn speaker_handles(&self, text: &str) -> bool {
        self.speaker_handles_transcript(text, text)
    }

    pub(crate) fn speaker_handles_transcript(&self, original: &str, text: &str) -> bool {
        // В режиме с инструкциями локально обрабатывается только остановка.
        if self.prompt_access.is_some() { return false; }
        crate::stopwatch::parse(text, self.timers.as_ref().map(|tm| &tm.stopwatch)).is_some()
            || (!original.trim_end().ends_with('?') && crate::speakervol::parse_volume_command(text).is_some())
            || crate::multiroom::house::matches(text)
            || self.local_vacuum_room(text)
            || crate::led::lamp_wanted(text)
            || crate::ambilight::wanted(text)
            || crate::delayed::matches(text, &self.store.now())
            || crate::home::get().is_some_and(|h| crate::home::manage::matches(&h, text))
            || self.timers.as_ref().is_some_and(|tm| self.store.with(|s|
                (s.native_timers || s.standalone_no_alice) && tm.matches_voice(text, &s.now())))
    }

    /// Модель и локальный разбор слышат одну фразу. Возвращает готовый ответ модели,
    /// если команда уже у колонки.
    pub(crate) async fn taken_by_speaker(&self, name: &str, args: &str) -> Option<String> {
        let volume = volume_tool(name, args);
        if !volume && name != "equalizer" && !waits_for_local_command(name) {
            return None;
        }
        let ctx = self.session_ctx.lock().unwrap().clone()?;
        let first = (ctx.user_turn)();
        let mut turn = first.clone();
        for _ in 0..32 {
            if !turn.text.is_empty()
                && (turn.user_finalized || turn.turn_complete || turn.since_last_user_chunk >= std::time::Duration::from_millis(750))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            turn = (ctx.user_turn)();
        }
        if volume && turn.text.trim_end().ends_with('?') {
            return Some("Это вопрос. Громкость не менялась. Ответь без изменения настроек.".into());
        }
        let command = volume.then(|| fastcmd::command_for_phrase(&turn.text, &ctx.wake_phrase));
        let taken = (first.turn_id != 0 && turn.turn_id != first.turn_id)
            || self.speaker_handles_transcript(&turn.text, command.as_deref().unwrap_or(&turn.text))
            || (matches!(name, "schedule" | "delayed_action") && {
                let key = serde_json::from_str::<Value>(args).unwrap_or_default().to_string();
                !(ctx.claim_schedule)(key)
            });
        taken.then(|| "Команду обрабатывает колонка. Не повторяй действие и не озвучивай подтверждение.".into())
    }

    /// Модель зовёт инструмент раньше, чем в расшифровке нашлось имя: ждём вместе с её ответом.
    async fn called(&self) -> bool {
        // Просьба из чата, Telegram или по времени: имя ищут не в ней.
        if ASKED.try_with(|_| ()).is_ok() { return true; }
        let called = self.session_ctx.lock().unwrap().as_ref().and_then(|c| c.called.clone());
        let Some(called) = called else { return true };
        for _ in 0..100 {
            if let Some(known) = called.get() { return *known; }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    pub async fn call(&self, name: &str, args: &str) -> String {
        self.call_except(name, args, None).await
    }

    pub(crate) async fn call_except(&self, name: &str, args: &str, skip_plugin: Option<&str>) -> String {
        if !self.called().await {
            return "Имя послышалось: обращались не к тебе. Ничего не делай и молчи.".into();
        }
        if self.prompt_denied() || (self.prompt_access.is_some() && matches!(name, "recall_conversation" | "edit_memory" | "set_ambilight")) {
            return "Инструмент недоступен в этом разговоре.".into();
        }
        let a: Value = serde_json::from_str(args).unwrap_or(Value::Null);
        let transcript = if self.prompt_access.is_none() {
            self.session_ctx.lock().unwrap().as_ref().map(|ctx| (ctx.user_turn.clone(), ctx.wake_phrase.clone()))
        } else {
            None
        };
        if let Some((user_turn, wake_phrase)) = transcript {
            let mut turn = user_turn();
            let command = if waits_for_music_request(name, &a) {
                // Вызов плеера может прийти ещё до первых слов расшифровки.
                let mut first = turn.turn_id;
                for _ in 0..32 {
                    if !turn.text.is_empty() && (turn.user_finalized || turn.turn_complete
                        || turn.since_last_user_chunk >= Duration::from_millis(750)) { break; }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    turn = user_turn();
                    if first == 0 {
                        first = turn.turn_id;
                    } else if turn.turn_id != first {
                        return "Реплика уже сменилась.".into();
                    }
                }
                fastcmd::command_for_phrase(&turn.text, &wake_phrase)
            } else {
                turn.text
            };
            if crate::multiroom::house::matches(&command) {
                return "Команду обрабатывает колонка. Не повторяй действие, не переспрашивай и не озвучивай подтверждение.".into();
            }
        }
        let child = self.child_limit();
        if child.is_some() && !child_allows(name, self.store.is_night()) {
            return CHILD_DENIED.into();
        }
        if name.ends_with("telegram_send") && crate::multiroom::house::linked() {
            let ctx = self.session_ctx.lock().unwrap().clone();
            if let Some(c) = ctx {
                let mut turn = (c.user_turn)();
                for _ in 0..32 {
                    let settled = !turn.text.is_empty()
                        && (turn.user_finalized
                            || turn.turn_complete
                            || turn.since_last_user_chunk >= Duration::from_millis(750));
                    if settled {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    turn = (c.user_turn)();
                }
                let settled = turn.user_finalized
                    || turn.turn_complete
                    || (!turn.text.is_empty()
                        && turn.since_last_user_chunk >= Duration::from_millis(750));
                if !settled || !crate::multiroom::house::explicit_messenger(&turn.text) {
                    return "Для отправки в Telegram нужно прямо назвать Telegram. Сообщение не отправлено.".into();
                }
            }
        }
        if let Some(mcp) = &self.mcp && let Some(reply) = mcp.call(name, &a).await {
            return reply;
        }
        if name == "get_skill" {
            let initiator = self.prompt_access().map(|a| a.plugin());
            if !self.host.tools_excluding(skip_plugin, initiator).iter().any(|d| d["name"] == name) {
                return self.host.read_skill(skip_plugin, initiator, a["id"].as_str().unwrap_or(""));
            }
        }
        if name == "get_battery_status" && crate::hardware::has_battery() {
            return tokio::task::spawn_blocking(crate::hardware::battery_status).await
                .unwrap_or_else(|_| "Не удалось узнать заряд аккумулятора.".into());
        }
        // Просьбу с отсрочкой модель не должна выполнить сейчас другим инструментом.
        if matches!(name, "home_assistant" | "xiaomi_home" | "smart_life" | "smart_home" | "home_control"
                | "alice_command" | "music_control" | "set_lamp" | "set_ambilight" | "equalizer" | "speaker_scenario")
            && self.session_ctx.lock().unwrap().as_ref()
                .is_some_and(|c| crate::delayed::matches(&(c.user_turn)().text, &self.store.now()))
        {
            return "Это просьба с отсрочкой. Сейчас ничего не выполняй; поставить её можно инструментом delayed_action.".into();
        }
        if name == "delayed_action" {
            return match crate::delayed::get() {
                Some(d) => d.handle_tool(&a, &self.store.now()),
                None => "Отложенные действия недоступны.".into(),
            };
        }
        if name == "set_speaker_volume" || name == "get_speaker_volume" {
            // Узнать громкость — отдельный инструмент: на вопрос модель присылала level 0, и звук пропадал (#417).
            if name == "get_speaker_volume" || a.get("level").is_none_or(Value::is_null) {
                return tokio::task::spawn_blocking(crate::speakervol::speaker_volume).await.ok().flatten()
                    .map_or_else(|| "Не удалось узнать громкость.".into(), |n| format!("Сейчас громкость колонки {n} из 10."));
            }
            let Some(level) = a["level"].as_i64().filter(|n| (0..=10).contains(n)) else {
                return "Выберите целый уровень громкости от 0 до 10.".into();
            };
            let capped = child.is_some_and(|max| level > max);
            let level = child.map_or(level, |max| level.min(max));
            return match tokio::task::spawn_blocking(move || crate::speakervol::set_volume_verified(level)).await {
                Ok(Ok(applied)) if capped => format!("Громкость колонки {applied} из 10, больше в детском режиме нельзя."),
                Ok(Ok(applied)) => format!("Громкость колонки {applied} из 10."),
                Ok(Err(err)) => format!("Не удалось изменить громкость: {err}"),
                Err(_) => "Не удалось изменить громкость.".into(),
            };
        }
        let field = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        if name == "get_time" {
            return self.time_context();
        }
        if name == "get_context" {
            let section = field("section");
            let time = self.time_context();
            let home_out = async {
                let h = self.smart_home_context().await;
                let trimmed = h.trim();
                if trimmed.is_empty() {
                    "Устройства умного дома не подключены.".to_string()
                } else {
                    trimmed.to_string()
                }
            };
            match section.as_str() {
                "time" => return time,
                "home" => return home_out.await,
                "memory" if self.prompt_access.is_some() => return "Этот раздел недоступен в разговоре плагина.".into(),
                _ if self.prompt_access.is_some() => return format!("{time}\n\n{}", home_out.await),
                _ => {}
            }
            // За время запроса к умному дому мог начаться другой разговор.
            // Выбираем область заранее, а разрешение на чтение проверяем в context().
            let memory = {
                let s = self.store.get();
                let pid = self.store.dialog_profile_id().unwrap_or_else(|| s.active_profile().id);
                self.dialog_memory(&s, &pid)
            };
            let mem_out = || memory.as_ref()
                .map(|m| m.context(crate::memory::KEEP_CHARS))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Память пуста или выключена.".to_string());
            if section == "memory" {
                return mem_out();
            }
            return [time, home_out.await, mem_out()]
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
        }
        if name == "equalizer" {
            if !self.host.music_providers().iter().any(|p| self.prompt_access().is_none_or(|a| a.plugin() != p.id)) {
                return "Музыкальный плагин не подключён.".into();
            }
            let ask = match field("preset").trim() {
                "" => crate::tone::Ask::Which,
                preset => crate::tone::Ask::Set(preset.into()),
            };
            return match crate::tone::answer(&self.store, &ask) {
                Ok(done) => format!("{done} Скажи коротко."),
                Err(why) => why,
            };
        }
        if name == "set_lamp" {
            let wanted = match field("lamp").as_str() {
                "off" | "" => None,
                other => match crate::led_scene::Lamp::parse(other) {
                    Some(lamp) => Some(lamp),
                    None => return format!("Неизвестная лампа. Доступны: {}, off.", lamp_ids(crate::led::lamps()).join(", ")),
                },
            };
            return match crate::led::set_lamp(wanted) {
                Ok(()) => match wanted {
                    Some(lamp) => format!("Включено: {}. Скажи коротко.", lamp.title()),
                    None => "Выключено. Скажи коротко.".into(),
                },
                Err(why) => format!("Не получилось: {why}."),
            };
        }
        if name == "show_eyes" {
            let wanted = field("mood");
            let Some(mood) = (if wanted.trim().is_empty() { Some(crate::led_face::Mood::Kind) } else { crate::led_face::Mood::parse(&wanted) }) else {
                return "Неизвестное настроение. Доступны: angry, kind, meh, happy, sad, surprised, love, laugh, sleepy.".into();
            };
            let seconds = a.get("seconds").and_then(Value::as_f64).unwrap_or(6.0).clamp(2.0, 12.0);
            return match crate::led::show_eyes(mood, Duration::from_secs_f64(seconds)) {
                Ok(()) => "Глазки на часах показаны. Скажи об этом одной короткой фразой.".into(),
                Err(why) => format!("Глазки не показаны: {why}. Скажи это коротко."),
            };
        }
        if name == "set_ambilight" {
            return crate::ambilight::tool(&a);
        }
        if name == "show_mood" {
            let Some(mood) = crate::led_face::Mood::parse(&field("mood")) else {
                return "Неизвестное настроение. Доступны: angry, kind, meh, happy, sad, surprised, love, laugh, sleepy.".into();
            };
            let seconds = a.get("seconds").and_then(Value::as_f64).unwrap_or(5.0).clamp(2.0, 12.0);
            return match crate::led::show_mood(mood, Duration::from_secs_f64(seconds)) {
                Ok(()) => "Показано. Продолжай отвечать, о подсветке не говори.".into(),
                Err(why) => format!("Не показано: {why}. Продолжай отвечать."),
            };
        }
        if name == "home_control" {
            let Some(home) = crate::home::get() else { return "Умный дом Джарвиса не запущен.".into() };
            return tokio::task::spawn_blocking(move || crate::home::voice::tool(&home, &a)).await.unwrap_or_else(|_| "Не получилось.".into());
        }
        if name == "speaker_scenario" {
            let Some(home) = crate::home::get() else { return "Умный дом Джарвиса не запущен.".into() };
            return tokio::task::spawn_blocking(move || crate::home::manage::tool(&home, &a)).await.unwrap_or_else(|_| "Не получилось.".into());
        }
        if name == "ask_gemini_agent" {
            let query = field("query");
            if query.trim().is_empty() {
                return "Не понял, что спросить у агента Gemini.".into();
            }
            let dialog_id = self.store.dialog_profile_id();
            let (s, mut p) = self.store.with(|s| {
                let p = dialog_id
                    .as_deref()
                    .and_then(|id| s.profiles.iter().find(|p| p.id == id))
                    .cloned()
                    .unwrap_or_else(|| s.active_profile());
                (s.clone(), p)
            });
            if p.gemini_agent_id.trim().is_empty() {
                return "Агент Gemini не настроен в этом профиле.".into();
            }
            if self.prompt_access.is_some() {
                // Без предыдущей беседы агента и без личных инструкций профиля.
                p.id.clear();
                p.prompt.clear();
            }
            let instr = if p.prompt.trim().is_empty() {
                "Отвечай кратко и по-русски."
            } else {
                p.prompt.trim()
            };
            let pool = self.gemini_pool.get().cloned();
            return match tokio::time::timeout(
                Duration::from_secs(95),
                crate::gemini_agent::ask(&self.host, &s, &p, instr, &query, pool.as_deref()),
            )
            .await
            {
                Ok(Ok(answer)) => answer,
                Ok(Err(e)) => format!("Агент Gemini не ответил: {e}"),
                Err(_) => "Агент Gemini не успел ответить за 95 секунд.".into(),
            };
        }
        let ch = match name {
            "home_assistant" => Some("homeassistant"),
            "xiaomi_home" => Some("xiaomi"),
            "smart_life" => Some("smartlife"),
            _ => None,
        };
        if let Some(ch) = ch
            && self.ready(ch)
            && (ch != "homeassistant" || self.use_ch(ch))
        {
            let timeout = Duration::from_secs(if ch == "homeassistant" { 25 } else { 15 });
            return match self.vendor(ch, "control", args.into(), timeout).await {
                Ok(v) => {
                    if let Some(event) = home_event_from_args(&a) {
                        crate::led::fire_event(event);
                    }
                    if ch == "homeassistant" && vacuum::starts_cleaning(&a) && a["action"] != "batch" {
                        vacuum::feedback(as_str(&v))
                    } else {
                        as_str(&v)
                    }
                }
                Err(e) => e,
            };
        }
        if name == "play_music"
            && let Some(m) = &self.music
        {
            let q = field("query");
            if q.is_empty() {
                return "Не понял, что включить.".into();
            }
            let user_text = ASKED.try_with(String::clone).ok().or_else(|| self
                .session_ctx
                .lock()
                .unwrap()
                .as_ref()
                .map(|ctx| (ctx.user_turn)().text));
            if let Some(text) = user_text.as_ref().filter(|t| crate::music::command(t).is_some_and(|(op, _, _)| matches!(op, "shuffle" | "dont_recommend" | "allow_recommend")))
                && let Some(control) = &self.music_ctl
            {
                return control(text.clone()).await;
            }
            let normalized = normalize_play_music_query(&q, user_text.as_deref());
            if normalized != q && user_text.is_some() {
                log::info!("play_music: уточнён запрос");
            }
            let src = field("source");
            let mut source = (!src.is_empty()).then_some(src);
            let acc = field("account");
            let account = (!acc.is_empty()).then_some(acc);
            let shorts = a["shorts"] == true || source.as_deref().is_none_or(|s| s == "youtube")
                && (user_text.as_deref().is_some_and(youtube_shorts_intent) || youtube_shorts_intent(&q));
            if shorts {
                source = Some("youtube".into());
            }
            let mut normalized = normalized;
            if !shorts && account.is_none()
                && let Some(user) = user_text.as_deref()
                && let Some(drop_source) = guessed_music(&self.host.music_providers(), &normalized, user)
            {
                if self.prompt_access.is_none() {
                    log::info!("play_music: выбран основной источник");
                }
                normalized = if crate::music::split_shuffle_suffix(&normalized).1 {
                    "музыка вперемешку".into()
                } else {
                    "музыка".into()
                };
                if drop_source {
                    source = None;
                }
            }
            let queue = a.get("queue").and_then(Value::as_bool) == Some(true);
            if source.is_none() && account.is_none() && !queue
                && self.store.with(|s| s.music_source.trim() == "alice" && s.alice_music_enabled())
                && alice_plays_by_default(&self.host.music_providers(), &normalized, user_text.as_deref())
            {
                return "Музыку по умолчанию включает Алиса, здесь ничего не запущено. Сразу вызови alice_command с этой же просьбой, например «включи музыку».".into();
            }
            let speaker = if account.is_none() {
                self.wait_session_speaker(Duration::from_millis(600)).await
            } else {
                None
            };
            if self.prompt_denied() { return "Разрешение на разговор отозвано.".into(); }
            let req = MusicPlayRequest {
                query: normalized,
                shorts,
                source,
                account,
                speaker,
            };
            if queue
                && let Some(mq) = &self.music_queue
            {
                return self.music_call(mq(req)).await;
            }
            return self.music_call(m(req)).await;
        }
        if name == "music_control"
            && let Some(m) = &self.music_ctl
        {
            let c = field("command");
            if c.is_empty() {
                return "Не понял команду для музыки.".into();
            }
            if let Some(control) = &self.music_fast
                && matches!(crate::speakervol::parse_volume_command(&c),
                    Some(crate::speakervol::VolumeAction::Channel(_) | crate::speakervol::VolumeAction::Step(_)))
                && let Some(answer) = self.music_call(control(c.clone())).await
            {
                return answer;
            }
            let mut user_text = ASKED.try_with(String::clone).ok();
            let requested_stop = crate::music::command(&c).is_some_and(|(op, _, _)| op == "stop");
            if user_text.is_none() {
                let ctx = self.session_ctx.lock().unwrap().clone();
                if let Some(ctx) = ctx {
                    let mut turn = (ctx.user_turn)();
                    if requested_stop && crate::music::unfinished_stop(&turn.text) {
                        // GPT Live может отправить инструмент после первого слова и до конца расшифровки.
                        let first = turn.turn_id;
                        for _ in 0..32 {
                            if turn.user_finalized
                                || (!turn.text.is_empty() && !crate::music::unfinished_stop(&turn.text))
                            {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            turn = (ctx.user_turn)();
                            if first != 0 && turn.turn_id != first {
                                return "Реплика уже сменилась.".into();
                            }
                        }
                        if !turn.user_finalized && crate::music::unfinished_stop(&turn.text) {
                            return "Дождись полной расшифровки команды плеера.".into();
                        }
                    }
                    user_text = Some(turn.text);
                }
            }
            if let Some(text) = user_text.as_ref().filter(|t| crate::music::command(t).is_some_and(|(op, _, _)| matches!(op, "shuffle" | "dont_recommend" | "allow_recommend"))) {
                return m(text.clone()).await;
            }
            if requested_stop && let Some(text) = user_text.as_deref()
                && !crate::music::command(text).is_some_and(|(op, _, _)| matches!(op, "stop" | "pause"))
                && fastcmd::norm_text(text).split_whitespace().any(|w| matches!(w, "шафл") || w.starts_with("перемешиван"))
            {
                return "Уточни, как изменить порядок треков, оставив музыку играть.".into();
            }
            let normalized = normalize_music_control_command(&c, user_text.as_deref());
            if normalized != c && user_text.is_some() {
                log::info!("music_control: уточнено направление");
            }
            let reply = self.music_call(m(normalized)).await;
            // Короткая просьба «останови музыку» — это и конец разговора: возвращаться к прежней теме незачем.
            if matches!(reply.as_str(), "Пауза." | "Выключил.") && user_text.as_deref().is_some_and(crate::fastcmd::only_music_stop) {
                self.request_close_after_reply();
            }
            return reply;
        }
        if matches!(name, "recall_conversation" | "edit_memory")
            && let Some(m) = self.memory.as_ref().filter(|m| m.enabled()) {
            let dialog = self.store.dialog_profile_id();
            let s = self.store.get();
            let pid = dialog.clone().unwrap_or_else(|| s.active_profile().id);
            let scope = crate::memory::memory_scope(&self.store, &s, &pid);
            if scope.as_deref() == Some(crate::memory::GUEST_SCOPE) {
                return if name == "recall_conversation" {
                    "Гостей и незнакомые голоса я не запоминаю — вспоминать о них нечего. Так и скажи.".into()
                } else {
                    "Гостей и незнакомые голоса я не запоминаю. Если хочешь, чтобы я тебя помнил, скажи: «запомни, это <имя>».".into()
                };
            }
            let m = m.scoped(scope.as_deref());
            if name == "recall_conversation" {
                let (q, d) = (field("query"), field("date"));
                if q.is_empty() && d.is_empty() {
                    return "Скажи, что вспомнить: ключевые слова или день.".into();
                }
                // Личная память ищет и по общей семейной (если у профильной памяти есть корневая).
                return m.search(&q, &d);
            }
            if name == "edit_memory" {
                let words: Vec<String> = a.get("words").and_then(Value::as_array).map(|w| w.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
                let forget = field("forget");
                let remember = field("remember");
                // «Запомни в семейную память …» (scope: "family") — пишем в общий семейный слой дома.
                if field("scope") == "family" && !remember.is_empty() && forget.is_empty() {
                    return m.add_family(&remember);
                }
                // Своя память у каждого человека: неузнанному голосу не даём переписать имя хозяина.
                let voice_dialog = s.memory.people && self.store.dialog_profile_id().is_some();
                let confident_speaker = self.store.dialog_speaker().is_some_and(|m| m.confident);
                let r = remember.to_lowercase().replace('ё', "е");
                let owner_name_edit = ["имя хозяина", "хозяина зовут", "хозяин по имени", "меня зовут"].iter().any(|p| r.contains(p));
                if voice_dialog && !confident_speaker && owner_name_edit && !remember.is_empty() {
                    log::info!("память: отказ менять имя хозяина — голос не узнан уверенно");
                    return "Голос сейчас не узнан уверенно, поэтому имя хозяина менять не буду. Уточни, кто говорит, или попроси запомнить без имени хозяина.".into();
                }
                return m.edit(&forget, &remember, &words);
            }
        }
        if name == "not_for_me" {
            let ctx = self.session_ctx.lock().unwrap().clone();
            let Some((not_called, user_turn)) = ctx.and_then(|c| Some((c.not_called?, c.user_turn))) else {
                return "Сейчас это недоступно: ответь человеку.".into();
            };
            // Модель решает по звуку и может опередить расшифровку.
            for _ in 0..7 {
                if !user_turn().text.is_empty() { break; }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            return if not_called() { "Разговор закрыт. Молчи." } else { "Отказ: обращаются к тебе. Ответь на эту фразу." }.into();
        }
        if name == "end_conversation" {
            let ctx = self.session_ctx.lock().unwrap().clone();
            let Some(ctx) = ctx else {
                return "Завершение разговора доступно только во время голосового диалога.".into();
            };
            const DENIED: &str = "Отказ: в последней реплике пользователя нет просьбы остановиться или завершить разговор. Завершать разговор по своей инициативе запрещено — продолжай отвечать пользователю.";
            let mut snap = (ctx.user_turn)();
            if !snap.user_finalized && !snap.turn_complete {
                if snap.text.is_empty() && snap.has_recent_input {
                    for _ in 0..7 {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        snap = (ctx.user_turn)();
                        if !snap.text.is_empty() || snap.user_finalized || snap.turn_complete {
                            break;
                        }
                    }
                }
                if !snap.text.is_empty()
                    && !fastcmd::has_user_stop_intent(&snap.text)
                    && !fastcmd::has_stop_negation(&snap.text)
                    && snap.since_last_user_chunk < Duration::from_millis(200)
                {
                    tokio::time::sleep(Duration::from_millis(180)).await;
                    snap = (ctx.user_turn)();
                }
            }
            // Явное «заткнись / завали ебало» в последней реплике — останавливаемся, даже если
            // Gemini уже отметил ход завершённым (он делает это раньше вызова инструмента).
            let explicit_stop = fastcmd::has_user_stop_intent(&snap.text);
            if snap.user_turns == 0
                || snap.text.is_empty()
                || (snap.turn_complete && !explicit_stop)
                || snap.since_last_user_chunk > Duration::from_secs(15)
                || fastcmd::has_stop_negation(&snap.text)
            {
                log::info!("end_conversation отклонён");
                return DENIED.into();
            }
            let approved = if fastcmd::has_user_stop_intent(&snap.text) {
                true
            } else if self
                .last_stop_denied
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(id, t)| *id == snap.turn_id && t == &snap.text)
            {
                false
            } else if let Some(verify) = &ctx.verify_stop_intent {
                match verify(snap.text.clone()).await {
                    Ok(true) => true,
                    Ok(false) => {
                        *self.last_stop_denied.lock().unwrap() = Some((snap.turn_id, snap.text.clone()));
                        false
                    }
                    Err(e) => {
                        log::warn!("end_conversation: проверка реплики не удалась ({}) — отклоняю",
                            crate::llm::prompt_error(e, self.prompt_access.is_some()));
                        false
                    }
                }
            } else {
                false
            };
            if self.prompt_denied() { return "Разрешение на разговор отозвано.".into(); }
            if approved {
                log::info!("end_conversation подтверждён");
                ctx.stop_requested.store(true, std::sync::atomic::Ordering::SeqCst);
                (ctx.stop_session)();
                return "Разговор остановлен по просьбе пользователя. Молчи.".into();
            }
            log::info!("end_conversation отклонён, просьба остановиться не подтверждена");
            return DENIED.into();
        }
        if name == "review_current_wake" {
            if !self.store.train_voice_review() {
                return "Голосовая разметка срабатываний отключена в настройках обучения.".into();
            }
            let label = field("label");
            if !matches!(label.as_str(), "false" | "pos") {
                return "Укажи label: \"false\" или \"pos\".".into();
            }
            let Some(wake) = self
                .session_ctx
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|ctx| ctx.wake.clone())
            else {
                return "Сейчас нет активного пробуждения по слову активации — отмечать нечего.".into();
            };
            if self.host.provider("training").is_err() {
                return "Плагин «Обучение слова» не включён.".into();
            }
            if std::path::Path::new("/data/opt/jarvisd/no-mic").exists() {
                return "Сохранение записей отключено (no-mic).".into();
            }
            let mut bytes = Vec::with_capacity(wake.clip.len() * 2);
            for sample in &wake.clip {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            let pcm_b64 = B64.encode(&bytes);
            let limit = self.store.train_limit_mb();
            return match crate::training_io::call(
                &self.host,
                "training.review_wake",
                json!({
                    "wake_id": wake.wake_id,
                    "profile_id": wake.profile_id,
                    "label": label,
                    "pcm": pcm_b64,
                    "prob": wake.prob,
                    "limit": limit,
                }),
                Duration::from_secs(10),
            )
            .await
            {
                Ok(_) => {
                    log::info!("голосовая разметка wake word: {} -> {}", wake.wake_id, label);
                    if label == "false" {
                        self.request_close_after_reply();
                        "Пометил текущее пробуждение как ложное срабатывание. Коротко подтверди — разговор сразу закроется после твоего ответа.".into()
                    } else {
                        "Подтвердил текущее пробуждение как правильное срабатывание. Коротко подтверди пользователю.".into()
                    }
                }
                Err(e) => format!(
                    "Не удалось сохранить разметку: {e}. Скажи об этом честно и не утверждай, что срабатывание отмечено."
                ),
            };
        }
        if name == "schedule" {
            // A model can translate "не ставь" to cancel. A negative request
            // must leave existing alarms and reminders untouched.
            let ctx = self.session_ctx.lock().unwrap().clone();
            if let Some(ctx) = ctx {
                let mut turn = (ctx.user_turn)();
                for _ in 0..6 {
                    if turn.user_finalized || turn.turn_complete { break; }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    turn = (ctx.user_turn)();
                }
                if fastcmd::keeps_schedule(&turn.text) || fastcmd::wake_confusion(&turn.text) {
                    return "Ничего не менял. События остались как были.".into();
                }
            }
            if self.prompt_denied() { return "Разрешение на разговор отозвано.".into(); }
            if field("action") == "set_default_alarm_music" {
                return match &self.set_default_alarm_music {
                    Some(f) => self.music_call(f()).await,
                    None => "Сейчас нельзя обновить стандартную музыку будильника.".into(),
                };
            }
            if let Some(tm) = &self.timers {
                let mut sched_args = a.clone();
                let context = self.session_ctx.lock().unwrap().clone();
                let mut user_text = context.as_ref().map(|ctx| (ctx.user_turn)().text);
                if matches!(field("action").as_str(), "resume" | "restart" | "snooze" | "extend")
                    && let Some(ctx) = context
                {
                    // Текст Gemini иногда приходит вскоре после вызова инструмента.
                    for _ in 0..6 {
                        let turn = (ctx.user_turn)();
                        user_text = Some(turn.text);
                        if turn.user_finalized || turn.turn_complete || turn.since_last_user_chunk > Duration::from_secs(10)
                            || user_text.as_ref().is_some_and(|t| t.contains("минут") || t.contains("секунд") || t.contains("час")) { break; }
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                }
                if matches!(field("action").as_str(),"cancel"|"dismiss")
                    && let Some(text)=user_text.as_deref() {
                    let n=fastcmd::norm_text(text);
                    if n.split_whitespace().any(|w|matches!(w,"проверь"|"покажи"|"сколько"|"когда"|"какие"|"есть"|"осталось"))
                        && !n.split_whitespace().any(|w|matches!(w,"отмени"|"удали"|"выключи"|"останови"|"отключи"|"убери")) {
                        sched_args=json!({"action":if n.contains("остал") {"remaining"} else {"list"},"kind":sched_args["kind"]});
                    } else if n.contains("не отменяй") || n.contains("не выключай") || n.contains("не удаляй") {
                        return "Оставляю без изменений.".into();
                    } else if n.contains("напомин") && !n.contains("таймер") && !n.contains("будильник") {
                        sched_args["kind"]=json!("reminder");
                    } else if n.contains("таймер") && !n.contains("будильник") && !n.contains("напомин") {
                        sched_args["kind"]=json!("timer");
                    } else if n.contains("будильник") && !n.contains("таймер") && !n.contains("напомин") {
                        sched_args["kind"]=json!("alarm");
                    }
                }
                if normalize_schedule_args(&mut sched_args, user_text.as_deref()) {
                    log::info!("schedule: set_timer → set_alarm");
                }
                let (now, alarm_button_only) = self.store.with(|s| (s.now(), s.alarm_button_only));
                let default_dismiss = if alarm_button_only {
                    crate::timers::DismissMode::Button
                } else {
                    crate::timers::DismissMode::Both
                };
                // Явный вопрос о заданной длительности нельзя подменять остатком
                // или любым действием изменения, даже если модель выбрала неверный action.
                if let Some(text) = user_text.as_deref().filter(|t| crate::timers::asks_timer_duration(t)) {
                    sched_args = json!({"action":"duration", "kind":"timer", "label":text});
                }
                normalize_timer_shift(&mut sched_args, user_text.as_deref(), &now);
                if self.prompt_denied() { return "Разрешение на разговор отозвано.".into(); }
                let reply = tm.handle_tool_with(&sched_args, &now, default_dismiss);
                // «Хорошо, напомню» — и разговор закрывается; текст напоминания озвучится в фоне
                if field("action") == "set_reminder" && reply.starts_with("Напомню ") {
                    self.request_close_after_reply();
                    return reply;
                }
                return reply;
            }
        }
        if name == "bluetooth" && field("action") == "off"
            && let Some(tm) = &self.timers && tm.ringing_is_alarm()
        {
            return tm.handle_tool_with(&json!({"action":"dismiss"}), &self.store.now(), crate::timers::DismissMode::Both);
        }
        if name == "bluetooth" {
            return match field("action").as_str() {
                "pair" => {
                    let name = a.get("name").and_then(Value::as_str).and_then(crate::bluetooth::clean_name);
                    if let Some(name) = &name {
                        let _ = self.store.update(|s| -> Result<(), std::io::Error> {
                            s.bt_name.clone_from(name);
                            Ok(())
                        });
                    }
                    crate::bluetooth::enable_pairing(name.as_deref()).unwrap_or_else(|e| format!("Bluetooth: {e}"))
                }
                "off" => crate::bluetooth::disable().unwrap_or_else(|e| format!("Bluetooth: {e}")),
                "status" => crate::bluetooth::status_reply().await,
                _ => "Неизвестное действие bluetooth.".into(),
            };
        }
        if name == "alice_command"
            && !self.store.with(|s| s.standalone_no_alice)
            && (self.use_ch("alice") || self.store.with(|s| s.alice_music_enabled()))
        {
            let cmd = field("command");
            if cmd.is_empty() {
                return "Не понял команду для Алисы.".into();
            }
            if let Some(question) = fastcmd::clarification(&cmd) {
                return question.into();
            }
            if fastcmd::youtube_request(&cmd) {
                return if self.host.provider("youtube").is_ok() {
                    "Для просьбы включить с YouTube вызови play_music.".into()
                } else {
                    "Для этой команды нужен установленный и включённый плагин YouTube.".into()
                };
            }
            let music = fastcmd::alice_music_request(&fastcmd::strip_lead(&fastcmd::norm_text(&cmd)));
            if music {
                let providers = self.host.music_providers();
                if !crate::music::allow_alice_music(&providers, self.store.with(|s| s.alice_music_enabled()), &cmd) {
                    return if self.music.is_some() && !providers.is_empty() {
                        "Для этого запроса используй play_music с нужным источником.".into()
                    } else {
                        "Для музыки подключите музыкальный плагин или включите Яндекс Музыку в настройках.".into()
                    };
                }
            } else if !self.use_ch("alice") {
                return "Управление умным домом через Алису выключено.".into();
            }
            let schedule = fastcmd::alice_schedule(&cmd);
            if self.timers.is_some()
                && self.store.with(|s| s.native_timers)
                && schedule != fastcmd::AliceSchedule::None
            {
                return "Включены локальные таймеры, будильники и напоминания — для них используй инструмент schedule вместо alice_command.".into();
            }
            let c2 = cmd.clone();
            let is_schedule = schedule == fastcmd::AliceSchedule::Ready;
            let alice_responds = music || is_schedule;
            return match tokio::task::spawn_blocking(move || crate::alice::text(&c2, !alice_responds)).await.unwrap_or_else(|e| Err(e.to_string())) {
                Err(e) => format!("Алиса недоступна: {e}"),
                Ok(()) => {
                    if alice_responds {
                        "Команда передана. Алиса ответит своим голосом. Не утверждай, что команда выполнена.".into()
                    } else {
                        format!("Передал Алисе: «{cmd}». Она выполняет — скажи коротко, что сделано.")
                    }
                }
            };
        }
        if name != "smart_home" {
            let mut weather_args;
            let args = if name == "get_weather" && self.session_ctx.lock().unwrap().as_ref()
                .is_some_and(|ctx| fastcmd::home_weather(&(ctx.user_turn)().text).is_some()) {
                weather_args = a.clone();
                if let Some(obj) = weather_args.as_object_mut() { obj.remove("city"); }
                weather_args.to_string()
            } else { args.to_owned() };
            let speaker = self.wait_session_speaker(Duration::from_millis(600)).await;
            // Живой голос зовёт инструмент и раньше `dialog.thinking`, и без него: реплику берём из разговора.
            let turn = self.session_ctx.lock().unwrap().as_ref().map(|ctx| (ctx.user_turn)())
                .filter(|turn| turn.turn_id != 0 && !turn.text.is_empty());
            if self.prompt_denied() { return "Разрешение на разговор отозвано.".into(); }
            let result = if let Some(access) = self.prompt_access() {
                self.host.call_tool_excluding(name, &args, speaker.as_ref(), turn.as_ref(), skip_plugin, Some(access.plugin())).await
            } else {
                self.host.call_tool_by(name, &args, speaker.as_ref(), turn.as_ref()).await
            };
            if let Some(res) = result {
                if name == "get_weather" {
                    crate::led::show_weather_text(&res);
                }
                return res;
            }
            return "Нет такого инструмента.".into();
        }
        if !self.use_ch("yandex") {
            return "Управление через Яндекс Умный дом выключено.".into();
        }
        match self.yandex("control", args.into(), Duration::from_secs(15)).await {
            Ok(v) => as_str(&v),
            Err(e) => e,
        }
    }
}

const CMD_VERB_STOPWORDS: &[&str] = &[
    "джарвис",
    "пожалуйста",
    "конкретно",
    "включи",
    "выключи",
    "погаси",
    "отключи",
    "зажги",
    "запусти",
    "останови",
    "сделай",
    "поставь",
    "убавь",
    "прибавь",
    "увеличь",
    "уменьши",
    "открой",
    "закрой",
    "отправь",
    "верни",
];

fn device_matches_command(text: &str, device: &Value) -> bool {
    let norm_cmd = fastcmd::norm_text(text);
    if norm_cmd.is_empty() {
        return false;
    }
    let name_raw = device["name"]
        .as_str()
        .or_else(|| device["attributes"]["friendly_name"].as_str())
        .unwrap_or("");
    let name = fastcmd::norm_text(name_raw);
    let kind = device["type"].as_str().unwrap_or("").to_lowercase();
    let model = device["model"].as_str().unwrap_or("").to_lowercase();
    let domain = device["domain"]
        .as_str()
        .or_else(|| device["entity_id"].as_str().and_then(|id| id.split('.').next()))
        .unwrap_or("")
        .to_lowercase();
    let meta = format!("{} {} {} {}", name, kind, model, domain);

    const PAIRS: &[(&[&str], &[&str])] = &[
        (&["пылесос", "пылик", "робот"], &["vacuum"]),
        (&["свет", "ламп", "люстр", "лент", "торшер", "подсвет"], &["light", "lamp", "bulb", "ceiling", "strip"]),
        (&["розетк", "выключат"], &["outlet", "plug", "switch", "relay"]),
        (&["кондиц", "кондей", "кондер"], &["air-conditioner", "air_conditioner", "climate"]),
        (&["увлажнит"], &["humidifier"]),
        (&["очистит"], &["air-purifier", "purifier"]),
        (&["чайник"], &["kettle"]),
        (&["штор", "занавес"], &["curtain", "cover", "blind"]),
        (&["обогрев", "бойлер", "водонагрев"], &["heater", "water_heater"]),
        (&["вентилятор"], &["fan"]),
        (&["телевизор"], &["television", "media_player"]),
        (&["комп", "пк"], &["pc_", "computer", "desktop"]),
        (&["принтер"], &["printer", "bambu", "3d_"]),
        (&["вайфай", "wi-fi", "wifi", "роутер"], &["wifi", "router", "openwrt", "keenetic", "wan"]),
        (&["замок", "двер"], &["lock", "door"]),
        (&["датчик", "температур", "влажност", "мощност", "ватт"], &["sensor", "temperature", "humidity", "power"]),
        (&["погод"], &["weather"]),
        (&["сценари", "скрипт"], &["scene", "script"]),
    ];

    for (cmd_stems, dev_tokens) in PAIRS {
        if cmd_stems.iter().any(|stem| norm_cmd.contains(stem))
            && dev_tokens.iter().any(|tok| meta.contains(tok))
        {
            return true;
        }
    }

    if !name.is_empty() {
        let name_words: Vec<&str> = name.split_whitespace().collect();
        for cw in norm_cmd.split_whitespace() {
            if cw.chars().count() < 4 || CMD_VERB_STOPWORDS.contains(&cw) {
                continue;
            }
            if name_words.iter().any(|nw| {
                nw.chars().count() >= 4
                    && (*nw == cw || nw.starts_with(cw) || cw.starts_with(nw))
            }) {
                return true;
            }
        }
    }
    false
}

/// Исправляет типичную ошибку англоязычных LLM: «перемотай на N секунд» модели переводят как "rewind"
/// и шлют в `music_control` команду «назад на N секунд». Если в последней реплике пользователя
/// просили перемотку без «назад/обратно/отмотай», меняем направление на «вперёд».
pub(crate) fn normalize_music_control_command(command: &str, user_text: Option<&str>) -> String {
    let trimmed = command.trim();
    let cmd_norm = trimmed.to_lowercase().replace('ё', "е");
    let has_back = cmd_norm.contains("назад") || cmd_norm.contains("отмотай");
    if !has_back {
        return trimmed.to_string();
    }
    let Some(user) = user_text.map(str::trim).filter(|s| !s.is_empty()) else {
        return trimmed.to_string();
    };
    let user_norm = fastcmd::norm_text(user);
    let user_mentions_seek = ["перемот", "промот", "мотни", "пропуст", "секунд", "минут"]
        .iter()
        .any(|k| user_norm.contains(k));
    let user_explicitly_back = [
        "назад",
        "обратн",
        "отмот",
        "верни",
        "раньше",
        "предыдущ",
        "прошл",
        "back",
        "rewind",
    ]
    .iter()
    .any(|k| user_norm.contains(k));
    if !user_mentions_seek || user_explicitly_back {
        return trimmed.to_string();
    }

    let has_seek_verb =
        cmd_norm.contains("перемот") || cmd_norm.contains("промот") || cmd_norm.contains("мотни");
    let forward = if has_seek_verb {
        "вперёд"
    } else {
        "перемотай вперёд"
    };
    let fixed = cmd_norm
        .replace("отмотай", "перемотай вперёд")
        .replace("назад", forward);
    fixed.split_whitespace().collect::<Vec<_>>().join(" ")
}

tokio::task_local! {
    /// Просьба из текстового чата. В разговоре голосом её хранит `session_ctx`.
    pub(crate) static ASKED: String;
}

/// Модель подставила «Мою волну» или лайки, хотя их не называли. `true` — сервис тоже не называли,
/// источник модели догадка.
fn guessed_music(providers: &[crate::plugins::MusicProvider], query: &str, user: &str) -> Option<bool> {
    let plain = crate::music::plain_music_query(user);
    let wave = crate::music::wave_query(crate::music::split_shuffle_suffix(query).0);
    let liked = matches!(crate::music::parse_query_intent(query), Some(crate::music::PlayIntent::Liked { .. }));
    if plain && (wave || liked || crate::music::plain_music_query(query)) {
        return Some(crate::music::match_source_hint(providers, user).is_none());
    }
    (wave && !user.trim().is_empty() && !fastcmd::norm_text(user).contains("волн")).then_some(false)
}

fn waits_for_music_request(name: &str, args: &Value) -> bool {
    name == "play_music" || (name == "alice_command" && args["command"].as_str().is_some_and(|command| {
        fastcmd::alice_music_request(&fastcmd::strip_lead(&fastcmd::norm_text(command)))
    }))
}

/// Источник по умолчанию — Алиса: плагин нужен, только если его назвали, дали ссылку
/// или просят лайки либо плейлист.
fn alice_plays_by_default(providers: &[crate::plugins::MusicProvider], query: &str, user_text: Option<&str>) -> bool {
    crate::music::parse_query_intent(query).is_none()
        && !query.contains("://")
        && [Some(query), user_text].into_iter().flatten()
            .all(|t| !fastcmd::youtube_request(t) && crate::music::match_source_hint(providers, t).is_none())
}

/// Не даёт модели потерять признак плейлиста или раздела любимых треков при передаче `query` в `play_music`.
pub(crate) fn normalize_play_music_query(query: &str, user_text: Option<&str>) -> String {
    let mut query = normalize_play_music_target(query, user_text);
    if !query.is_empty()
        && user_text.is_some_and(crate::music::requests_playback_shuffle)
        && !crate::music::split_shuffle_suffix(&query).1
    {
        query.push_str(" вперемешку");
    }
    query
}

fn normalize_play_music_target(query: &str, user_text: Option<&str>) -> String {
    let trimmed = query.trim();
    if trimmed.is_empty() || crate::music::parse_query_intent(trimmed).is_some() {
        return trimmed.to_string();
    }
    let Some(user) = user_text.map(str::trim).filter(|s| !s.is_empty()) else {
        return trimmed.to_string();
    };
    let Some(intent) = crate::music::parse_play_intent_any_source(user) else {
        return trimmed.to_string();
    };
    let query_norm = fastcmd::norm_text(trimmed);
    if query_norm.is_empty() {
        return trimmed.to_string();
    }
    match intent {
        crate::music::PlayIntent::Playlist {
            query: user_pl,
            shuffle,
        } => {
            if !user_pl.is_empty()
                && (query_norm == user_pl
                    || query_norm.contains(&user_pl)
                    || user_pl.contains(&query_norm))
                && !query_norm.starts_with("плейлист ")
                && !query_norm.starts_with("мой плейлист ")
            {
                let mut out = format!("плейлист {trimmed}");
                if shuffle
                    && !query_norm.contains("перемеш")
                    && !query_norm.contains("случайном порядке")
                    && !query_norm.contains("рандом")
                {
                    out.push_str(" вперемешку");
                }
                return out;
            }
        }
        crate::music::PlayIntent::Liked { shuffle } => {
            let has_artist_sep =
                trimmed.contains(" - ") || trimmed.contains(" — ") || trimmed.contains(" – ");
            let liked_or_generic = [
                "лайк",
                "понравивш",
                "любим",
                "мне нравится",
                "избран",
                "музыка",
                "музыку",
                "favorites",
                "liked",
            ]
            .iter()
            .any(|k| query_norm.contains(k));
            if !has_artist_sep && liked_or_generic {
                return if shuffle {
                    "мои лайки вперемешку".to_string()
                } else {
                    "мои лайки".to_string()
                };
            }
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambilight_waits_for_the_local_command_before_cloud_execution() {
        for name in ["set_ambilight", "set_lamp", "schedule", "delayed_action"] {
            assert!(waits_for_local_command(name));
        }
        assert!(!waits_for_local_command("play_music"));
    }

    #[tokio::test]
    async fn plugin_music_does_not_fall_back_to_alice_home() {
        let dir = std::env::temp_dir().join(format!("jarvis-music-home-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store);

        for text in ["включи новогодний плейлист", "Джарвис, включи музыку", "дальше", "поставь на паузу"] {
            assert_eq!(fastcmd::alice_skill_for(text, false), None, "{text}");
            assert_eq!(tools.home_command(text).await, None, "{text}");
        }
        assert!(fastcmd::alice_skill_for("включи музыку", true).is_some());
        assert!(fastcmd::alice_skill_for("поставь таймер на пять минут", false).is_some());
        for text in ["включи свет", "включи обогреватель", "запусти сценарий вечер"] {
            assert_eq!(tools.home_command(text).await.as_deref(), Some(text), "{text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn home_light_events_from_commands_and_tool_args() {
        assert_eq!(home_event_from_text("Включи свет на кухне"), Some("home_on"));
        assert_eq!(home_event_from_text("выключи свет"), Some("home_off"));
        assert_eq!(home_event_from_text("погаси лампу"), Some("home_off"));
        assert_eq!(home_event_from_text("какая температура"), None);
        assert_eq!(home_event_from_args(&json!({"action": "turn_on", "entity": "light.kitchen"})), Some("home_on"));
        assert_eq!(home_event_from_args(&json!({"commands": {"switch_led": false}})), Some("home_off"));
        assert_eq!(home_event_from_args(&json!({"op": "status"})), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_talk_does_not_wait_for_a_slow_smart_home() {
        let slow = |ms: u64| async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            Some(FastHomeReply { route: "Home Assistant", answer: "Готово.".into(), ok: true, silent: true })
        };
        for talk in ["как дела у тебя", "да серьёзно", "расскажи про кошек и собак", "кто написал войну и мир"] {
            let at = tokio::time::Instant::now();
            assert!(unless_talking(talk, slow(6000)).await.is_none(), "{talk}");
            assert_eq!(at.elapsed(), TALK_WAIT, "{talk}");
            assert!(unless_talking(talk, slow(1500)).await.is_some(), "своё название сценария: {talk}");
        }
        for command in ["выключи свет", "Джарвис, сделай потеплее", "приглуши торшер", "какая температура в спальне", "подними шторы"] {
            assert!(unless_talking(command, slow(5500)).await.is_some(), "{command}");
        }
    }

    /// «Останови музыку» посреди разговора: модель ставит паузу, и разговор закрывается.
    #[tokio::test]
    async fn a_short_music_stop_closes_the_talk_after_the_reply() {
        let dir = std::env::temp_dir().join(format!("jarvis-tools-mstop-{}", crate::settings::rand_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::settings::Store::open(dir.join("settings.json")).unwrap();
        let mut tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store);
        tools.music_ctl = Some(Arc::new(|command: String| {
            Box::pin(async move { if command.contains("пауз") || command.contains("останов") { "Пауза.".to_string() } else { "Следующий трек.".to_string() } })
        }));
        for (said, command, closes) in [
            ("Джарвис, останови музыку", "останови музыку", true),
            ("поставь на паузу", "пауза", true),
            ("останови музыку и расскажи анекдот про кота", "останови музыку", false),
            ("следующий трек", "следующий трек", false),
        ] {
            let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut ctx = test_voice_ctx({ let f = closed.clone(); Arc::new(move || f.store(true, std::sync::atomic::Ordering::SeqCst)) }, None);
            let text = said.to_string();
            ctx.user_turn = Arc::new(move || crate::session::UserTurnSnapshot {
                recent: Vec::new(), turn_id: 1, text: text.clone(), user_turns: 2, turn_complete: true, user_finalized: true,
                since_last_user_chunk: Duration::from_millis(400), has_recent_input: false,
            });
            let _guard = tools.enter_voice_session(ctx);
            let reply = tools.call("music_control", &json!({"command": command}).to_string()).await;
            assert!(!reply.is_empty());
            assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), closes, "{said}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    fn test_voice_ctx(
        close_after_reply: Arc<dyn Fn() + Send + Sync>,
        wake: Option<ActiveWake>,
    ) -> VoiceSessionContext {
        VoiceSessionContext {
            wake_phrase: String::new(),
            close_after_reply,
            stop_session: Arc::new(|| {}),
            stop_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            user_turn: Arc::new(|| crate::session::UserTurnSnapshot {
                recent: Vec::new(),
                turn_id: 0,
                text: String::new(),
                user_turns: 0,
                turn_complete: false,
                user_finalized: false,
                since_last_user_chunk: Duration::MAX,
                has_recent_input: false,
            }),
            claim_schedule: Arc::new(|_| true),
            verify_stop_intent: None,
            not_called: None,
            called: None,
            wake,
            speaker: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_stop_waits_for_the_rest_of_the_shuffle_request() {
        let dir = std::env::temp_dir().join(format!("jarvis-music-stop-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let mut tools = Tools::new(host, store);
        tools.music_ctl = Some(Arc::new(|text| Box::pin(async move { text })));
        let began = tokio::time::Instant::now();
        let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
        ctx.user_turn = Arc::new(move || {
            let finalized = began.elapsed() >= Duration::from_millis(150);
            crate::session::UserTurnSnapshot {
                turn_id: 1,
                text: if finalized { "Выключи, отключи перемешивание" } else { "Выключи" }.into(),
                user_turns: 1,
                recent: Vec::new(),
                turn_complete: false,
                user_finalized: finalized,
                since_last_user_chunk: Duration::ZERO,
                has_recent_input: true,
            }
        });
        let _guard = tools.enter_voice_session(ctx);
        assert_eq!(tools.call("music_control", r#"{"command":"выключи музыку"}"#).await, "Выключи, отключи перемешивание");
        assert_eq!(ASKED.scope("выключи музыку".into(),
            tools.call("music_control", r#"{"command":"выключи музыку"}"#)).await, "выключи музыку");
        for text in ["", "выключи музыку"] {
            let mut immediate_ctx = test_voice_ctx(Arc::new(|| {}), None);
            let text_owned = text.to_string();
            immediate_ctx.user_turn = Arc::new(move || crate::session::UserTurnSnapshot {
                turn_id: 2,
                text: text_owned.clone(),
                user_turns: 1,
                recent: Vec::new(),
                turn_complete: false,
                user_finalized: false,
                since_last_user_chunk: Duration::ZERO,
                has_recent_input: true,
            });
            let _guard = tools.enter_voice_session(immediate_ctx);
            let t0 = tokio::time::Instant::now();
            assert_eq!(tools.call("music_control", r#"{"command":"выключи музыку"}"#).await, "выключи музыку");
            assert!(t0.elapsed() < Duration::from_millis(50), "text={text:?} unexpectedly waited {:?}", t0.elapsed());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn plugin_skill_is_inline_scoped_and_revocable() {
        let dir = std::env::temp_dir().join(format!("jarvis-skills-{}", crate::settings::rand_hex(6)));
        let path = dir.join("plugins/demo");
        let skill = path.join("skills/music");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(path.join("plugin.json"), json!({
            "id":"demo","name":"Demo","kind":"lua","category":"fun","main":"main.lua","permissions":["tools","tools.skills"]
        }).to_string()).unwrap();
        std::fs::write(path.join("main.lua"), r#"return {tools={{name="mix_queue", description="shuffle",
            parameters={type="object",properties={}},handler=function() return "ok" end}}}"#).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: music\ndescription: Управление музыкой и очередью\n---\nПеремешивание — mix_queue\n\n## Примеры\nDetailed example").unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let tools = Tools::new(host.clone(), store);
        let (_, defs) = tools.prepare().await;
        let d = defs.iter().find(|d| d["name"] == "get_skill").unwrap();
        assert!(d["description"].as_str().unwrap().contains("demo/music — Управление музыкой и очередью\nПеремешивание — mix_queue"));
        assert!(!d.to_string().contains("Detailed example"));
        let args = r#"{"id":"demo/music"}"#;
        assert!(tools.call("get_skill", args).await.contains("Detailed example"));
        assert!(!tools.call("get_skill", r#"{"id":"../demo/music"}"#).await.contains("Detailed example"));
        assert!(host.skill_definition(None, Some("demo")).is_none());
        assert!(!tools.prepare_except(Some("demo")).await.1.iter().any(|d| d["name"]=="get_skill"));
        assert!(!tools.call_except("get_skill", args, Some("demo")).await.contains("Detailed example"));
        host.stop("demo").await;
        assert!(!tools.call("get_skill", args).await.contains("Detailed example"));
        assert!(!tools.prepare().await.1.iter().any(|d| d["name"]=="get_skill"));
        std::fs::remove_dir_all(dir).unwrap();
    }


    #[cfg(feature = "lua")]
    #[tokio::test]
    async fn existing_skill_tool_keeps_its_name_and_calls_when_a_guide_appears_and_leaves() {
        let dir = std::env::temp_dir().join(format!("jarvis-skills-existing-{}", crate::settings::rand_hex(6)));
        for (id, name, permissions) in [
            ("old", "get_skill", vec!["tools"]),
            ("demo", "mix_queue", vec!["tools", "tools.skills"]),
        ] {
            let path = dir.join("plugins").join(id);
            let folder = path.join("skills").join(id);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(path.join("plugin.json"), json!({
                "id":id,"name":id,"kind":"lua","category":"fun","main":"main.lua","permissions":permissions
            }).to_string()).unwrap();
            let lua = r#"return {tools={{name="TOOL",description="existing",parameters={type="object",
                properties={}},handler=function() return "original" end}}}"#;
            std::fs::write(path.join("main.lua"), lua.replace("TOOL", name)).unwrap();
            std::fs::write(folder.join("SKILL.md"),
                format!("---\nname: {id}\ndescription: example\n---\nPrivate guide")).unwrap();
        }
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        let tools = Tools::new(host.clone(), store);
        assert!(host.inner.lock().unwrap().plugins["old"].manifest.skills.is_empty());
        for _ in 0..2 {
            let defs = tools.definitions().await;
            let mut selected = defs.iter().filter(|d| d["name"] == "get_skill");
            assert_eq!(selected.next().unwrap()["description"], "existing");
            assert!(selected.next().is_none());
            assert_eq!(tools.call("get_skill", "{}").await, "original");
            host.stop("demo").await;
        }
        host.stop_all().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    #[cfg(feature = "lua")]
    async fn prompt_tools_filter_both_definitions_and_calls_until_revocation() {
        use crate::plugins::dialog_access::PromptOptions;
        let dir = std::env::temp_dir().join(format!("jarvis-prompt-tools-{}", crate::settings::rand_hex(6)));
        for (id, name) in [("starter", "own_tool"), ("reader", "read_sensor"), ("voice", "voice_tool")] {
            let path = dir.join("plugins").join(id);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("plugin.json"), json!({
                "id":id, "name":id, "kind":"lua", "category":"fun", "main":"main.lua",
                "permissions":["tools", "dialog.start", "dialog.prompt", "dialog.tools"]
            }).to_string()).unwrap();
            let source = r#"local function tool(name)
                return {name=name, description='x', parameters={type='object', properties={}},
                    handler=function() return 'ID' end}
            end
            return {tools={tool('NAME'), tool('common_tool')}}"#;
            std::fs::write(path.join("main.lua"), source.replace("ID", id).replace("NAME", name)).unwrap();
        }
        let store = Store::open(dir.join("settings.json")).unwrap();
        store.update::<std::io::Error>(|s| { s.context.dynamic_via_tool = true; Ok(()) }).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        host.load().await;
        host.set_dialog_start_allowed("starter", true).unwrap();
        host.set_dialog_prompt_allowed("starter", true).unwrap();
        host.set_dialog_tools_allowed("starter", true).unwrap();
        let mut normal = Tools::new(host.clone(), store);
        normal.set_default_alarm_music = Some(Arc::new(|| panic!("отозванный вызов дошёл до будильника")));
        let options = PromptOptions { memory: false, tools: true };
        let access = PromptAccess::new(&host, "starter", options);
        let tools = normal.for_prompt(access.clone());
        let defs = tools.definitions_except(Some("voice")).await;
        let has = |name: &str| defs.iter().any(|d| d["name"] == name);
        assert!(has("read_sensor") && has("get_speaker_volume") && has("common_tool"));
        assert!(!has("own_tool") && !has("voice_tool") && !has("recall_conversation") && !has("edit_memory"));
        let context = defs.iter().find(|d| d["name"] == "get_context").unwrap();
        assert_eq!(context["parameters"]["properties"]["section"]["enum"], json!(["time", "home", "all"]));
        assert_eq!(normal.call("own_tool", "{}").await, "starter");
        assert_eq!(tools.call("read_sensor", "{}").await, "reader");
        assert_eq!(tools.call_except("common_tool", "{}", Some("voice")).await, "reader");
        for name in ["own_tool", "voice_tool"] {
            assert_eq!(tools.call_except(name, "{}", Some("voice")).await, "Нет такого инструмента.");
        }
        for name in ["recall_conversation", "edit_memory"] {
            assert!(tools.call(name, "{}").await.contains("недоступен"));
        }
        assert!(tools.call("get_context", r#"{"section":"memory"}"#).await.contains("недоступен"));
        assert!(tools.call("get_context", r#"{"section":"all"}"#).await.starts_with("Сейчас "));
        let _session = normal.enter_voice_session(test_voice_ctx(Arc::new(|| {}), None));
        let pending = tools.call("schedule", r#"{"action":"set_default_alarm_music"}"#);
        tokio::pin!(pending);
        assert!(tokio::time::timeout(Duration::from_millis(5), &mut pending).await.is_err());
        host.set_dialog_tools_allowed("starter", false).unwrap();
        assert!(pending.await.contains("отозвано"));
        assert!(tools.definitions().await.is_empty());
        assert!(tools.call("read_sensor", "{}").await.contains("недоступен"));
        host.set_dialog_tools_allowed("starter", true).unwrap();
        access.close();
        assert!(tools.definitions().await.is_empty());
        assert_eq!(normal.call("read_sensor", "{}").await, "reader");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn tools_wait_until_the_name_is_checked() {
        let dir = std::env::temp_dir().join(format!("jarvis-called-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store);
        for named in [true, false] {
            let called = Arc::new(std::sync::OnceLock::new());
            let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
            ctx.called = Some(called.clone());
            let _guard = tools.enter_voice_session(ctx);
            let args = r#"{"lamp":"фонарь"}"#;
            assert!(tokio::time::timeout(Duration::from_millis(120), tools.call("set_lamp", args)).await.is_err(), "имя ещё ищут");
            // Отложенная просьба и чат тем временем работают.
            let chat = || ASKED.scope(String::new(), tools.call("set_lamp", args));
            assert!(!tokio::time::timeout(Duration::from_millis(120), chat()).await.unwrap().contains("послышалось"));
            called.set(named).unwrap();
            assert_eq!(tools.call("set_lamp", args).await.contains("послышалось"), !named);
            assert!(!chat().await.contains("послышалось"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #464: команду колонок выполняет локальный разбор. Модели нельзя говорить, что она «для другой
    /// колонки»: фраза могла быть и для этой, и модель переспрашивала «Какую колонку включить?».
    #[tokio::test]
    async fn speaker_command_refusal_does_not_invite_a_question() {
        let dir = std::env::temp_dir().join(format!("jarvis-house-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store);
        let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
        ctx.user_turn = Arc::new(|| crate::session::UserTurnSnapshot {
            turn_id: 1,
            text: "какие колонки дома".into(),
            user_turns: 1,
            recent: vec![],
            since_last_user_chunk: Duration::from_secs(1),
            user_finalized: true,
            turn_complete: true,
            has_recent_input: true,
        });
        let _guard = tools.enter_voice_session(ctx);
        assert_eq!(tools.call("play_music", r#"{"query":"музыка"}"#).await,
            "Команду обрабатывает колонка. Не повторяй действие, не переспрашивай и не озвучивай подтверждение.");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn model_may_keep_quiet_only_when_it_was_not_called() {
        let dir = std::env::temp_dir().join(format!("jarvis-quiet-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store);
        let offered = |defs: Vec<Value>| defs.iter().any(|d| d["name"] == "not_for_me");
        assert!(tools.call("not_for_me", "{}").await.contains("ответь"));
        {
            // Разговор открыли кнопкой: имени в первой фразе нет.
            let _guard = tools.enter_voice_session(test_voice_ctx(Arc::new(|| {}), None));
            assert!(!offered(tools.definitions().await));
        }
        for (allowed, answer) in [(true, "Молчи"), (false, "Отказ")] {
            let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
            ctx.not_called = Some(Arc::new(move || allowed));
            let _guard = tools.enter_voice_session(ctx);
            assert!(offered(tools.definitions().await));
            assert!(tools.call("not_for_me", "{}").await.contains(answer));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn model_knows_only_the_lamps_this_speaker_has() {
        use crate::led_scene::Lamp;
        assert!(lamp_def(&[]).is_none());
        assert_eq!(lamp_def(Lamp::ALL).unwrap(), def("set_lamp"));
        let lava = lamp_def(&[Lamp::Lava]).unwrap();
        assert_eq!(lava["parameters"]["properties"]["lamp"]["enum"], json!(["lava", "off"]));
        assert!(!lava["description"].as_str().unwrap().contains("candle"));
    }

    #[tokio::test]
    async fn live_volume_has_one_owner_even_if_the_model_picks_the_wrong_tool() {
        let dir = std::env::temp_dir().join(format!("jarvis-live-volume-{}", crate::settings::rand_hex(6)));
        let store = Store::open(dir.join("settings.json")).unwrap();
        let tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store);
        let dialog = Arc::new(crate::session::Dialog::new(Arc::new(crate::journal::Journal::default()), "ChatGPT", ""));
        let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
        ctx.wake_phrase = "Робот".into();
        ctx.user_turn = { let d = dialog.clone(); Arc::new(move || d.user_turn_snapshot()) };
        let _guard = tools.enter_voice_session(ctx);
        for text in ["Робот, сделай потише", "говори громче", "громкость музыки 25 процентов"] {
            dialog.on_streamed_user_final(text);
            assert!(tools.taken_by_speaker("set_speaker_volume", r#"{"level":3}"#).await.is_some());
            assert!(tools.taken_by_speaker("music_control", r#"{"command":"тише"}"#).await.is_some());
            dialog.finish_for_readback();
        }
        assert!(!tools.speaker_handles("какая громкость музыки?"));
        let question = "Робот, громкость музыки 25 процентов?";
        dialog.on_streamed_user_final(question);
        assert!(!tools.speaker_handles_transcript(question, &fastcmd::command_for_phrase(question, "Робот")));
        assert!(tools.taken_by_speaker("set_speaker_volume", r#"{"level":3}"#).await.unwrap().contains("вопрос"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn timer_is_set_once_when_the_speaker_or_the_model_already_took_it() {
        let dir = std::env::temp_dir().join(format!("jarvis-claim-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host, store);
        let args = r#"{"action":"set_timer","minutes":5}"#;
        assert!(tools.taken_by_speaker("schedule", args).await.is_none(), "вне разговора решает только модель");

        let dialog = Arc::new(crate::session::Dialog::new(Arc::new(crate::journal::Journal::default()), "ChatGPT", ""));
        let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
        ctx.user_turn = { let d = dialog.clone(); Arc::new(move || d.user_turn_snapshot()) };
        ctx.claim_schedule = { let d = dialog.clone(); Arc::new(move |key| d.claim_cloud_schedule(key)) };
        let _guard = tools.enter_voice_session(ctx);

        // GPT Live может начать делегирование до завершения локального разбора.
        dialog.on_streamed_user_final("Джарвис Включи секундомер");
        dialog.note_tool_call();
        assert!(tools.speaker_handles("Включи секундомер"));
        assert!(tools.taken_by_speaker("schedule", args).await.is_some());
        assert!(dialog.claim_local_schedule());
        dialog.finish_for_readback();

        // модель первая, повтор того же вызова не ставит второй таймер
        dialog.on_streamed_user_final("поставь таймер на пять минут");
        assert!(tools.taken_by_speaker("schedule", args).await.is_none());
        assert!(tools.taken_by_speaker("schedule", args).await.is_some());
        assert!(!dialog.claim_local_schedule());

        // колонка первая: модель только узнаёт, что команда уже выполнена
        dialog.finish_for_readback();
        dialog.on_streamed_user_final("поставь ещё один таймер");
        assert!(dialog.claim_local_schedule());
        assert!(tools.taken_by_speaker("schedule", args).await.is_some());
        assert!(tools.taken_by_speaker("home_assistant", "{}").await.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_music_start_waits_for_the_transcript() {
        assert!(waits_for_music_request("play_music", &json!({})));
        assert!(waits_for_music_request("alice_command", &json!({"command":"Включи мою музыку!"})));
        for command in ["стоп", "поставь музыку на паузу", "включи свет", "поставь таймер на минуту"] {
            assert!(!waits_for_music_request("alice_command", &json!({"command":command})), "{command}");
        }
        assert!(!waits_for_music_request("music_control", &json!({"command":"стоп"})));
    }

    #[tokio::test(start_paused = true)]
    async fn early_music_tool_does_not_follow_the_next_turn() {
        let dir = std::env::temp_dir().join(format!("jarvis-music-turn-{}", crate::settings::rand_hex(6)));
        let store = Store::open(dir.join("settings.json")).unwrap();
        let tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store);
        let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
        let empty = ctx.user_turn.clone();
        let start = tokio::time::Instant::now();
        ctx.user_turn = Arc::new(move || {
            let mut turn = empty();
            if start.elapsed() >= Duration::from_millis(100) {
                turn.turn_id = 2;
                turn.text = "стоп".into();
                turn.user_finalized = true;
            } else if start.elapsed() >= Duration::from_millis(50) {
                turn.turn_id = 1;
            }
            turn
        });
        let _guard = tools.enter_voice_session(ctx);
        assert_eq!(tools.call("play_music", "{}").await, "Реплика уже сменилась.");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn early_music_tool_leaves_personal_music_to_the_speaker() {
        let dir = std::env::temp_dir().join(format!("jarvis-music-tool-{}", crate::settings::rand_hex(6)));
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host, store);
        let dialog = Arc::new(crate::session::Dialog::new(
            Arc::new(crate::journal::Journal::default()), "gemini", "",
        ));
        let mut ctx = test_voice_ctx(Arc::new(|| {}), None);
        ctx.wake_phrase = "компьютер".into();
        ctx.user_turn = { let dialog = dialog.clone(); Arc::new(move || dialog.user_turn_snapshot()) };
        let _guard = tools.enter_voice_session(ctx);

        dialog.on_user("Компьютер, включи мою");
        let (reply, ()) = tokio::join!(
            tools.call("play_music", r#"{"query":"музыка","source":"youtube"}"#),
            async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                dialog.on_streamed_user_final("Компьютер, включи мою музыку");
            },
        );
        assert!(reply.starts_with("Команду обрабатывает колонка."), "{reply}");

        dialog.finish_for_readback();
        dialog.on_streamed_user_final("включи мою музыку на ютубе");
        let explicit = tools.call("play_music", r#"{"query":"мои лайки","source":"youtube"}"#).await;
        assert!(!explicit.starts_with("Команду обрабатывает колонка."), "{explicit}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn defs_load() {
        for n in ["get_battery_status", "home_assistant", "xiaomi_home", "smart_life", "alice_command", "smart_home", "recall_conversation", "edit_memory", "get_context", "get_time", "review_current_wake", "not_for_me", "end_conversation", "schedule", "bluetooth", "show_mood", "show_eyes", "set_lamp", "delayed_action"] {
            assert_eq!(super::def(n)["name"], n, "{n}");
        }
        // Вопрос о громкости не должен её менять (#417): у чтения нет параметров, у установки уровень обязателен.
        assert_eq!(super::def("get_speaker_volume")["parameters"]["properties"], json!({}));
        assert_eq!(super::def("set_speaker_volume")["parameters"]["required"], json!(["level"]));
    }

    #[test]
    fn device_matches_command_routes_xiaomi_and_ha_away_from_alice() {
        let vacuum = json!({
            "name": "Mijia Robot Vacuum 5",
            "room": "",
            "type": "urn:miot-spec-v2:device:vacuum:0000A006:xiaomi-ov31:1",
            "model": "xiaomi.vacuum.ov31"
        });
        assert!(device_matches_command("включи пылесос в спальне конкретно в спальне", &vacuum));
        assert!(!device_matches_command("выключи свет на кухне", &vacuum));

        let ha_light = json!({
            "entity_id": "light.kitchen_ceiling",
            "attributes": {"friendly_name": "Люстра кухня"}
        });
        assert!(device_matches_command("выключи свет на кухне", &ha_light));
        assert!(!device_matches_command("включи кондиционер", &ha_light));
    }

    #[tokio::test]
    async fn only_explicit_ha_selection_can_change_the_default_through_tools() {
        let dir = std::env::temp_dir().join(format!("jarvis-prof-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());

        let mut tools = Tools::new(host.clone(), store.clone());
        assert!(tools.select_profile_from_ha("детский").is_err());

        // Add second profile ("Детский", id="p2").
        store
            .update(|s| -> std::io::Result<()> {
                s.profiles.push(crate::settings::Profile {
                    id: "p2".into(),
                    name: "Детский".into(),
                    prompt: "kid".into(),
                    ..Default::default()
                });
                Ok(())
            })
            .unwrap();

        let switched_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let close_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        tools.on_profile_switch = Some({
            let f = switched_flag.clone();
            Arc::new(move || f.store(true, std::sync::atomic::Ordering::SeqCst))
        });
        let _guard = tools.enter_voice_session(test_voice_ctx(
            {
                let f = close_flag.clone();
                Arc::new(move || f.store(true, std::sync::atomic::Ordering::SeqCst))
            },
            None,
        ));

        // A stale model session must not change the default or end the current turn.
        assert!(super::def("switch_profile").is_null());
        assert!(!crate::plugins::valid_tool_name("switch_profile"));
        assert!(!tools.definitions().await.iter().any(|d| d["name"] == "switch_profile"));
        let context = tools.context().await;
        assert!(!context.contains("switch_profile") && !context.contains("Детский"));
        let reply = tools.call("switch_profile", r#"{"profile":"p2"}"#).await;
        assert_eq!(reply, "Нет такого инструмента.");
        assert_eq!(store.with(|s| s.active.clone()), "p1");
        assert!(!switched_flag.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!close_flag.load(std::sync::atomic::Ordering::SeqCst));

        // Switch via inflected Russian query ("на детский профиль").
        let msg = tools.select_profile_from_ha("на детский профиль").unwrap();
        assert!(msg.contains("Детский"));
        assert_eq!(store.with(|s| s.active.clone()), "p2");
        assert!(switched_flag.load(std::sync::atomic::Ordering::SeqCst));
        assert!(close_flag.load(std::sync::atomic::Ordering::SeqCst));

        // Switch back by exact profile id ("p1").
        let msg_back = tools.select_profile_from_ha("p1").unwrap();
        assert!(msg_back.contains("Джарвис"));
        assert_eq!(store.with(|s| s.active.clone()), "p1");

        // Ambiguous partial match reports all candidates instead of guessing.
        store
            .update(|s| -> std::io::Result<()> {
                s.profiles.push(crate::settings::Profile {
                    id: "p3".into(),
                    name: "Взрослый 1".into(),
                    ..Default::default()
                });
                s.profiles.push(crate::settings::Profile {
                    id: "p4".into(),
                    name: "Взрослый 2".into(),
                    ..Default::default()
                });
                Ok(())
            })
            .unwrap();
        let err = tools.select_profile_from_ha("взрослый").unwrap_err();
        assert!(err.contains("Взрослый 1") && err.contains("Взрослый 2"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn review_current_wake_respects_toggle_and_non_wake_sessions() {
        let dir = std::env::temp_dir().join(format!("jarvis-wake-tool-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host.clone(), store.clone());

        // Disabled by default (train_voice_review == false): tool is hidden and call refuses honestly.
        assert!(!tools.has_active_wake_review());
        assert!(!tools.definitions().await.iter().any(|d| d["name"] == "review_current_wake"));
        let res_off = tools.call("review_current_wake", r#"{"label":"false"}"#).await;
        assert!(res_off.contains("отключена"));

        // Enabled setting, but no wake context (e.g. button/panel session): still hidden and refuses.
        store
            .update(|s| -> std::io::Result<()> {
                s.train_voice_review = true;
                Ok(())
            })
            .unwrap();
        let _guard = tools.enter_voice_session(test_voice_ctx(Arc::new(|| {}), None));
        assert!(!tools.has_active_wake_review());
        let res_no_wake = tools.call("review_current_wake", r#"{"label":"false"}"#).await;
        assert!(res_no_wake.contains("отмечать нечего"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fast_reply_parsing_and_compound_home_split() {
        let ok_rep = parse_fast_reply(
            "Home Assistant",
            &json!({"handled": true, "ok": true, "silent": true, "answer": "Свет зал: включено."}),
        )
        .unwrap();
        assert_eq!(ok_rep.route, "Home Assistant");
        assert!(ok_rep.ok && ok_rep.silent);

        let err_rep = parse_fast_reply(
            "Smart Life",
            &json!({"handled": true, "answer": "Не получилось: Лампа."}),
        )
        .unwrap();
        assert!(!err_rep.ok && !err_rep.silent);

        assert!(parse_fast_reply("Xiaomi Home", &json!({"handled": false, "answer": ""})).is_none());

        assert_eq!(
            split_compound_home("выключи свет на кухне и закрой шторы"),
            Some(("выключи свет на кухне", "закрой шторы"))
        );
        assert_eq!(split_compound_home("включи свет на кухне и в спальне"), None);
        assert_eq!(split_compound_home("включи свет и музыки и закрой шторы"), None);

        let combined = combine_fast_replies(
            FastHomeReply {
                route: "Home Assistant",
                answer: "Готово.".into(),
                ok: true,
                silent: true,
            },
            FastHomeReply {
                route: "Smart Life",
                answer: "Готово.".into(),
                ok: true,
                silent: true,
            },
        );
        assert_eq!(combined.route, "Умный дом");
        assert!(combined.ok && combined.silent);
        assert_eq!(combined.answer, "Готово.");
    }

    #[tokio::test]
    async fn end_conversation_guards_against_self_initiated_stop() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!("jarvis-stop-guard-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host, store);

        // 1. Hidden outside voice session and refused on direct call.
        assert!(!tools.definitions().await.iter().any(|d| d["name"] == "end_conversation"));
        let out_res = tools.call("end_conversation", "{}").await;
        assert!(out_res.contains("только во время голосового"));

        let mk_snap = |turn_id: i64, text: &str| crate::session::UserTurnSnapshot {
            recent: Vec::new(),
            turn_id,
            text: text.to_string(),
            user_turns: 1,
            turn_complete: false,
            user_finalized: true,
            since_last_user_chunk: Duration::from_millis(400),
            has_recent_input: true,
        };

        let snap_state = Arc::new(Mutex::new(mk_snap(1, "")));
        let stop_fired = Arc::new(AtomicBool::new(false));
        let stop_requested = Arc::new(AtomicBool::new(false));
        let verifier_calls = Arc::new(AtomicUsize::new(0));
        let verifier_result = Arc::new(Mutex::new(Ok(false)));

        let _guard = tools.enter_voice_session(VoiceSessionContext {
            wake_phrase: String::new(),
            close_after_reply: Arc::new(|| {}),
            stop_session: {
                let sf = stop_fired.clone();
                Arc::new(move || sf.store(true, Ordering::SeqCst))
            },
            stop_requested: stop_requested.clone(),
            user_turn: {
                let s = snap_state.clone();
                Arc::new(move || s.lock().unwrap().clone())
            },
            claim_schedule: Arc::new(|_| true),
            verify_stop_intent: Some({
                let calls = verifier_calls.clone();
                let res = verifier_result.clone();
                Arc::new(move |_text| {
                    let calls = calls.clone();
                    let res = res.clone();
                    Box::pin(async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        res.lock().unwrap().clone()
                    })
                })
            }),
            not_called: None,
            called: None,
            wake: None,
            speaker: None,
        });
        assert!(tools.definitions().await.iter().any(|d| d["name"] == "end_conversation"));

        // 2. Explicit slang stop phrase approved by Layer 1 with 0 Layer-2 calls.
        *snap_state.lock().unwrap() = mk_snap(2, "Бля, ебало завали своё.");
        let r2 = tools.call("end_conversation", "{}").await;
        assert!(r2.contains("остановлен"), "{r2}");
        assert!(stop_requested.load(Ordering::SeqCst));
        assert!(stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 0);

        // Reset session flags for subsequent subcases.
        stop_requested.store(false, Ordering::SeqCst);
        stop_fired.store(false, Ordering::SeqCst);

        // 3. Creative phrase approved by Layer 2 verifier.
        *snap_state.lock().unwrap() = mk_snap(3, "давай закругляться на сегодня");
        *verifier_result.lock().unwrap() = Ok(true);
        let r3 = tools.call("end_conversation", "{}").await;
        assert!(r3.contains("остановлен"), "{r3}");
        assert!(stop_requested.load(Ordering::SeqCst));
        assert!(stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 1);

        // 4. Non-stop insults/words rejected even with spoofed tool args, and cached for same turn.
        stop_requested.store(false, Ordering::SeqCst);
        stop_fired.store(false, Ordering::SeqCst);
        *verifier_result.lock().unwrap() = Ok(false);
        *snap_state.lock().unwrap() = mk_snap(4, "правша");
        let r4a = tools.call("end_conversation", r#"{"reason":"пользователь сказал замолчи"}"#).await;
        assert!(r4a.starts_with("Отказ:"), "{r4a}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 2);

        *snap_state.lock().unwrap() = mk_snap(5, "ты тупой");
        let r4b = tools.call("end_conversation", r#"{"reason":"пользователь сказал замолчи"}"#).await;
        assert!(r4b.starts_with("Отказ:"), "{r4b}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 3);

        // 5. Repeat retry on same (turn_id, text) hits denial cache without calling Layer 2 again.
        let r5 = tools.call("end_conversation", "{}").await;
        assert!(r5.starts_with("Отказ:"), "{r5}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 3);

        // 6. Negated stop ("не замолкай") rejected immediately without calling Layer 2.
        *verifier_result.lock().unwrap() = Ok(true);
        *snap_state.lock().unwrap() = mk_snap(6, "не замолкай");
        let r6 = tools.call("end_conversation", "{}").await;
        assert!(r6.starts_with("Отказ:"), "{r6}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 3);

        // 7. Reject turn_complete == true (without an explicit stop), empty transcript,
        // user_turns == 0, or stale chunk (>15s).
        for mut bad in [
            mk_snap(7, "ну ладно давай"),
            mk_snap(8, ""),
            mk_snap(9, "замолчи"),
            mk_snap(10, "замолчи"),
        ] {
            match bad.turn_id {
                7 => bad.turn_complete = true,
                9 => bad.user_turns = 0,
                10 => bad.since_last_user_chunk = Duration::from_secs(20),
                _ => {}
            }
            *snap_state.lock().unwrap() = bad;
            let r7 = tools.call("end_conversation", "{}").await;
            assert!(r7.starts_with("Отказ:"), "{r7}");
            assert!(!stop_fired.load(Ordering::SeqCst));
        }

        // 8. Layer 2 error fails closed.
        *snap_state.lock().unwrap() = mk_snap(11, "хмм интересно");
        *verifier_result.lock().unwrap() = Err("timeout".into());
        let r8 = tools.call("end_conversation", "{}").await;
        assert!(r8.starts_with("Отказ:"), "{r8}");
        assert!(!stop_fired.load(Ordering::SeqCst));
        assert_eq!(verifier_calls.load(Ordering::SeqCst), 4);

        // 9. Gemini marks the turn complete before calling the tool: an explicit rude stop still ends it.
        let mut rude = mk_snap(12, "service завали ебало");
        rude.turn_complete = true;
        *snap_state.lock().unwrap() = rude;
        let r9 = tools.call("end_conversation", "{}").await;
        assert!(!r9.starts_with("Отказ:"), "{r9}");
        assert!(stop_fired.load(Ordering::SeqCst));

        // 10. Explicit "стоп" / "Stop. Stop." with turn_complete=true approved with 0 extra Layer-2 calls.
        for (turn_id, phrase) in [(13, "Lisa. Stop. Stop."), (14, "случайно позвал, стоп")] {
            stop_requested.store(false, Ordering::SeqCst);
            stop_fired.store(false, Ordering::SeqCst);
            let mut snap = mk_snap(turn_id, phrase);
            snap.turn_complete = true;
            *snap_state.lock().unwrap() = snap;
            let res = tools.call("end_conversation", "{}").await;
            assert!(res.contains("остановлен"), "{phrase}: {res}");
            assert!(stop_requested.load(Ordering::SeqCst), "{phrase}");
            assert!(stop_fired.load(Ordering::SeqCst), "{phrase}");
            assert_eq!(verifier_calls.load(Ordering::SeqCst), 4, "{phrase}");
        }

        // Non-stop phrase with turn_complete=true stays rejected.
        stop_requested.store(false, Ordering::SeqCst);
        stop_fired.store(false, Ordering::SeqCst);
        let mut non_stop = mk_snap(15, "ну ладно давай");
        non_stop.turn_complete = true;
        *snap_state.lock().unwrap() = non_stop;
        let r10 = tools.call("end_conversation", "{}").await;
        assert!(r10.starts_with("Отказ:"), "{r10}");
        assert!(!stop_fired.load(Ordering::SeqCst));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn native_timers_blocks_schedule_in_alice_command_def_and_call() {
        let dir = std::env::temp_dir().join(format!("jarvis-native-timers-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store
            .update(|s| -> std::io::Result<()> {
                s.native_timers = true;
                s.standalone_no_alice = false;
                Ok(())
            })
            .unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let mut tools = Tools::new(host, store);
        tools.timers = Some(crate::timers::Timers::open(dir.join("timers.json")));

        let defs = tools.definitions().await;
        let alice_def = defs.iter().find(|d| d["name"] == "alice_command").unwrap();
        let desc = alice_def["description"].as_str().unwrap();
        assert!(!desc.contains("ставятся только так"), "{desc}");
        assert!(desc.contains("schedule"), "{desc}");

        let redirect = tools
            .call(
                "alice_command",
                r#"{"command":"напомни погулять с собакой через 15 минут"}"#,
            )
            .await;
        assert!(redirect.contains("schedule"), "{redirect}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preserves_shuffle_when_the_model_drops_it() {
        for (query, text) in [
            ("музыка", "включи музыку с перемешиванием"),
            ("музыка", "включи музыку с перемешиванием через Dotify"),
            ("мои лайки", "поставь мои лайки с перемешиванием"),
            ("плейлист Кино", "поставь плейлист Кино с перемешиванием"),
        ] {
            assert_eq!(normalize_play_music_query(query, Some(text)), format!("{query} вперемешку"));
        }
    }

    #[test]
    fn normalize_music_control_turns_implied_rewind_into_forward() {
        assert_eq!(
            normalize_music_control_command("назад на 10 секунд", Some("Джарвис, перемотай на 10 секунд")),
            "перемотай вперёд на 10 секунд"
        );
        assert_eq!(
            normalize_music_control_command("перемотай назад на 20 секунд", Some("перемотай на 20 секунд")),
            "перемотай вперёд на 20 секунд"
        );
        assert_eq!(
            normalize_music_control_command("отмотай на минуту", Some("промотай на минуту")),
            "перемотай вперёд на минуту"
        );
        assert_eq!(
            normalize_music_control_command("назад на 10 секунд", Some("перемотай назад на 10 секунд")),
            "назад на 10 секунд"
        );
        assert_eq!(
            normalize_music_control_command("отмотай на 10 секунд", Some("отмотай на 10 секунд")),
            "отмотай на 10 секунд"
        );
        assert_eq!(
            normalize_music_control_command("назад на 10 секунд", None),
            "назад на 10 секунд"
        );
    }

    #[test]
    fn normalize_play_music_preserves_playlist_and_liked_intents() {
        assert_eq!(
            normalize_play_music_query("В дорогу", Some("Джарвис, включи плейлист В дорогу")),
            "плейлист В дорогу"
        );
        assert_eq!(
            normalize_play_music_query("Кино", Some("включи плейлист Кино вперемешку")),
            "плейлист Кино вперемешку"
        );
        assert_eq!(
            normalize_play_music_query(
                "Елена Темникова - Моё любимое",
                Some("включи Елена Темникова Моё любимое")
            ),
            "Елена Темникова - Моё любимое"
        );
        assert_eq!(
            normalize_play_music_query("Rammstein Sonne", Some("включи плейлист В дорогу")),
            "Rammstein Sonne"
        );
        assert_eq!(
            normalize_play_music_query("музыка", Some("Джарвис, включи моё любимое")),
            "мои лайки"
        );
    }

    #[test]
    fn timer_move_overrides_resume_but_normal_resume_is_unchanged() {
        let now = jiff::Zoned::now();
        let mut a = json!({"kind":"timer","action":"resume"});
        normalize_timer_shift(&mut a, Some("Продолжи таймер"), &now);
        assert_eq!(a["action"], "resume");
        normalize_timer_shift(&mut a, Some("Перенеси таймер на две минуты"), &now);
        assert_eq!(a["action"], "extend");
        assert_eq!(a["seconds"], 120);
    }

    #[test]
    fn timer_deadline_overrides_model_alarm_and_duration_guesses() {
        let now: jiff::Zoned = "2026-12-18T20:25:00+03:00[Europe/Minsk]".parse().unwrap();
        for mut args in [json!({"action":"set_alarm","time":"20:30"}), json!({"action":"set_timer","hours":20,"minutes":30})] {
            normalize_timer_shift(&mut args, Some("Таймер до 20:30"), &now);
            assert_eq!(args, json!({"action":"set_timer","seconds":300,"label":""}));
        }
    }

    #[test]
    fn normalize_schedule_args_coerces_wakeup_timer_into_alarm() {
        let mut wake = json!({"action": "set_timer", "hours": 10});
        assert!(normalize_schedule_args(&mut wake, Some("Jarvis, разбуди меня через 10 часов.")));
        assert_eq!(wake["action"], "set_alarm");

        let mut timer = json!({"action": "set_timer", "hours": 10});
        assert!(!normalize_schedule_args(&mut timer, Some("поставь таймер на 10 часов")));
        assert_eq!(timer["action"], "set_timer");

        let mut labeled = json!({"action": "set_timer", "hours": 1, "label": "разбуди меня"});
        assert!(normalize_schedule_args(&mut labeled, None));
        assert_eq!(labeled["action"], "set_alarm");
    }

    #[test]
    fn plain_music_request_drops_the_models_guess() {
        assert_eq!(guessed_music(&[], "моя волна", "занимаюсь. Включи музыку."), Some(true));
        assert_eq!(guessed_music(&[], "мои лайки", "Включи музыку"), Some(true));
        assert_eq!(guessed_music(&[], "моя волна", "Включи YouTube"), Some(false));
        assert_eq!(guessed_music(&[], "моя волна", "Включи мою волну"), None);
        assert_eq!(guessed_music(&[], "моя волна", ""), None);
        assert_eq!(guessed_music(&[], "мои лайки", "Поставь моё любимое"), None);
        assert_eq!(guessed_music(&[], "Кино", "Включи музыку"), None);
    }

    #[tokio::test]
    async fn child_talk_offers_only_safe_tools() {
        let dir = std::env::temp_dir().join(format!("jarvis-child-tools-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        // Без Алисы у модели есть Bluetooth: ребёнку его не дают.
        store.update(|s| -> Result<(), std::io::Error> { s.standalone_no_alice = true; Ok(()) }).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host, store.clone());
        let names = |defs: Vec<Value>| defs.iter().filter_map(|d| d["name"].as_str().map(str::to_owned)).collect::<Vec<_>>();
        let kid = crate::bio::SpeakerMatch { id: "vp1".into(), name: "Маша".into(), score: 0.95, confident: true, child: 5, ..Default::default() };
        // Вне голосового разговора ребёнок как все.
        store.set_dialog_speaker(Some(kid.clone()));
        assert!(names(tools.definitions().await).contains(&"bluetooth".to_string()));
        assert!(!tools.context().await.contains("ребёнок"));

        let _guard = tools.enter_voice_session(VoiceSessionContext {
            wake_phrase: String::new(),
            close_after_reply: Arc::new(|| {}),
            stop_session: Arc::new(|| {}),
            stop_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            user_turn: Arc::new(|| crate::session::UserTurnSnapshot {
                recent: Vec::new(),
                turn_id: 1,
                text: "включи блютус".into(),
                user_turns: 1,
                turn_complete: false,
                user_finalized: true,
                since_last_user_chunk: Duration::ZERO,
                has_recent_input: true,
            }),
            claim_schedule: Arc::new(|_| true),
            verify_stop_intent: None,
            not_called: None,
            called: None,
            wake: None,
            speaker: None,
        });
        store.set_dialog_speaker(None);
        let all = names(tools.definitions().await);
        assert!(all.contains(&"bluetooth".to_string()), "{all:?}");
        // Взрослый, гость и неуверенно узнанный ребёнок видят всё, как раньше.
        for other in [None, Some(crate::bio::SpeakerMatch { child: 0, ..kid.clone() }), Some(crate::bio::SpeakerMatch { confident: false, ..kid.clone() })] {
            store.set_dialog_speaker(other.clone());
            assert_eq!(names(tools.definitions().await), all, "{other:?}");
            assert!(!tools.context().await.contains("ребёнок"));
        }
        store.set_dialog_speaker(Some(kid.clone()));
        let child = names(tools.definitions().await);
        assert!(child.contains(&"set_speaker_volume".to_string()) && child.contains(&"end_conversation".to_string()), "{child:?}");
        assert!(child.iter().all(|n| CHILD_TOOLS.contains(&n.as_str())), "{child:?}");
        assert!(!child.contains(&"bluetooth".to_string()));
        assert!(tools.context().await.contains("С тобой говорит ребёнок"));
        // Инструмент из старой истории модель всё равно может позвать — отказ.
        assert_eq!(tools.call("bluetooth", r#"{"enable":true}"#).await, CHILD_DENIED);
        assert_eq!(tools.call("alice_command", r#"{"command":"купи слона"}"#).await, CHILD_DENIED);
        assert_eq!(tools.call("telegram_send", r#"{"text":"привет"}"#).await, CHILD_DENIED);
        // Просьба из чата или Telegram во время детского разговора не ограничена.
        let chat = ASKED.scope(String::new(), async { names(tools.definitions().await) }).await;
        assert_eq!(chat, all);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn child_tools_follow_the_night() {
        assert!(child_allows("play_music", false) && !child_allows("play_music", true));
        assert!(child_allows("music_control", true) && child_allows("set_speaker_volume", true));
        for name in ["alice_command", "smart_home", "home_assistant", "xiaomi_home", "smart_life", "home_control",
            "speaker_scenario", "bluetooth", "delayed_action", "edit_memory", "recall_conversation", "ask_gemini_agent", "review_current_wake"] {
            assert!(!child_allows(name, false), "{name}");
        }
    }

    #[tokio::test]
    async fn play_music_forwards_explicit_account_and_speaker_fallback() {
        let dir = std::env::temp_dir().join(format!("jarvis-ym-tool-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let mut tools = Tools::new(host, store);
        let seen = Arc::new(Mutex::new(Vec::<MusicPlayRequest>::new()));
        tools.music = Some({
            let seen = seen.clone();
            Arc::new(move |req| {
                let seen = seen.clone();
                Box::pin(async move {
                    seen.lock().unwrap().push(req);
                    "Ок.".to_string()
                })
            })
        });

        let slot = crate::bio::SpeakerSlot::ready(Some(crate::bio::SpeakerMatch {
            id: "vp-dima".into(),
            name: "Дима".into(),
            profile_id: String::new(),
            score: 0.92,
            confident: true,
            memory: true,
            auto_assistant: false,
            character: String::new(),
            child: 0,
        }));
        let _guard = tools.enter_voice_session(VoiceSessionContext {
            wake_phrase: String::new(),
            close_after_reply: Arc::new(|| {}),
            stop_session: Arc::new(|| {}),
            stop_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            user_turn: Arc::new(|| crate::session::UserTurnSnapshot {
                recent: Vec::new(),
                turn_id: 1,
                text: "включи мою волну".into(),
                user_turns: 1,
                turn_complete: false,
                user_finalized: true,
                since_last_user_chunk: Duration::ZERO,
                has_recent_input: true,
            }),
            claim_schedule: Arc::new(|_| true),
            verify_stop_intent: None,
            not_called: None,
            called: None,
            wake: None,
            speaker: Some(slot),
        });

        // Explicit account wins over detected speaker.
        let r1 = tools
            .call(
                "play_music",
                r#"{"query":"моя волна","source":"yandex-music","account":"Аня"}"#,
            )
            .await;
        assert_eq!(r1, "Ок.");
        // Without explicit account, confident speaker is forwarded.
        let r2 = tools
            .call("play_music", r#"{"query":"моя волна","source":"yandex-music"}"#)
            .await;
        assert_eq!(r2, "Ок.");

        // Источник по умолчанию — Алиса: без названного плагина музыку отдаём ей.
        tools.store.update::<std::io::Error>(|s| { s.music_source = "alice".into(); Ok(()) }).unwrap();
        let r3 = tools.call("play_music", r#"{"query":"моя волна","source":""}"#).await;
        assert!(r3.contains("alice_command"), "{r3}");
        assert_eq!(seen.lock().unwrap().len(), 2);
        for args in [
            r#"{"query":"моя волна","source":"youtube"}"#,
            r#"{"query":"мои лайки"}"#,
            r#"{"query":"плейлист В дорогу"}"#,
            r#"{"query":"https://youtu.be/dQw4w9WgXcQ"}"#,
        ] {
            assert_eq!(tools.call("play_music", args).await, "Ок.", "{args}");
        }

        for args in [
            r#"{"query":"Иван Золо","shorts":true}"#,
            r#"{"query":"шортсы про Ивана Золо"}"#,
        ] {
            assert_eq!(tools.call("play_music", args).await, "Ок.", "{args}");
        }
        assert!(!youtube_shorts_intent("Включи песню из шортса"));
        assert!(!youtube_shorts_intent("Включи трек, который звучал в shorts"));
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 8);
        assert!(calls[..6].iter().all(|req| !req.shorts));
        assert!(calls[6..].iter().all(|req| req.shorts && req.source.as_deref() == Some("youtube")));
        assert_eq!(calls[0].account.as_deref(), Some("Аня"));
        assert!(calls[0].speaker.is_none());
        assert!(calls[1].account.is_none());
        assert_eq!(calls[1].speaker.as_ref().map(|s| s.id.as_str()), Some("vp-dima"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn get_context_respects_personal_and_guest_memory() {
        let dir = std::env::temp_dir().join(format!("jarvis-getctx-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        store.update(|s| -> std::io::Result<()> {
            s.context.dynamic_via_tool = true;
            s.memory.people = true;
            Ok(())
        }).unwrap();
        let root = crate::memory::Memory::load(dir.join("memory.json"), Box::new(|| true), Box::new(jiff::Zoned::now));
        root.add("Планета", "Нептун");
        root.scoped(Some("person/a")).add("Планета", "Сатурн");
        root.scoped(Some("person/b")).add("Планета", "Юпитер");
        let mut tools = Tools::new(Host::new(dir.clone(), crate::plugins::Hooks::default()), store.clone());
        tools.memory = Some(root.clone());
        store.set_dialog_profile(Some("main".into()));
        store.set_dialog_voice_active(true);
        let speaker = crate::bio::SpeakerMatch {
            id: "a".into(), name: "А".into(), profile_id: "main".into(), score: 0.95,
            confident: true, memory: true, auto_assistant: false, character: String::new(), child: 0,
        };
        for (who, expected) in [
            (None, None),
            (Some(speaker.clone()), Some("Сатурн")),
            (Some(crate::bio::SpeakerMatch { id: "b".into(), ..speaker.clone() }), Some("Юпитер")),
            (Some(crate::bio::SpeakerMatch { confident: false, ..speaker.clone() }), None),
            (Some(crate::bio::SpeakerMatch { memory: false, ..speaker }), None),
        ] {
            store.set_dialog_speaker(who);
            for args in [r#"{"section":"memory"}"#, r#"{"section":"all"}"#] {
                let reply = tools.call("get_context", args).await;
                for planet in ["Нептун", "Сатурн", "Юпитер"] {
                    assert_eq!(reply.contains(planet), expected == Some(planet), "{args}, {expected:?}: {reply}");
                }
            }
        }
        store.update(|s| -> std::io::Result<()> {
            s.memory.people = false;
            s.memory.separate = true;
            Ok(())
        }).unwrap();
        store.set_dialog_profile(Some("other".into()));
        root.scoped(Some("other")).add("Планета", "Марс");
        let reply = tools.call("get_context", r#"{"section":"memory"}"#).await;
        assert!(reply.contains("Марс") && !reply.contains("Нептун"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dynamic_via_tool_moves_time_to_get_context() {
        let dir = std::env::temp_dir().join(format!("jarvis-getctx-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let host = Host::new(dir.clone(), crate::plugins::Hooks::default());
        let tools = Tools::new(host.clone(), store.clone());

        let default_ctx = tools.context().await;
        assert!(default_ctx.contains("Сейчас "));
        assert!(!tools.definitions().await.iter().any(|d| d["name"] == "get_context"));
        assert!(tools.definitions().await.iter().any(|d| d["name"] == "get_time"));
        assert!(tools.call("get_time", "{}").await.starts_with("Сейчас "));

        store
            .update(|s| -> std::io::Result<()> {
                s.context.dynamic_via_tool = true;
                Ok(())
            })
            .unwrap();
        let static_ctx = tools.context().await;
        assert!(!static_ctx.contains("Сейчас "));
        assert!(tools.definitions().await.iter().any(|d| d["name"] == "get_context"));
        let reply = tools.call("get_context", r#"{"section":"time"}"#).await;
        assert!(reply.starts_with("Сейчас "), "{reply}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn youtube_shorts_intent(text: &str) -> bool {
    let text = text.to_lowercase();
    let mut previous = "";
    for word in text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()) {
        if matches!(word, "shorts" | "шортс" | "шортсы")
            && matches!(previous, "" | "включи" | "найди" | "поищи" | "поставь" | "запусти" | "youtube" | "ютуб")
        {
            return true;
        }
        previous = word;
    }
    false
}

fn normalize_timer_shift(args: &mut Value, text: Option<&str>, now: &jiff::Zoned) {
    if matches!(args["action"].as_str(), Some("set_timer" | "set_alarm"))
        && let Some(t) = text
        && fastcmd::norm_text(t).split_whitespace().any(|w| w == "до")
        && let Some(crate::timers::TimerCmd::SetTimer { secs, label }) = crate::timers::parse_voice_command(t, now)
    {
        *args = json!({"action":"set_timer", "seconds":secs, "label":label});
        return;
    }
    if matches!(args["action"].as_str(), Some("resume" | "set_timer" | "snooze" | "restart" | "extend" | "pause"))
        && let Some(crate::timers::TimerCmd::ShiftTimer { seconds, label }) =
            text.and_then(|t| crate::timers::parse_voice_command(t, now))
    {
        *args = json!({"action":"extend", "seconds":seconds, "label":label, "id":args.get("id")});
    }
}

pub(crate) fn normalize_schedule_args(args: &mut Value, user_text: Option<&str>) -> bool {
    if args["action"].as_str() != Some("set_timer") {
        return false;
    }
    let label = args["label"].as_str().unwrap_or("");
    if crate::timers::wants_alarm_not_timer(label) || user_text.is_some_and(crate::timers::wants_alarm_not_timer) {
        args["action"] = json!("set_alarm");
        return true;
    }
    false
}

#[test]
fn live_home_only_delegates_definite_misses() {
    let reply = |v| live_home_reply("Home Assistant", v);
    assert!(reply(Ok(json!({"handled":false}))).is_none());
    assert!(reply(Ok(json!({"handled":true,"ok":true,"answer":"Готово."}))).unwrap().ok);
    for result in [Err("timeout".into()), Ok(Value::Null), Ok(json!({"handled":true,"ok":false,"answer":"Недоступно"}))] {
        assert!(!reply(result).unwrap().ok);
    }
}
