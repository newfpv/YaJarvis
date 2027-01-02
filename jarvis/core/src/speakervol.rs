//! Громкость самой колонки (её слышно у Алисы, музыки и Джарвиса). Ставим через Алису — «громче»/«тише»
//! беззвучными запросами, чтобы её шкала и кольцо остались в согласии; читаем из журнала Алисы и ALSA (Master).
//! Плюс ночной режим: пока ночь, громкость колонки не выше заданной.

pub(crate) mod plugin;
use crate::{alice, led::Leds, settings::Store};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

// Cucumber output levels in dB relative to step 10. Level zero is always mute.
const MIDI_DB: [f64;11] = [31.8,33.9,36.2,39.9,44.4,49.4,54.1,59.2,64.0,68.9,73.6];
const MINI1_MASTER_PCT: [i64; 11] = [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
fn volume_table() -> &'static [i64;11] {
    static TABLE: std::sync::OnceLock<[i64;11]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        if std::path::Path::new("/sys/class/leds/cucumber:white:clock-a1").exists() {
            std::array::from_fn(|i| if i==0 {0} else {softvol_pct(MIDI_DB[i]-MIDI_DB[10])})
        } else if crate::mini1::supported() {
            MINI1_MASTER_PCT
        } else { DIRECT_MASTER_PCT }
    })
}
const DIRECT_MASTER_PCT: [i64; 11] = [0, 15, 25, 35, 45, 55, 65, 75, 85, 93, 100];
static MUTED: AtomicBool = AtomicBool::new(false);

fn proc_net_has_listener(content: &str, port: u16) -> bool {
    let needle = format!(":{port:04X}");
    content.lines().skip(1).any(|line| {
        let mut cols = line.split_whitespace();
        let Some(local) = cols.nth(1) else { return false };
        let Some(state) = cols.nth(1) else { return false };
        state == "0A" && local.to_ascii_uppercase().ends_with(&needle)
    })
}

pub fn is_alice_available() -> bool {
    if let Ok(tcp4) = std::fs::read_to_string("/proc/net/tcp") {
        return proc_net_has_listener(&tcp4, 9875)
            || std::fs::read_to_string("/proc/net/tcp6")
                .is_ok_and(|tcp6| proc_net_has_listener(&tcp6, 9875));
    }
    std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], 9875).into(), Duration::from_millis(300)).is_ok()
}

pub fn direct_master_pct(lvl: i64) -> i64 {
    volume_table()[lvl.clamp(0, 10) as usize]
}

/// Плавное отображение уровня громкости 0.0..10.0 в проценты ALSA Master (линейная интерполяция шагов).
pub fn direct_master_pct_f(level: f64) -> i64 {
    let lvl = if level.is_finite() { level.clamp(0.0, 10.0) } else { 0.0 };
    let lo = (lvl.floor() as usize).min(9);
    let hi = lo + 1;
    let frac = (lvl - lo as f64).clamp(0.0, 1.0);
    let p0 = volume_table()[lo] as f64;
    let p1 = volume_table()[hi] as f64;
    (p0 + (p1 - p0) * frac).round() as i64
}

/// Целевой уровень громкости колонки (0.0..10.0) для плавного будильника в момент `elapsed_s`.
pub fn alarm_ramp_level(elapsed_s: f64, fade_in_s: u16, target_level: u8) -> f64 {
    let target = f64::from(target_level.clamp(1, 10));
    if fade_in_s == crate::timers::GENTLE_RAMP_S {
        let t = if elapsed_s.is_finite() { (elapsed_s / 60.0).clamp(0.0, 1.0) } else { 0.0 };
        return 1.0 + (target - 1.0) * t;
    }
    if fade_in_s == 0 {
        return target;
    }
    let t = if elapsed_s.is_finite() {
        (elapsed_s / f64::from(fade_in_s)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    target * t
}

/// Процент ALSA Master в момент `elapsed_s` для плавного будильника (от 0% до `target_level`).
pub fn alarm_ramp_master_pct(elapsed_s: f64, fade_in_s: u16, target_level: u8) -> i64 {
    direct_master_pct_f(alarm_ramp_level(elapsed_s, fade_in_s, target_level))
}

pub fn master_level_from_pct(pct: i64) -> f64 {
    volume_table()
        .iter()
        .enumerate()
        .min_by_key(|&(_, p)| (p - pct).abs())
        .map(|(i, _)| i as f64)
        .unwrap_or(4.0)
}

static MINI1_ALICE_DIRECT: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Vol {
    set: Option<i64>, // что попросили последним — пока шагаем к нему, панель показывает его
    set_at: Option<Instant>,
    busy: bool, // фоновый шагатель идёт к set
    waiters: Vec<std::sync::mpsc::Sender<Result<i64, String>>>,
    // Уровень, который насчитали сами: журнал Алисы пишет уровень не на каждую смену (Мини 3),
    // поэтому помним, какой уровень при каком проценте Master.
    last_stamp: String,
    by_pct: HashMap<i64, f64>,
    // последний прочитанный процент Master (amixer — отдельный процесс, не чаще раза в 3 с)
    pct: Option<f64>,
    pct_at: Option<Instant>,
    pct_busy: bool,
    log_meta: [(u64, u64); 4],
    log_cached: (Option<f64>, String),
    // Уровень, который мы сами довели до конца, и что тогда показывали Master и журнал.
    // На Миди Алиса не пишет «Changed volume» и не трогает Master: без этого шаг читал
    // старую строку журнала, и «громче» с 5 ставило 3.
    own: Option<OwnLevel>,
    /// Миди рядом с Алисой: последний уровень, который мы видели или поставили сами.
    known: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct OwnLevel {
    level: i64,
    pct: Option<i64>,
    stamp: String,
}

/// Наш уровень ещё действует, если с тех пор никто не менял громкость снаружи.
fn own_level_holds(own: &OwnLevel, pct: Option<i64>, stamp: &str) -> bool {
    own.pct == pct && own.stamp == stamp
}

/// Миди рядом с Алисой: громкость Алиса меняет у себя, а Master всегда стоит на 100 %. Принимать его
/// за уровень нельзя: ночной режим «запоминал» 10 после каждой перезагрузки и утром ставил 100 %.
fn alice_hides_volume() -> bool {
    midi() && is_alice_available()
}

fn midi() -> bool {
    static MIDI: LazyLock<bool> = LazyLock::new(|| crate::hardware::station_model().id == "midi");
    *MIDI
}

/// Когда запустилось ядро, если Алиса должна подняться следом.
static WAITING_ALICE: OnceLock<Instant> = OnceLock::new();
const ALICE_BOOT: Duration = Duration::from_secs(120);

/// После включения ядро стартует раньше Алисы, а Master стоит на 100 %. Свою громкость она ещё не вернула,
/// поэтому уровень пока неизвестен и трогать его рано.
fn alice_booting(since: Option<Duration>, available: impl FnOnce() -> bool) -> bool {
    since.is_some_and(|age| age < ALICE_BOOT) && !available()
}

/// Алиса только что записала свой уровень в журнал (0..10).
pub fn note_alice_level(level: f64) {
    if midi() && (0.0..=10.0).contains(&level) {
        VOL.lock().unwrap().know(level);
    }
}

/// Миди: папка, где уровень Алисы и запомненный на ночь уровень переживают перезагрузку.
static LEVELS: OnceLock<PathBuf> = OnceLock::new();
const ALICE_LEVEL: &str = "alice-level";
const NIGHT_LEVEL: &str = "night-level";

fn read_level(dir: &Path, name: &str) -> Option<f64> {
    let level = std::fs::read_to_string(dir.join(name)).ok()?.trim().parse::<f64>().ok()?;
    (0.0..=10.0).contains(&level).then_some(level)
}

fn write_level(dir: &Path, name: &str, level: Option<f64>) {
    if read_level(dir, name) == level {
        return;
    }
    let path = dir.join(name);
    let Some(level) = level else {
        let _ = std::fs::remove_file(path);
        return;
    };
    if let Err(e) = crate::settings::write_atomic(&path, level.to_string().as_bytes(), 0o600) {
        log::warn!("громкость: не удалось запомнить уровень: {e}");
    }
}

/// После перезагрузки Алиса возвращает свой прежний уровень молча, поэтому помним его сами.
fn recall_levels(dir: &Path, vol: &mut Vol, night: &mut NightVolume) {
    vol.known = vol.known.or_else(|| read_level(dir, ALICE_LEVEL));
    night.restore = night.restore.or_else(|| read_level(dir, NIGHT_LEVEL).map(|v| v.round() as i64));
}

impl Vol {
    fn know(&mut self, level: f64) {
        self.known = Some(level);
        if let Some(dir) = LEVELS.get() {
            write_level(dir, ALICE_LEVEL, self.known);
        }
    }

    /// Уровень по строке журнала, если она новая, иначе последний известный. None — ещё не знаем.
    fn learn(&mut self, v: Option<f64>, stamp: &str) -> Option<f64> {
        if v.is_some() && stamp != self.last_stamp {
            self.last_stamp = stamp.into();
            v.into_iter().for_each(|level| self.know(level));
        }
        self.known
    }
}

static VOL: LazyLock<Mutex<Vol>> = LazyLock::new(Mutex::default);
static LIVE_VOL: LazyLock<Mutex<Option<(f64, Instant)>>> = LazyLock::new(Mutex::default);

// Штатный распознаватель Алисы может услышать то же «тише»/«громче» чуть раньше
// или позже spotcmd. Ждём его след в журнале, прежде чем отправлять свой запрос:
// от фразы до самого шага у неё проходит до 0,6 с (#300).
const VOICE_GRACE_MS: i64 = 800;
const VOICE_POLL: Duration = Duration::from_millis(100);
/// Запрос Алисы записан сразу за услышанной фразой. Дальше это уже другой запрос.
const SPOTTED_REQUEST_MS: i64 = 1_000;
const VOICE_LOOKBACK_MS: i64 = 350;
// Она услышала, но громкость ещё не меняла: на это уходит 0,6–0,8 с, а после имени, когда она
// ещё дослушивает фразу, 2–4 с. Ждём дольше.
const NATIVE_WAIT_MS: i64 = 2_000;
const NAME_WAIT_MS: i64 = 6_000;
const NAME_LOOKBACK_MS: i64 = 3_000;
const NATIVE_LOGS: [&str; 4] = [
    "/data/quasar/daemons_logs/maind.log",
    "/data/quasar/daemons_logs/maind.log.1",
    "/data/quasar/daemons_logs/aliced.log",
    "/data/quasar/daemons_logs/aliced.log.1",
];

#[derive(Debug, PartialEq, Eq)]
struct NativeStep {
    at_ms: i64,
    request: String,
}

// Не засчитываем одно штатное событие за два быстрых голосовых запроса.
static USED_NATIVE: LazyLock<Mutex<VecDeque<(i64, String)>>> = LazyLock::new(Mutex::default);

/// Время строки журнала quasar. На Linux-станциях он пишет его в системном часовом поясе:
/// TZ устройства не зависит от выбранного в панели часового пояса Джарвиса.
pub(crate) fn line_ms(line: &str, tz: &jiff::tz::TimeZone) -> Option<i64> {
    let stamp = line
        .split('[')
        .filter_map(|s| s.split_once(']').map(|p| p.0))
        .find(|s| s.len() >= 19 && s.as_bytes()[4] == b'-' && s.as_bytes()[10] == b' ')?;
    let dt = stamp.parse::<jiff::civil::DateTime>().ok()?;
    Some(dt.to_zoned(tz.clone()).ok()?.timestamp().as_millisecond())
}

/// Алиса уже услышала эту команду сама или её только что позвали по имени: сколько её ждать.
fn native_coming(log: &str, dir: i64, hit_ms: i64, end_ms: i64, tz: &jiff::tz::TimeZone) -> Option<i64> {
    let word = if dir < 0 { "тише" } else { "громче" };
    log.lines()
        .filter_map(|line| {
            let (back, wait) = if line.split_once("Command phrase spotted: ").is_some_and(|(_, said)| said.contains(word)) {
                (VOICE_LOOKBACK_MS, NATIVE_WAIT_MS)
            } else if line.contains("onPhraseSpotted: ") {
                (NAME_LOOKBACK_MS, NAME_WAIT_MS)
            } else {
                return None;
            };
            let at = line_ms(line, tz)?;
            (at >= hit_ms.saturating_sub(back) && at <= end_ms).then_some(wait)
        })
        .max()
}

fn native_steps(log: &str, dir: i64, hit_ms: i64, end_ms: i64, tz: &jiff::tz::TimeZone) -> Vec<NativeStep> {
    // «sound_quiter.command» — короткая команда без имени. На «Алиса, тише» она сразу ставит
    // готовый уровень: «sound_set_level.activation».
    let (marker, word) = if dir < 0 { ("sound_quiter", "тише") } else { ("sound_louder", "громче") };
    // Запросы самого Джарвиса Алисе за её собственные не считаем.
    let request = |line: &str| {
        let id = line.split_once("vins=")?.1.split_whitespace().next()?;
        (!id.starts_with("jarvis-")).then(|| id.to_owned())
    };
    // Алиса услышала фразу, но её запрос (а с ним и номер) в журнале строкой ниже.
    let mut spotted = None;
    let mut steps = Vec::new();
    for line in log.lines() {
        if let Some((_, phrase)) = line.split_once("Command phrase spotted: ") {
            spotted = if phrase.trim() == word { line_ms(line, tz) } else { None };
        } else if line.contains("routeDirective") {
            // Именно штатная команда, не наш TEXT_INPUT и не другое изменение громкости.
            let when = if line.contains("via VolumeCapability") && (line.contains(marker) || line.contains("sound_set_level")) {
                line_ms(line, tz)
            } else if spotted.is_some() && line.contains("alice_request.TEXT_INPUT via AliceCapability") {
                let heard = spotted.take();
                heard.zip(line_ms(line, tz)).filter(|(heard, sent)| sent - heard <= SPOTTED_REQUEST_MS).map(|(heard, _)| heard)
            } else {
                None
            };
            if let Some(at_ms) = when
                && at_ms >= hit_ms.saturating_sub(VOICE_LOOKBACK_MS)
                && at_ms <= end_ms
                && let Some(request) = request(line)
            {
                steps.push(NativeStep { at_ms, request });
            }
        }
    }
    steps
}

fn claim_native(mut steps: Vec<NativeStep>, hit_ms: i64, used: &mut VecDeque<(i64, String)>) -> bool {
    used.retain(|(ts, _)| ts.abs_diff(hit_ms) < 5_000);
    steps.sort_by_key(|s| s.at_ms.abs_diff(hit_ms));
    if let Some(step) = steps.into_iter().find(|s| !used.iter().any(|(_, id)| id == &s.request)) {
        used.push_back((step.at_ms, step.request));
        true
    } else {
        false
    }
}

/// Сделала ли этот шаг сама Алиса. `look` ждёт указанное время и отдаёт журнал и текущее время.
fn native_handled(
    dir: i64,
    hit_ms: i64,
    tz: &jiff::tz::TimeZone,
    used: &Mutex<VecDeque<(i64, String)>>,
    mut look: impl FnMut(Duration) -> (String, i64),
) -> bool {
    loop {
        let (log, now) = look(VOICE_POLL);
        if claim_native(native_steps(&log, dir, hit_ms, now, tz), hit_ms, &mut used.lock().unwrap()) {
            return true;
        }
        let limit = native_coming(&log, dir, hit_ms, now, tz).unwrap_or(0).max(VOICE_GRACE_MS);
        if now - hit_ms >= limit {
            return false;
        }
    }
}

fn native_logs() -> String {
    let mut out = String::new();
    for path in NATIVE_LOGS {
        if let Ok(mut f) = std::fs::File::open(path) {
            let size = f.metadata().map(|m| m.len()).unwrap_or(0);
            let mut buf = Vec::new();
            if f.seek(SeekFrom::Start(size.saturating_sub(64 << 10))).is_ok()
                && f.take(128 << 10).read_to_end(&mut buf).is_ok()
            {
                out.push_str(&String::from_utf8_lossy(&buf));
                out.push('\n');
            }
        }
    }
    out
}

/// Только для коротких команд распознавателя при музыке. Команды из панели,
/// ночной режим и громкость голоса ассистента не меняются.
pub fn voice_step(dir: i64) {
    note_user_volume_change();
    if is_alarm_vol_active() || !is_alice_available() {
        step_volume(dir);
        return;
    }
    let hit_ms = jiff::Timestamp::now().as_millisecond();
    std::thread::spawn(move || {
        let word = if dir < 0 { "тише" } else { "громче" };
        let native = native_handled(dir, hit_ms, &jiff::tz::TimeZone::system(), &USED_NATIVE, |wait| {
            std::thread::sleep(wait);
            (native_logs(), jiff::Timestamp::now().as_millisecond())
        });
        if native {
            let mut v = VOL.lock().unwrap();
            if !v.busy {
                v.set = None;
                v.set_at = None;
            }
            v.own = None;
            request_panel_volume();
            log::info!("громкость: «{word}» уже обработала Алиса, пропускаю повтор");
            return;
        }
        // Если штатный споттер не сработал (или на модели нет такого журнала),
        // сохраняем прежнее поведение, но не берём устаревшую цель прошлой команды.
        let pending = {
            let v = VOL.lock().unwrap();
            if v.busy { v.set } else { None }
        };
        let level = pending.or_else(|| current_volume().map(|v| v.round() as i64)).unwrap_or(5);
        log::info!("громкость: «{word}» — штатного события нет, выполняю шаг");
        if let Err(e) = set_alice_volume((level + dir).clamp(0, 10)) {
            log::info!("громкость: {e}");
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepSource {
    Spot,
    Transcript(Option<Channel>),
}

#[derive(Default)]
struct StepGuard(Option<(StepSource, i64, Instant)>);

impl StepGuard {
    // У споттера нет полной фразы. Сохраняем решение первого обработчика,
    // даже если к приходу второго музыка уже остановилась или возобновилась.
    fn claim(&mut self, source: StepSource, dir: i64, now: Instant) -> bool {
        if let Some((prev, d, at)) = self.0
            && d == dir.signum() && now.saturating_duration_since(at) < Duration::from_millis(2500)
            && (source == prev || source == StepSource::Spot || prev == StepSource::Spot)
        {
            return false;
        }
        self.0 = Some((source, dir.signum(), now));
        true
    }
}

static LAST_STEP: LazyLock<Mutex<StepGuard>> = LazyLock::new(Mutex::default);

pub fn claim_step(dir: i64) -> bool {
    LAST_STEP.lock().unwrap().claim(StepSource::Transcript(None), dir, Instant::now())
}

pub fn claim_spot_step(dir: i64) -> bool {
    LAST_STEP.lock().unwrap().claim(StepSource::Spot, dir, Instant::now())
}

/// Последний шаг кнопками по 5 %: уровень с половинкой и какой Master он дал.
static FINE: LazyLock<Mutex<Option<(f64, i64)>>> = LazyLock::new(Mutex::default);

/// Шаг кнопками громкости по 5 % (полуровня: 5, 10, 15 … 100). Возвращает уровень 0.0..10.0.
/// С Алисой или во время будильника — обычный шаг на целый уровень.
pub fn step_volume_fine(dir: i64) -> f64 {
    note_user_volume_change();
    if is_alarm_vol_active() || is_alice_available() {
        return step_volume(dir) as f64;
    }
    let _write = VOLUME_WRITE.lock().unwrap();
    // Кнопки жмут подряд: только что выставленному уровню верим без повторного чтения amixer
    // (каждый запуск amixer на колонке — десятки миллисекунд, а шагов бывает много подряд).
    let fresh = LIVE_VOL.lock().unwrap().is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(4)) && ducked_level().is_none();
    let cached = FINE.lock().unwrap().filter(|_| fresh).map(|(level, _)| level);
    let current = cached.unwrap_or_else(|| {
        let pct_now = master_percent();
        FINE.lock().unwrap().filter(|&(_, pct)| Some(pct) == pct_now).map(|(level, _)| level)
            .unwrap_or_else(|| speaker_volume().unwrap_or(5) as f64)
    });
    let next = ((current * 2.0).round() + dir.signum() as f64).clamp(0.0, 20.0) / 2.0;
    let pct = direct_master_pct_f(next);
    let applied = match amixer_set_read(&format!("{pct}%")) {
        Ok(applied) => applied,
        Err(e) => {
            log::info!("громкость: {e}");
            return current;
        }
    };
    let rounded = next.round() as i64;
    save_volume(rounded);
    remember_live_level(rounded);
    *LIVE_VOL.lock().unwrap() = Some((next, Instant::now()));
    crate::vqe_ctl::set_volume(rounded);
    *FINE.lock().unwrap() = Some((next, applied.unwrap_or(pct)));
    log::info!("громкость колонки: {:.0}%", next * 10.0);
    publish_volume((next * 10.0).round() as i64);
    drop(_write);
    volume_changed((next * 10.0).round() as i64);
    next
}

// Для панели не ждём очереди событий плагинов и не запускаем amixer на каждое соединение.
// Публикуем в порядке записи под VOLUME_WRITE либо при подтверждении от Алисы.
#[derive(Clone, Copy, Default)]
pub(crate) struct PanelVolume {
    pub pct: Option<i64>,
    updated: Option<Instant>,
    // Отметки maind и glagold сравниваем между собой, не с монотонным временем чтения.
    last_log: Option<(jiff::civil::DateTime, i64)>,
    master: Option<i64>,
}

static PANEL_VOLUME: LazyLock<tokio::sync::watch::Sender<PanelVolume>> =
    LazyLock::new(|| tokio::sync::watch::channel(PanelVolume::default()).0);
static PANEL_READ: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn volume_changes() -> tokio::sync::watch::Receiver<PanelVolume> {
    PANEL_VOLUME.subscribe()
}

impl PanelVolume {
    fn apply(&mut self, pct: i64, started: Instant) -> bool {
        if self.updated.is_some_and(|at| at > started) { return false; }
        let next = Some(pct.clamp(0, 100));
        let changed = self.pct != next;
        self.pct = next;
        self.updated = Some(started);
        changed
    }

    fn event(&mut self, pct: i64, at: Instant, stamp: Option<jiff::civil::DateTime>) -> bool {
        if self.updated.is_some_and(|last| last > at) { return false; }
        if let Some(stamp) = stamp {
            // Дубликат из второго журнала может прийти уже после команды или stereo_pair.
            if let Some((last, value)) = self.last_log
                && (stamp < last || (stamp == last && value == pct))
            {
                return false;
            }
            self.last_log = Some((stamp, pct));
        }
        // Новый уровень известен точнее, чем его приближение по нелинейной шкале Master.
        // Следующее чтение запомнит соответствующее ему положение микшера.
        if self.pct != Some(pct) {
            self.master = None;
        }
        self.apply(pct, at)
    }

    fn measure(&mut self, started: Instant, master: Option<i64>, measured: Option<i64>,
               log: Option<(jiff::civil::DateTime, i64)>) -> bool {
        if self.updated.is_some_and(|at| at > started) { return false; }
        let moved = master.zip(self.master).is_some_and(|(new, old)| new != old);
        self.master = master.or(self.master);
        self.updated = Some(started);
        if let Some((stamp, pct)) = log {
            if let Some((last, _)) = self.last_log {
                if stamp > last {
                    self.last_log = log;
                    return self.apply(pct, started);
                }
            } else if self.pct.is_none() {
                // На старте запоминаем исходную строку. Позже первую новую строку
                // обработает follow_logs, даже если опрос прочитал её чуть раньше.
                self.last_log = log;
            }
        }
        if (self.pct.is_none() || moved) && let Some(pct) = measured {
            return self.apply(pct, started);
        }
        false
    }
}

fn panel_event(pct: i64, stamp: Option<jiff::civil::DateTime>) {
    if PANEL_VOLUME.send_if_modified(|old| old.event(pct, Instant::now(), stamp)) {
        request_panel_volume();
    }
}

pub(crate) fn publish_volume(pct: i64) {
    panel_event(pct, None);
}

fn temporary_volume() -> bool {
    is_ducked() || is_alarm_vol_active() || is_announce_vol_active()
}

// У platformVolume шкала зависит от модели. Для панели используем нормализованный
// уровень, не отправляя Алисе команды и не меняя логику управления звуком.
pub(crate) fn observe_panel_volume(line: &str) {
    if !line.contains(MARKER) { return; }
    let (Some(level), stamp) = parse_volume_line(line) else { return };
    if temporary_volume() { return; }
    let v = VOL.lock().unwrap();
    if !v.busy {
        panel_event((level * 10.0).round() as i64, stamp.parse().ok());
    }
}

pub(crate) fn request_panel_volume() {
    PANEL_READ.notify_one();
}

// Один фоновый читатель для всех клиентов. Повторные сигналы кнопок объединяются.
pub(crate) async fn watch_panel_volume() {
    let _ = tokio::task::spawn_blocking(panel_percent).await;
    loop {
        PANEL_READ.notified().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Даже без SSE нужен опорный Master для следующей кнопки, HTTP и переподключения.
        let _ = tokio::task::spawn_blocking(panel_percent).await;
    }
}

fn panel_master_percent(master: i64) -> i64 {
    let fine = FINE.lock().unwrap().filter(|&(_, pct)| pct == master).map(|(level, _)| level);
    let known = fine.or_else(|| VOL.lock().unwrap().by_pct.get(&master).copied());
    if let Some(level) = known { return (level * 10.0).round() as i64; }
    (0..=20).min_by_key(|step| (direct_master_pct_f(*step as f64 / 2.0) - master).abs()).unwrap_or(0) * 5
}

pub(crate) fn panel_percent() -> Option<i64> {
    let started = Instant::now();
    let last = *PANEL_VOLUME.borrow();
    if temporary_volume() || VOL.lock().unwrap().busy { return last.pct; }
    // VOL.set и LIVE_VOL полезны при запуске, но не являются новыми замерами.
    // При повторном чтении учитываем только сдвиг Master или новую строку Алисы.
    let master = master_percent();
    let measured = if last.pct.is_none() {
        read_percent(precise_speaker_volume)
    } else {
        master.map(panel_master_percent)
    };
    let (level, stamp) = alice_volume_log();
    let log = stamp.parse().ok().zip(level.map(|v| (v * 10.0).round() as i64));
    if !temporary_volume() && !VOL.lock().unwrap().busy {
        PANEL_VOLUME.send_if_modified(|old| old.measure(started, master, measured, log));
    }
    PANEL_VOLUME.borrow().pct
}

/// Громкость колонки в процентах 0..100 с шагом 5 (None — неизвестна).
pub fn speaker_percent() -> Option<i64> {
    read_percent(|| speaker_volume().map(|l| l as f64))
}

fn read_percent(fallback: impl FnOnce() -> Option<f64>) -> Option<i64> {
    let fine = if alarm_active_level().is_some() || announce_active_level().is_some() || ducked_level().is_some() {
        None
    } else {
        let pct_now = master_percent();
        FINE.lock().unwrap().filter(|&(_, pct)| Some(pct) == pct_now).map(|(level, _)| level)
    };
    let level = fine.or_else(fallback)?;
    Some(((level * 2.0).round() * 5.0) as i64)
}

/// Громкость колонки в процентах из панели. Без Алисы — точно (шаг 5 %), с Алисой и в будильнике —
/// по её шкале 0..10. Возвращает выставленный процент.
pub fn set_volume_percent(pct: i64) -> Result<i64, String> {
    let applied = apply_volume_percent(pct)?;
    volume_changed(applied);
    Ok(applied)
}

/// То же для «умной громкости»: громкость меняет колонка, а не человек, плагины о ней не узнают.
pub(crate) fn set_volume_percent_quiet(pct: i64) -> Result<i64, String> {
    let applied = apply_volume_percent(pct)?;
    service_volume_changed(applied);
    Ok(applied)
}

fn normalize_volume_percent(pct: i64) -> i64 {
    (pct.clamp(0, 100) as f64 / 5.0).round() as i64 * 5
}

/// В ночном режиме входящая синхронизация не должна поднимать громкость этой колонки.
/// Возвращает текущую громкость, если повышение нужно отклонить; current читается лениво.
fn sync_raise_blocked(
    active: bool,
    dismissed: bool,
    current: impl FnOnce() -> Option<i64>,
    target: i64,
) -> Option<i64> {
    if !active || dismissed {
        return None;
    }
    let current = current()?;
    (target > current).then_some(current)
}

/// Установить громкость без обратного оповещения других колонок (используется синхронизацией).
/// В активном ночном режиме по громкости повышение игнорируется, понижение применяется.
pub fn set_volume_percent_from_sync(pct: i64) -> Result<i64, String> {
    let target = normalize_volume_percent(pct);
    let active = NIGHT_ACTIVE.get().is_some_and(|night| night());
    let dismissed = NIGHT_VOLUME.lock().unwrap().dismissed;
    if let Some(current) = sync_raise_blocked(active, dismissed, speaker_percent, target) {
        log::debug!("ночной режим: синхронизация {target}% отклонена, остаётся {current}%");
        return Ok(current);
    }
    let _write = VOLUME_WRITE.lock().unwrap();
    if is_alarm_vol_active() || is_announce_vol_active() {
        return speaker_percent().ok_or_else(|| "Громкость занята".into());
    }
    let applied = apply_volume_percent_locked(target, is_alice_available())?;
    drop(_write);
    plugin::notify(applied);
    Ok(applied)
}

/// Пульт плагина должен знать дискретность шкалы перед регистрацией плеера.
#[cfg(feature = "lua")]
pub(crate) fn player_volume() -> Option<(i64, i64)> {
    let _write = VOLUME_WRITE.try_lock().ok()?;
    if is_alarm_vol_active() || is_announce_vol_active() {
        return None;
    }
    let percent = speaker_percent()?;
    Some((percent, if is_alice_available() { 10 } else { 20 }))
}

fn checked_player_volume(
    pct: i64,
    expected: i64,
    current: Option<i64>,
    whole_steps: bool,
    night_limited: bool,
    write: impl FnOnce(i64) -> Result<i64, String>,
) -> Result<Option<i64>, String> {
    let Some(current) = current else { return Ok(None) };
    if !(0..=100).contains(&pct) || !(0..=100).contains(&expected) {
        return Ok(None);
    }
    let step = if whole_steps { 10 } else { 5 };
    let target = (pct + step / 2) / step * step;
    // После перехода с шага 5% на 10% прежние 15% нельзя превратить в 20%
    // при команде «тише» или повторном сообщении о том же уровне.
    if current != expected || target == current || target.cmp(&current) != pct.cmp(&current)
        || (night_limited && target > current)
    {
        return Ok(Some(current));
    }
    write(target).map(Some)
}

/// Сравнение и запись под одной блокировкой с кнопками и будильником.
/// При занятом микшере пульт перечитает уровень вместо отложенной записи.
#[cfg(feature = "lua")]
pub(crate) fn sync_player_volume(pct: i64, expected: i64) -> Result<Option<i64>, String> {
    // Порядок блокировок как в night_cap_checked.
    let night = NIGHT_ACTIVE.get().is_some_and(|night| night());
    let limited = night && !NIGHT_VOLUME.lock().unwrap().dismissed;
    let Ok(_write) = VOLUME_WRITE.try_lock() else { return Ok(None) };
    if is_alarm_vol_active() || is_announce_vol_active() {
        return Ok(None);
    }
    let whole_steps = is_alice_available();
    checked_player_volume(pct, expected, speaker_percent(), whole_steps, limited, |target| {
        let applied = apply_volume_percent_locked(target, whole_steps)?;
        plugin::notify(applied);
        Ok(applied)
    })
}

/// На телефоне при подключении может быть 100%, а на колонке 15%. Пока
/// шкалы не совпали, шаг «тише» не должен сделать колонку громче.
#[cfg(any(unix, test))]
fn phone_target(current: i64, previous_phone: i64, requested: i64) -> i64 {
    if requested == previous_phone { return current; }
    if requested == 0 { return 0; }
    if current.abs_diff(previous_phone) <= 5 {
        if requested < previous_phone { requested.min(current) } else { requested.max(current) }
    } else {
        (current + (requested - previous_phone).clamp(-10, 10)).clamp(0, 100)
    }
}

/// Только подтверждённая запись даёт право на последующий возврат.
/// Не вызываем volume_changed, иначе изменение уйдёт обратно на телефон.
#[cfg(unix)]
pub(crate) fn sync_bt_volume(
    pct: i64, previous_phone: Option<i64>, expected: Option<i64>, allowed: impl FnOnce() -> bool,
) -> Option<(i64, i64)> {
    let night = NIGHT_ACTIVE.get().is_some_and(|night| night());
    let limited = night && !NIGHT_VOLUME.lock().unwrap().dismissed;
    let _write = VOLUME_WRITE.try_lock().ok()?;
    if is_alarm_vol_active() || is_announce_vol_active() || is_muted() || is_ducked()
        || VOL.lock().unwrap().busy { return None; }
    let current = speaker_percent()?;
    let whole = is_alice_available();
    let pct = previous_phone.map_or(pct, |prev| phone_target(current, prev, pct));
    let mut written = None;
    checked_player_volume(pct, expected.unwrap_or(current), Some(current), whole, limited, |target| {
        if !allowed() { return Ok(current); }
        let applied = apply_volume_percent_locked(target, whole)?;
        written = Some((current, applied));
        Ok(applied)
    }).ok()?;
    drop(_write);
    if let Some((_, applied)) = written { plugin::notify(applied); }
    written
}

fn apply_volume_percent(pct: i64) -> Result<i64, String> {
    let _write = VOLUME_WRITE.lock().unwrap();
    apply_volume_percent_locked(normalize_volume_percent(pct), is_alarm_vol_active() || is_alice_available())
}

/// Вызывающий держит VOLUME_WRITE и уже округлил процент.
fn apply_volume_percent_locked(pct: i64, whole_steps: bool) -> Result<i64, String> {
    let level = pct as f64 / 10.0;
    if whole_steps {
        let lvl = level.round() as i64;
        apply_volume_level(lvl)?;
        return Ok(lvl * 10);
    }
    let master = direct_master_pct_f(level);
    let applied = amixer_set_read(&format!("{master}%"))?;
    let rounded = level.round() as i64;
    save_volume(rounded);
    remember_live_level(rounded);
    *LIVE_VOL.lock().unwrap() = Some((level, Instant::now()));
    crate::vqe_ctl::set_volume(rounded);
    *FINE.lock().unwrap() = Some((level, applied.unwrap_or(master)));
    publish_volume(pct);
    log::info!("громкость колонки: {pct}%");
    Ok(pct)
}

/// Громкость кольца Orion: дробный уровень 0..10, шкала идёт за пальцем без ступенек.
/// Без Алисы пишем ALSA Master напрямую, поэтому уровень не округляется до 5 %.
pub fn set_volume_level_fine(level: f64) -> Result<f64, String> {
    note_user_volume_change();
    let level = if level.is_finite() { level.clamp(0.0, 10.0) } else { 0.0 };
    let _write = VOLUME_WRITE.lock().unwrap();
    if is_alarm_vol_active() || is_alice_available() {
        let lvl = level.round() as i64;
        apply_volume_level(lvl)?;
        drop(_write);
        plugin::notify(lvl * 10);
        return Ok(lvl as f64);
    }
    let master = direct_master_pct_f(level);
    // Палец шлёт события часто: если Master уже такой же, amixer не дёргаем.
    let fresh = LIVE_VOL.lock().unwrap().is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(4));
    let cached = fresh && FINE.lock().unwrap().is_some_and(|(_, pct)| pct == master);
    let applied = if cached { Some(master) } else { amixer_set_read(&format!("{master}%"))? };
    let rounded = level.round() as i64;
    save_volume(rounded);
    remember_live_level(rounded);
    *LIVE_VOL.lock().unwrap() = Some((level, Instant::now()));
    crate::vqe_ctl::set_volume(rounded);
    *FINE.lock().unwrap() = Some((level, applied.unwrap_or(master)));
    let pct = (level * 10.0).round() as i64;
    let mut last = FINE_LOG.lock().unwrap();
    if *last != Some(pct) {
        *last = Some(pct);
        log::info!("громкость колонки: {pct}%");
    }
    drop(last);
    publish_volume(pct);
    drop(_write);
    volume_changed(pct);
    Ok(level)
}

static FINE_LOG: LazyLock<Mutex<Option<i64>>> = LazyLock::new(Mutex::default);

/// Текущая дробная громкость 0..10 (шаг 0.5) — для плавной шкалы на кольце Orion.
pub fn current_fine_level() -> f64 {
    let fresh = LIVE_VOL.lock().unwrap().is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(4));
    let cached = FINE.lock().unwrap().filter(|_| fresh).map(|(level, _)| level);
    cached.unwrap_or_else(|| {
        let pct_now = master_percent();
        FINE.lock().unwrap().filter(|&(_, pct)| Some(pct) == pct_now).map(|(level, _)| level)
            .unwrap_or_else(|| speaker_volume().unwrap_or(5) as f64)
    })
}

/// Уровень неизвестен, но шаг Алиса сделает от настоящего.
fn step_unknown(dir: i64) {
    if let Err(e) = alice::text(if dir < 0 { "тише" } else { "громче" }, true) {
        log::info!("громкость: {e}");
    }
}

/// Шаг громкости колонки на dir (±1). Возвращает новый уровень 0..10.
pub fn step_volume(dir: i64) -> i64 {
    note_user_volume_change();
    let _write = VOLUME_WRITE.lock().unwrap();
    let Some(now) = speaker_volume().or_else(|| (!is_alice_available()).then_some(5)) else {
        step_unknown(dir);
        return (5 + dir).clamp(0, 10);
    };
    let next = (now + dir).clamp(0, 10);
    if let Err(e) = apply_volume_level(next) {
        log::info!("громкость: {e}");
        return speaker_volume().unwrap_or(next);
    }
    log::info!("громкость колонки: {next}");
    drop(_write);
    volume_changed(next * 10);
    next
}

pub fn update_live_volume(level_0_10: f64) {
    if level_0_10.is_finite() {
        let clamped = level_0_10.clamp(0.0, 10.0);
        *LIVE_VOL.lock().unwrap() = Some((clamped, Instant::now()));
        VOL.lock().unwrap().know(clamped);
        if !is_alarm_vol_active() && !is_announce_vol_active() && !is_ducked() {
            remember_bt_gain(direct_master_pct_f(clamped), None);
        }
        static LAST_LIVE_PCT: LazyLock<Mutex<Option<i64>>> = LazyLock::new(Mutex::default);
        let pct = ((clamped * 2.0).round() * 5.0) as i64;
        let prev = LAST_LIVE_PCT.lock().unwrap().replace(pct);
        let busy = VOL.lock().unwrap().busy;
        if prev != Some(pct) && !busy && !is_ducked() && !is_announce_vol_active() && !is_alarm_vol_active() {
            publish_volume(pct);
        }
        if prev.is_some_and(|old| old != pct) && !busy {
            // Внешняя смена через Алису (кнопка, приложение): не перезатирать прямым возвратом Master.
            cancel_announce_vol_restore(true);
            // Одна служебная запись — одно сообщение Алисы: дальше громкость меняет уже человек.
            let service = SERVICE_VOLUME.lock().unwrap().take()
                .is_some_and(|(own, at)| own == pct && at.elapsed() < Duration::from_secs(10));
            if service {
                crate::multiroom::house::on_local_volume_changed(pct);
            } else {
                volume_changed(pct);
            }
        }
    }
}

/// Событие `speaker.volume` для плагинов (ставит main.rs): сам speakervol о плагинах не знает.
static VOLUME_EVENT: OnceLock<Box<dyn Fn(i64) + Send + Sync>> = OnceLock::new();
static VOLUME_EVENTS: Mutex<VolumeEvents> =
    Mutex::new(VolumeEvents { sent: None, at: None, pending: None, waiting: false });
/// Поворот колёсика даёт десятки изменений: плагину хватит одного события в секунду и итога.
const VOLUME_EVENT_GAP: Duration = Duration::from_secs(1);

pub fn set_volume_event(f: impl Fn(i64) + Send + Sync + 'static) {
    let _ = VOLUME_EVENT.set(Box::new(f));
}

struct VolumeEvents {
    sent: Option<i64>,
    at: Option<Instant>,
    pending: Option<i64>,
    waiting: bool,
}

#[derive(Debug, PartialEq)]
enum VolumeStep {
    Send(i64),
    /// Отправить итог позже, когда пройдёт пауза.
    Wait(Duration),
    Skip,
}

impl VolumeEvents {
    fn change(&mut self, pct: i64, now: Instant) -> VolumeStep {
        if self.waiting {
            self.pending = Some(pct);
            return VolumeStep::Skip;
        }
        if self.sent == Some(pct) {
            return VolumeStep::Skip;
        }
        match self.at.map(|at| now.saturating_duration_since(at)) {
            Some(gone) if gone < VOLUME_EVENT_GAP => {
                self.pending = Some(pct);
                self.waiting = true;
                VolumeStep::Wait(VOLUME_EVENT_GAP - gone)
            }
            _ => {
                self.sent = Some(pct);
                self.at = Some(now);
                VolumeStep::Send(pct)
            }
        }
    }
    fn flush(&mut self, now: Instant) -> Option<i64> {
        self.waiting = false;
        let pct = self.pending.take().filter(|&p| self.sent != Some(p))?;
        self.sent = Some(pct);
        self.at = Some(now);
        Some(pct)
    }
}

/// Громкость, которую колонка поставила сама. Алиса сообщит о ней чуть позже, и это тоже не человек.
static SERVICE_VOLUME: Mutex<Option<(i64, Instant)>> = Mutex::new(None);

/// Служебная запись: объявление со своей громкостью, возврат после него, «умная громкость».
fn service_volume_changed(pct: i64) {
    *SERVICE_VOLUME.lock().unwrap() = Some((pct, Instant::now()));
    crate::multiroom::house::on_local_volume_changed(pct);
}

/// Громкость поменял человек: синхронизация дома и событие плагинам. Приглушение под разговор
/// сюда не приходит, а подъём будильника пропускаем.
fn volume_changed(pct: i64) {
    crate::tone::volume(pct);
    plugin::notify(pct);
    share_volume(pct);
}

pub(crate) fn share_volume(pct: i64) {
    #[cfg(unix)]
    if !is_alarm_vol_active() && !is_announce_vol_active() {
        crate::bluetooth::media::local_change(pct);
    }
    crate::multiroom::house::on_local_volume_changed(pct);
    let Some(emit) = VOLUME_EVENT.get() else { return };
    if is_alarm_vol_active() {
        return;
    }
    let step = VOLUME_EVENTS.lock().unwrap().change(pct.clamp(0, 100), Instant::now());
    match step {
        VolumeStep::Send(pct) => emit(pct),
        VolumeStep::Wait(after) => {
            std::thread::spawn(move || {
                std::thread::sleep(after);
                let pct = {
                    let mut events = VOLUME_EVENTS.lock().unwrap();
                    if is_alarm_vol_active() {
                        events.pending = None;
                    }
                    events.flush(Instant::now())
                };
                if let Some(pct) = pct {
                    emit(pct);
                }
            });
        }
        VolumeStep::Skip => {}
    }
}

fn live_volume() -> Option<f64> {
    LIVE_VOL
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(_, at)| at.elapsed() < Duration::from_secs(15))
        .map(|(v, _)| *v)
}

fn recent(t: Option<Instant>, d: Duration) -> bool {
    t.is_some_and(|t| t.elapsed() < d)
}

/// Громкость колонки 0..10 (None — неизвестна).
pub fn speaker_volume() -> Option<i64> {
    precise_speaker_volume().map(|v| v.round() as i64)
}

// Панели нужны и полууровни (55% не должны превращаться в 60% при опросе).
fn precise_speaker_volume() -> Option<f64> {
    if let Some(level) = alarm_active_level() {
        return Some(level);
    }
    if let Some(level) = announce_pre_level() {
        return Some(level as f64);
    }
    if let Some(level) = ducked_level() {
        return Some(level);
    }
    {
        let v = VOL.lock().unwrap();
        if let Some(set) = v.set
            && (v.busy || recent(v.set_at, Duration::from_secs(3)))
        {
            return Some(set as f64);
        }
    }
    current_volume()
}

/// Уровень Алисы 0..10 с половинками: свежий iohub/stereo_pair -> свежая строка журнала -> Master.
fn current_volume() -> Option<f64> {
    if let Some(level) = ducked_level() {
        return Some(level);
    }
    if let Some(level) = announce_pre_level() {
        return Some(level as f64);
    }
    if let Some(v) = live_volume() {
        return Some(v);
    }
    if alice_booting(WAITING_ALICE.get().map(Instant::elapsed), is_alice_available) {
        return None;
    }
    let (v, stamp) = alice_volume_log();
    if alice_hides_volume() {
        return VOL.lock().unwrap().learn(v, &stamp);
    }
    let pct = master_percent();
    // Без Алисы её журнал не обновляется: последняя строка так и осталась бы «громкостью»,
    // и ночной режим каждую минуту убавлял бы уже убавленное.
    if let Some(level) = own_direct_level(*DIRECT_LEVEL.lock().unwrap(), pct)
        && !is_alice_available()
    {
        return Some(level);
    }
    let mut st = VOL.lock().unwrap();
    if let Some(own) = st.own.clone() {
        if own_level_holds(&own, pct, &stamp) {
            return Some(own.level as f64);
        }
        log::info!("громкость: изменили не мы (журнал или Master), перечитываю уровень");
        st.own = None;
    }
    if let Some(v) = v
        && stamp != st.last_stamp
    {
        st.last_stamp = stamp;
        if let Some(p) = pct {
            st.by_pct.insert(p, v);
        }
        return Some(v);
    }
    if let Some(known) = pct.and_then(|p| st.by_pct.get(&p)) {
        return Some(*known);
    }
    if let Some(v) = v {
        if let Some(p) = pct
            && st.by_pct.is_empty()
        {
            st.by_pct.insert(p, v); // первое чтение: считаем журнал верным для текущего Master
        }
        return Some(v);
    }
    pct.map(master_level_from_pct)
}

/// Журналы Алисы: «glagol … Changed volume to 0.7». Маленькие (ротация на ~110 КБ) — смотрим и предыдущий файл.
const VOL_LOGS: [&str; 4] = [
    "/data/quasar/daemons_logs/glagold.log",
    "/data/quasar/daemons_logs/maind.log",
    "/data/quasar/daemons_logs/glagold.log.1",
    "/data/quasar/daemons_logs/maind.log.1",
];
const MARKER: &str = "Changed volume to ";

/// Самая свежая по времени строка с уровнем из всех журналов: уровень и её метка.
fn alice_volume_log() -> (Option<f64>, String) {
    let mut meta = [(0u64, 0u64); 4];
    for (i, p) in VOL_LOGS.iter().enumerate() {
        if let Ok(m) = std::fs::metadata(p) {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs().saturating_mul(1_000_000_000).saturating_add(d.subsec_nanos() as u64))
                .unwrap_or(0);
            meta[i] = (m.len(), mtime);
        }
    }
    if meta == [(0, 0); 4] {
        return (None, String::new());
    }
    {
        let st = VOL.lock().unwrap();
        if st.log_meta == meta {
            return st.log_cached.clone();
        }
    }
    let mut best: (Option<f64>, String) = (None, String::new());
    for p in VOL_LOGS {
        if let (Some(v), stamp) = last_volume_in(p)
            && stamp >= best.1
        {
            best = (Some(v), stamp);
        }
    }
    // Строка из прошлой загрузки — не текущая громкость: Алиса могла поднять свой уровень,
    // ничего не записав (Миди). Метку оставляем, чтобы новая строка заметилась как смена.
    if best.0.is_some() && stamp_before_boot(&best.1) {
        best.0 = None;
    }
    let mut st = VOL.lock().unwrap();
    st.log_meta = meta;
    st.log_cached = best.clone();
    best
}

fn stamp_before_boot(stamp: &str) -> bool {
    let Some(uptime) = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
    else {
        return false;
    };
    let boot_ms = jiff::Timestamp::now().as_millisecond() - (uptime * 1000.0) as i64;
    stamp_ms_before(stamp, boot_ms, &jiff::tz::TimeZone::system())
}

/// Метка журнала quasar («2026-12-10 12:13:22.272», системный пояс) раньше момента `ms`.
fn stamp_ms_before(stamp: &str, ms: i64, tz: &jiff::tz::TimeZone) -> bool {
    stamp
        .parse::<jiff::civil::DateTime>()
        .ok()
        .and_then(|dt| dt.to_zoned(tz.clone()).ok())
        .is_some_and(|z| z.timestamp().as_millisecond() < ms)
}

fn last_volume_in(path: &str) -> (Option<f64>, String) {
    let Ok(mut f) = std::fs::File::open(path) else { return (None, String::new()) };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let off = size.saturating_sub(64 << 10);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(off)).is_err() || f.read_to_end(&mut buf).is_err() {
        return (None, String::new());
    }
    let text = String::from_utf8_lossy(&buf);
    let (v, stamp) = parse_volume_line(&text);
    if !midi() {
        return (v, stamp);
    }
    let (own, own_stamp) = parse_midi_volume(&text);
    if own.is_some() && own_stamp >= stamp { (own, own_stamp) } else { (v, stamp) }
}

/// Миди пишет свою шкалу 0..20: «[2026-12-10 12:13:22.272] … onVolumeChanged: platformVolume: 9, …, stream: MEDIA».
fn parse_midi_volume(log: &str) -> (Option<f64>, String) {
    log.lines()
        .rev()
        .find_map(|line| {
            let (head, rest) = line.split_once("onVolumeChanged: platformVolume: ")?;
            let level: f64 = rest.split(',').next()?.trim().parse().ok()?;
            let stamp = head.split('[').filter_map(|s| s.split(']').next())
                .find(|s| s.len() >= 19 && s.as_bytes()[4] == b'-' && s.as_bytes()[10] == b' ')?;
            (rest.contains("stream: MEDIA") && (0.0..=20.0).contains(&level)).then(|| (Some(level / 2.0), stamp.into()))
        })
        .unwrap_or_default()
}

/// Последняя строка «Changed volume to X» (ищем с конца, без регулярки): уровень 0..10 с половинками и время строки.
pub fn parse_volume_line(b: &str) -> (Option<f64>, String) {
    let Some(i) = b.rfind(MARKER) else { return (None, String::new()) };
    let num = &b[i + MARKER.len()..];
    let num = &num[..num.find(['\r', '\n', ' ']).unwrap_or(num.len())];
    let Ok(v) = num.parse::<f64>() else { return (None, String::new()) };
    if !(0.0..=1.001).contains(&v) {
        return (None, String::new());
    }
    let line = &b[b[..i].rfind('\n').map_or(0, |j| j + 1)..i];
    // метка вида [2026-11-17 03:14:57.123]
    let stamp = line
        .split('[')
        .filter_map(|s| s.split(']').next())
        .find(|s| s.len() >= 19 && s.as_bytes()[4] == b'-' && s.as_bytes()[10] == b' ' && s[..4].bytes().all(|c| c.is_ascii_digit()))
        .unwrap_or("")
        .to_string();
    (Some((v * 20.0).round() / 2.0), stamp) // 0.55 → 5.5
}

fn parse_mini1_arg(arg: &str) -> Result<String, String> {
    if matches!(arg, "mute" | "unmute") {
        Ok(arg.to_owned())
    } else if let Some(pct) = arg.strip_suffix('%').and_then(|n| n.trim().parse::<i64>().ok()) {
        Ok(crate::mini1::step(pct).to_string())
    } else {
        Err("неизвестная команда громкости Мини 1".into())
    }
}

fn mini1_set_arg(arg: &str) -> Result<i64, String> {
    let cmd = parse_mini1_arg(arg)?;
    crate::mini1::master(Some(&cmd))
}

fn amixer_bin() -> &'static str {
    // В дочернем процессе теста Bluetooth весь аудиотракт подменён через PATH.
    #[cfg(all(test, target_os = "linux"))]
    if std::env::var_os("JARVIS_TEST_BLUETOOTH_DIR").is_some() { return "amixer"; }
    static BIN: OnceLock<&'static str> = OnceLock::new();
    BIN.get_or_init(|| {
        ["/system/workdir/bin/amixer", "/usr/bin/amixer", "/bin/amixer"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .unwrap_or("amixer")
    })
}

fn amixer_cmd(args: &[&str]) -> Command {
    let mut cmd = Command::new(amixer_bin());
    cmd.args(args);
    if Path::new("/system/vendor/quasar/libs").is_dir() || Path::new("/system/vendor/quasar/lib").is_dir() {
        cmd.env(
            "LD_LIBRARY_PATH",
            "/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib:/usr/lib",
        );
    }
    cmd
}

fn run_amixer(tail: &[&str]) -> Result<std::process::Output, String> {
    let mut card0 = Vec::with_capacity(2 + tail.len());
    card0.extend_from_slice(&["-c", "0"]);
    card0.extend_from_slice(tail);
    let first = amixer_cmd(&card0).output();
    if let Ok(out) = &first
        && out.status.success()
    {
        return first.map_err(|e| e.to_string());
    }
    let second = amixer_cmd(tail).output();
    match second {
        Ok(out) if out.status.success() => Ok(out),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let txt = err.trim();
            let detail: String = if txt.is_empty() {
                String::from_utf8_lossy(&out.stdout).trim().chars().take(120).collect()
            } else {
                txt.chars().take(120).collect()
            };
            Err(if detail.is_empty() {
                format!("amixer ({}): завершился с {}", amixer_bin(), out.status)
            } else {
                format!("amixer ({}, {}): {detail}", amixer_bin(), out.status)
            })
        }
        Err(e) => Err(format!("amixer ({}): {e}", amixer_bin())),
    }
}

/// Регулятор Master в процентах.
fn master_percent() -> Option<i64> {
    if crate::mini1::has_master() {
        return crate::mini1::master(None).ok().map(crate::mini1::pct);
    }
    // -c 0 — сразу карта колонки: без него amixer разбирает весь конфиг ALSA и во время музыки думает 2+ с
    let out = run_amixer(&["sget", "Master"]).ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let i = s.find('[')?;
    let rest = &s[i + 1..];
    let j = rest.find("%]")?;
    rest[..j].parse().ok()
}

/// Master и его уровень в дБ: «Playback 140 [55%] [-23.00dB]».
fn master_state() -> Option<(i64, Option<f64>)> {
    if crate::mini1::has_master() {
        return crate::mini1::master(None).ok().map(|s| (crate::mini1::pct(s), None));
    }
    let out = run_amixer(&["sget", "Master"]).ok()?;
    parse_master(&String::from_utf8_lossy(&out.stdout))
}

fn parse_master(s: &str) -> Option<(i64, Option<f64>)> {
    let i = s.find('[')?;
    let rest = &s[i + 1..];
    let j = rest.find("%]")?;
    let pct = rest[..j].trim().parse().ok()?;
    let after = &rest[j + 2..];
    let db = after
        .find('[')
        .map(|k| &after[k + 1..])
        .and_then(|r| r.find("dB]").map(|e| &r[..e]))
        .and_then(|v| v.trim().parse::<f64>().ok());
    Some((pct, db))
}

// --- Приглушение музыки Алисы на время разговора ---
// Master — softvol на «default» (/etc/asound.conf), через него играют и Алиса, и Джарвис.
// Убавляем Master, а Джарвис на это время играет мимо softvol (в его slave) и сам
// умножает голос на прежний уровень Master: музыка тише, голос как был.

/// Глубина приглушения по умолчанию, дБ; в настройках `alice_duck_db`.
pub const DEFAULT_DUCK_DB: f64 = 14.0;
// softvol по умолчанию: −51…0 дБ линейно по 256 шагам
const SOFTVOL_MIN_DB: f64 = -51.0;

struct Duck {
    pre_pct: i64,
    ducked_pct: i64,
    pre_level: f64,
    gain: f64,
    /// Разговор закончен, громкость плавно возвращается: номер подъёма, чтобы старый не мешал новому.
    rising: Option<u64>,
}

static DUCK: Mutex<Option<Duck>> = Mutex::new(None);
static DUCK_WANTED: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();
static DUCK_DEPTH: OnceLock<Box<dyn Fn() -> f64 + Send + Sync>> = OnceLock::new();

/// Когда музыку надо приглушить (играет Алиса, а не плеер Джарвиса).
pub fn set_duck_wanted(f: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = DUCK_WANTED.set(Box::new(f));
}

/// Насколько убавлять Master (дБ). Читается при каждом приглушении, перезапуск не нужен.
pub fn set_duck_depth(f: impl Fn() -> f64 + Send + Sync + 'static) {
    let _ = DUCK_DEPTH.set(Box::new(f));
}

fn duck_db() -> f64 {
    DUCK_DEPTH.get().map_or(DEFAULT_DUCK_DB, |depth| depth())
}

/// Музыка приглушена под разговор. Пока громкость уже возвращается — нет: новый разговор её снова убавит.
pub fn is_ducked() -> bool {
    DUCK.lock().unwrap().as_ref().is_some_and(|d| d.rising.is_none())
}

/// Перед голосом Джарвиса: приглушить сразу, чтобы и первый ответ («Да?») шёл мимо Master,
/// а не стал тише посреди фразы. Возвращает громкость обратно фоновый цикл музыки.
pub fn duck_before_voice() {
    if !is_ducked() && DUCK_WANTED.get().is_some_and(|wanted| wanted()) {
        duck_begin();
    }
}

/// PCM мимо регулятора Master, если «default» на колонке — softvol над другим PCM.
pub fn bypass_pcm() -> Option<&'static str> {
    static PCM: OnceLock<Option<String>> = OnceLock::new();
    PCM.get_or_init(|| softvol_slave(&std::fs::read_to_string("/etc/asound.conf").unwrap_or_default()))
        .as_deref()
}

fn pcm_block<'a>(conf: &'a str, name: &str) -> Option<&'a str> {
    let start = [format!("pcm.!{name}"), format!("pcm.{name}")]
        .iter()
        .find_map(|h| conf.find(&format!("{h} {{")).or_else(|| conf.find(&format!("{h}{{"))))?;
    let body = &conf[start..];
    let open = body.find('{')?;
    let mut depth = 0;
    for (i, c) in body[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&body[open + 1..open + i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn quoted_after<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    let rest = &block[block.find(key)? + key.len()..];
    let rest = &rest[rest.find('"')? + 1..];
    Some(&rest[..rest.find('"')?])
}

fn softvol_block(conf: &str) -> Option<&str> {
    let default = pcm_block(conf, "default")?;
    pcm_block(conf, quoted_after(default, "playback.pcm")?)
}

/// Нижний край шкалы Master: у Миди в конфигурации −60 дБ, а не −51 по умолчанию.
fn softvol_min_db(conf: &str) -> f64 {
    softvol_block(conf)
        .and_then(|b| b.split_once("min_dB"))
        .and_then(|(_, v)| v.split_whitespace().next()?.parse::<f64>().ok())
        .filter(|v| (-120.0..-10.0).contains(v))
        .unwrap_or(SOFTVOL_MIN_DB)
}

/// Процент Master, который тише нынешнего на `depth` дБ. Шаг шкалы считаем по самой колонке.
fn ducked_pct(pct: i64, db: f64, min_db: f64, depth: f64) -> i64 {
    let step = (db - min_db) / pct.max(1) as f64;
    if step <= 0.0 { return pct; }
    ((pct as f64 - depth / step).round() as i64).max(1)
}

fn softvol_slave(conf: &str) -> Option<String> {
    let vol = softvol_block(conf)?;
    if !vol.contains("softvol") || !vol.contains("Master") {
        return None;
    }
    let slave = quoted_after(vol, "slave.pcm")?;
    let block = pcm_block(conf, slave)?;
    // У Миди за регулятором сразу dmix на 4 канала: моно он не примет, нужен преобразователь.
    Some(if block.contains("type plug") { slave.to_string() } else { format!("plug:{slave}") })
}

fn softvol_db(pct: i64) -> f64 {
    SOFTVOL_MIN_DB * (1.0 - pct.clamp(0, 100) as f64 / 100.0)
}

fn softvol_pct(db: f64) -> i64 {
    ((1.0 - db / SOFTVOL_MIN_DB) * 100.0).round().clamp(0.0, 100.0) as i64
}

fn ducked_level() -> Option<f64> {
    DUCK.lock().unwrap().as_ref().map(|d| d.pre_level)
}

/// Пока музыка приглушена: во сколько раз Джарвису умножить голос, играя мимо Master.
pub fn duck_gain() -> Option<f64> {
    DUCK.lock().unwrap().as_ref().map(|d| d.gain)
}

/// Убавить Master на время разговора. false — на этой колонке так нельзя (или уже тихо).
pub fn duck_begin() -> bool {
    if is_alarm_vol_active() || is_announce_vol_active() || is_muted() || bypass_pcm().is_none() {
        return false;
    }
    if let Some(d) = DUCK.lock().unwrap().as_mut() {
        // Позвали снова, пока музыка поднималась: прежний уровень уже известен, просто убавляем.
        if d.rising.take().is_some() {
            save_duck_marker(d.pre_pct, d.ducked_pct);
            let _ = amixer_set(&[&format!("{}%", d.ducked_pct)]);
        }
        return true;
    }
    let Some((pct, db)) = master_state() else { return false };
    let db = db.unwrap_or_else(|| softvol_db(pct));
    static MIN_DB: OnceLock<f64> = OnceLock::new();
    let min_db = *MIN_DB.get_or_init(|| softvol_min_db(&std::fs::read_to_string("/etc/asound.conf").unwrap_or_default()));
    let ducked_pct = ducked_pct(pct, db, min_db, duck_db());
    if ducked_pct >= pct {
        return false;
    }
    let pre_level = speaker_level();
    *DUCK.lock().unwrap() = Some(Duck { pre_pct: pct, ducked_pct, pre_level, gain: 10f64.powf(db / 20.0), rising: None });
    save_duck_marker(pct, ducked_pct);
    if amixer_set(&[&format!("{ducked_pct}%")]).is_err() {
        *DUCK.lock().unwrap() = None;
        clear_duck_marker();
        return false;
    }
    if let Some((now, _)) = master_state()
        && let Some(d) = DUCK.lock().unwrap().as_mut()
    {
        d.ducked_pct = now;
        save_duck_marker(d.pre_pct, now);
    }
    true
}

// Метка «Master приглушён» в /tmp: если Джарвис упал посреди разговора, при старте вернём громкость.
fn duck_marker_path() -> std::path::PathBuf {
    std::env::temp_dir().join("jarvisd-duck-master")
}

fn save_duck_marker(pre_pct: i64, ducked_pct: i64) {
    let _ = std::fs::write(duck_marker_path(), format!("{pre_pct} {ducked_pct}"));
}

fn clear_duck_marker() {
    let _ = std::fs::remove_file(duck_marker_path());
}

/// Что вернуть в Master по метке: прежний процент, если сейчас там всё ещё приглушённый.
/// Если за это время громкость меняли руками, оставляем как есть.
fn stale_duck_restore(marker: &str, now_pct: i64) -> Option<i64> {
    let mut it = marker.split_whitespace().map(|v| v.parse::<i64>().ok());
    let (pre, ducked) = (it.next()??, it.next()??);
    ((now_pct - ducked).abs() <= 1 && pre > now_pct).then_some(pre.clamp(0, 100))
}

/// При старте: если прошлый запуск упал приглушённым, не оставлять музыку тихой.
pub fn recover_stale_duck() {
    let path = duck_marker_path();
    let Ok(marker) = std::fs::read_to_string(&path) else { return };
    let _ = std::fs::remove_file(&path);
    if is_ducked() {
        return;
    }
    let Some((now, _)) = master_state() else { return };
    if let Some(pre) = stale_duck_restore(&marker, now) {
        let _ = amixer_set(&[&format!("{pre}%")]);
        log::info!("громкость колонки возвращена после прерванного разговора: {now}% → {pre}%");
    }
}

/// За сколько музыка возвращается после разговора. Шаг softvol постоянный в дБ, поэтому
/// равные шаги процентов на слух звучат ровно.
const DUCK_RISE: Duration = Duration::from_millis(1400);
const DUCK_RISE_STEP: Duration = Duration::from_millis(50);

/// Уровень Master через `elapsed` после начала подъёма.
fn rising_pct(from: i64, to: i64, elapsed: Duration) -> i64 {
    let x = (elapsed.as_secs_f64() / DUCK_RISE.as_secs_f64()).clamp(0.0, 1.0);
    from + ((to - from) as f64 * x).round() as i64
}

/// Плавно вернуть музыку после разговора. Сразу возвращается, поднимает фоновый поток.
/// Кнопка громкости или новый разговор подъём прерывают.
pub fn duck_release() {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (from, to) = {
        let mut duck = DUCK.lock().unwrap();
        let Some(d) = duck.as_mut().filter(|d| d.rising.is_none()) else { return };
        d.rising = Some(id);
        (d.ducked_pct, d.pre_pct)
    };
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut shown = from;
        loop {
            {
                // Замок держим на весь шаг: новое приглушение не должно попасть между чтением и записью.
                let mut duck = DUCK.lock().unwrap();
                if duck.as_ref().is_none_or(|d| d.rising != Some(id)) { return; }
                let next = rising_pct(from, to, start.elapsed());
                let changed = master_state().is_none_or(|(now, _)| (now - shown).abs() > 1);
                if changed || shown == to {
                    *duck = None;
                    clear_duck_marker();
                    return;
                }
                if next != shown {
                    if amixer_set(&[&format!("{next}%")]).is_err() {
                        let _ = amixer_set(&[&format!("{to}%")]);
                        *duck = None;
                        clear_duck_marker();
                        return;
                    }
                    shown = next;
                    save_duck_marker(to, next);
                }
            }
            std::thread::sleep(DUCK_RISE_STEP);
        }
    });
}

/// Вернуть Master сразу (перед будильником). Если громкость за разговор меняли («громче», панель) — оставляем новую.
pub fn duck_end() {
    let Some(d) = DUCK.lock().unwrap().take() else { return };
    clear_duck_marker();
    if d.rising.is_some() || master_state().is_some_and(|(now, _)| (now - d.ducked_pct).abs() <= 1) {
        let _ = amixer_set(&[&format!("{}%", d.pre_pct)]);
    }
}

/// Выставить Master одним запуском amixer и сразу узнать, какой процент получился
/// (amixer печатает новое состояние; округление до шага регулятора видно только там).
fn amixer_set_read(value: &str) -> Result<Option<i64>, String> {
    let state = if crate::mini1::has_master() {
        Some((crate::mini1::pct(mini1_set_arg(value)?), None))
    } else {
        let out = run_amixer(&["sset", "Master", value])?;
        parse_master(&String::from_utf8_lossy(&out.stdout))
    };
    if let Some((pct, db)) = state {
        remember_bt_gain(pct, db);
    } else if let Some(pct) = value.strip_suffix('%').and_then(|v| v.parse().ok()) {
        remember_bt_gain(pct, None);
    }
    Ok(state.map(|(pct, _)| pct))
}

fn amixer_set(args: &[&str]) -> Result<(), String> {
    let [value] = args else { return Err("нужна одна команда громкости".into()) };
    amixer_set_read(value).map(|_| ())
}

// A2DP идёт мимо ALSA Master. Один коэффициент на весь выход вместо второй
// регулировки через AVRCP. У микшера нет ни D-Bus, ни процессов на кадр.
static BT_GAIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

fn bt_gain(pct: i64, db: Option<f64>) -> u32 {
    if pct <= 0 { return 0; }
    let db = db.filter(|v| v.is_finite()).unwrap_or_else(|| softvol_db(pct));
    (32768.0 * 10_f64.powf(db.min(0.0) / 20.0)).round() as u32
}

fn remember_bt_gain(pct: i64, db: Option<f64>) {
    BT_GAIN.store(bt_gain(pct, db), Ordering::Release);
}

/// Читаем реальный Master при открытии и в фоновом потоке. Если за время
/// чтения пользователь уже выставил другой уровень, оставляем его.
#[cfg(unix)]
pub(crate) fn refresh_bt_gain() {
    let prev = BT_GAIN.load(Ordering::Acquire);
    if let Some((pct, db)) = master_state() {
        let _ = BT_GAIN.compare_exchange(prev, bt_gain(pct, db), Ordering::AcqRel, Ordering::Acquire);
    }
}

#[cfg(unix)]
pub(crate) fn bt_output_gain() -> u32 {
    if is_muted() { return 0; }
    match BT_GAIN.load(Ordering::Acquire) {
        u32::MAX => bt_gain(35, None),
        gain => gain,
    }
}

static SAVED_VOLUME: OnceLock<PathBuf> = OnceLock::new();
/// Последний уровень, который мы сами поставили прямо в микшер (без Алисы), с округлением до целого.
static DIRECT_LEVEL: Mutex<Option<i64>> = Mutex::new(None);
const BOOT_ALICE_WAIT_SECS: f64 = 90.0;
static BOOT_RESTORE_PENDING: AtomicBool = AtomicBool::new(false);

fn boot_uptime_secs() -> Option<f64> {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
}

/// Наш уровень, если Master всё ещё стоит там, куда мы его поставили.
/// Кнопки ставят и половинки, а запоминается целое, поэтому проверяем и соседние.
fn own_direct_level(saved: Option<i64>, pct: Option<i64>) -> Option<f64> {
    let (saved, pct) = (saved? as f64, pct?);
    [saved, saved - 0.5, saved + 0.5]
        .into_iter()
        .filter(|level| (0.0..=10.0).contains(level))
        .map(|level| (level, (direct_master_pct_f(level) - pct).abs()))
        .filter(|&(_, off)| off <= 1)
        .min_by_key(|&(_, off)| off)
        .map(|(level, _)| level)
}

/// Без Алисы громкость после перезагрузки никто не восстанавливает: Master стартует на 100%,
/// то есть на 10. Поэтому сами помним последний уровень и сразу после загрузки ставим его.
/// После обычного перезапуска ядра (колонка работает дольше 10 минут) громкость не трогаем.
pub fn restore_saved_volume(data: &Path, alice_expected: bool) {
    if alice_expected {
        let _ = WAITING_ALICE.set(Instant::now());
    }
    if midi() && LEVELS.set(data.to_path_buf()).is_ok() {
        let mut night = NIGHT_VOLUME.lock().unwrap();
        recall_levels(data, &mut VOL.lock().unwrap(), &mut night);
    }
    let path = data.join("speaker-volume");
    let _ = SAVED_VOLUME.set(path.clone());
    let uptime = boot_uptime_secs().unwrap_or(f64::MAX);
    let Some(level) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|v| (0..=10).contains(v))
    else {
        // Сохранённой ещё нет: на работающей колонке (не сразу после загрузки) запоминаем текущую,
        // чтобы первая же перезагрузка не вернула 10.
        if uptime > 600.0 {
            std::thread::spawn(|| {
                let _write = VOLUME_WRITE.lock().unwrap();
                if !is_alarm_vol_active() && !is_alice_available()
                    && let Some(pct) = master_percent()
                {
                    save_volume(master_level_from_pct(pct).round() as i64);
                }
            });
        }
        return;
    };
    *DIRECT_LEVEL.lock().unwrap() = Some(level);
    if uptime > 600.0 {
        return;
    }
    BOOT_RESTORE_PENDING.store(true, Ordering::Release);
    std::thread::spawn(move || {
        struct PendingGuard;
        impl Drop for PendingGuard {
            fn drop(&mut self) {
                BOOT_RESTORE_PENDING.store(false, Ordering::Release);
            }
        }
        let _pending = PendingGuard;
        // Ядро стартует раньше Алисы. Раньше в этот момент ставили свой уровень прямо в микшер,
        // а через ~20 с поднималась Алиса со своим уровнем (на Миди это была 2), и громкость
        // «сама падала». С Алисой громкость — её: ждём её и ничего не трогаем.
        let alice = if alice_expected {
            (0..90).any(|_| {
                let up = is_alice_available();
                if !up {
                    std::thread::sleep(Duration::from_secs(1));
                }
                up
            })
        } else {
            is_alice_available()
        };
        if alice {
            return; // Алиса сама восстановит свою громкость
        }
        let _write = VOLUME_WRITE.lock().unwrap();
        if is_alarm_vol_active() {
            return;
        }
        match set_direct_volume(level) {
            Ok(()) => log::info!("громкость колонки после загрузки: {level} (последняя выставленная)"),
            Err(e) => log::info!("громкость после загрузки: {e}"),
        }
    });
}

fn save_volume(lvl: i64) {
    *DIRECT_LEVEL.lock().unwrap() = Some(lvl);
    let Some(path) = SAVED_VOLUME.get() else { return };
    let text = lvl.to_string();
    if std::fs::read_to_string(path).is_ok_and(|old| old.trim() == text) {
        return;
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn remember_live_level(lvl: i64) {
    let now = Instant::now();
    *LIVE_VOL.lock().unwrap() = Some((lvl as f64, now));
    let mut v = VOL.lock().unwrap();
    v.set = Some(lvl);
    v.set_at = Some(now);
    v.busy = false;
    v.pct = Some(lvl as f64);
    v.pct_at = Some(now);
}

fn set_direct_volume(lvl: i64) -> Result<(), String> {
    let lvl = lvl.clamp(0, 10);
    let pct = direct_master_pct(lvl);
    amixer_set(&[&format!("{pct}%")])?;
    save_volume(lvl);
    remember_live_level(lvl);
    publish_volume(lvl * 10);
    crate::vqe_ctl::set_volume(lvl);
    Ok(())
}

pub fn set_mute(mute: bool) -> Result<(), String> {
    let _write = VOLUME_WRITE.lock().unwrap();
    apply_mute(mute)?;
    if let Some(a) = ALARM_VOL.lock().unwrap().as_mut() {
        a.ramp_paused = true;
    }
    drop(_write);
    plugin::notify_mute();
    Ok(())
}

fn apply_mute(mute: bool) -> Result<(), String> {
    // This is the speaker switch. The microphone has its own hardware latch and VQE control.
    amixer_set(&[if mute { "mute" } else { "unmute" }])?;
    MUTED.store(mute, Ordering::Release);
    Ok(())
}

pub fn is_muted() -> bool {
    MUTED.load(Ordering::Acquire)
}

pub fn hardware_status() -> serde_json::Value {
    let mini1 = crate::mini1::has_master();
    let mini1_step = mini1.then(|| crate::mini1::master(None).ok()).flatten();
    let master_pct = if mini1 {
        mini1_step.map(crate::mini1::pct)
    } else {
        master_percent()
    };
    serde_json::json!({
        "backend": if mini1 { "mini1-pcm" } else { "amixer" },
        "mini1_supported": crate::mini1::supported(),
        "mini1_step": mini1_step,
        "master_pct": master_pct,
        "level": speaker_volume(),
        "percent": speaker_percent(),
        "muted": is_muted(),
        "alice": is_alice_available(),
        "ducked": is_ducked(),
    })
}

struct AlarmVol {
    pre_master_pct: Option<i64>,
    last_master_pct: Option<i64>,
    last_step_at: Instant,
    current_level: f64,
    reached_target: bool,
    pre_level: Option<i64>,
    pre_muted: bool,
    used_alice_fallback: bool,
    target_level: u8,
    ramp_paused: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum AlarmVolumeRestore {
    Master { pct: i64, level: i64 },
    Alice(i64),
}

impl AlarmVol {
    fn set_manual_level(&mut self, level: i64, master_pct: Option<i64>) {
        self.ramp_paused = true;
        self.current_level = level as f64;
        self.last_master_pct = master_pct;
    }

    fn restore_target(&self) -> Option<AlarmVolumeRestore> {
        if let (Some(_), Some(pct)) = (self.last_master_pct, self.pre_master_pct) {
            let level = self.pre_level.unwrap_or_else(|| master_level_from_pct(pct).round() as i64);
            Some(AlarmVolumeRestore::Master { pct, level })
        } else if self.used_alice_fallback {
            self.pre_level.map(AlarmVolumeRestore::Alice)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod alarm_volume_tests {
    use super::*;

    #[test]
    fn manual_alarm_volume_keeps_the_level_to_restore() {
        let mut alarm = AlarmVol {
            pre_master_pct: Some(44),
            last_master_pct: Some(100),
            last_step_at: Instant::now(),
            current_level: 10.0,
            reached_target: true,
            pre_level: Some(4),
            pre_muted: true,
            used_alice_fallback: false,
            target_level: 10,
            ramp_paused: false,
        };
        alarm.set_manual_level(7, Some(75));
        alarm.set_manual_level(10, Some(100));
        assert!(alarm.ramp_paused);
        assert_eq!(alarm.current_level, 10.0);
        assert!(alarm.pre_muted);
        assert_eq!(alarm.restore_target(), Some(AlarmVolumeRestore::Master { pct: 44, level: 4 }));

        alarm.pre_master_pct = None;
        alarm.used_alice_fallback = true;
        alarm.set_manual_level(8, None);
        assert_eq!(alarm.restore_target(), Some(AlarmVolumeRestore::Alice(4)));
    }

    #[test]
    fn mini1_direct_fallback_only_fires_when_ipc_is_silent() {
        assert!(should_fallback_mini1_direct(true, false, false));
        assert!(!should_fallback_mini1_direct(false, false, false));
        assert!(!should_fallback_mini1_direct(true, true, false));
        assert!(!should_fallback_mini1_direct(true, false, true));
    }

    #[test]
    fn verified_volume_waiter_propagates_errors() {
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut v = VOL.lock().unwrap();
            v.set = Some(3);
            v.waiters.push(tx);
        }
        finish_with(Err("aliced недоступен".into()));
        assert_eq!(rx.recv().unwrap(), Err("aliced недоступен".into()));
    }
}

static ALARM_VOL: Mutex<Option<AlarmVol>> = Mutex::new(None);
// Capture, ramp and restore must be ordered with commands from buttons, voice and the panel.
// Readers never take this lock, since a mixer command may wait for a subprocess.
static VOLUME_WRITE: Mutex<()> = Mutex::new(());

// Временная громкость объявлений (HA / плагины): меняем ALSA Master напрямую без сигналов
// и анимации Алисы, а по завершении возвращаем точный исходный процент.
// Порядок блокировок строго односторонний: VOLUME_WRITE -> ANNOUNCE_VOL (внутри ANNOUNCE_VOL другие не берём).
struct AnnounceVol {
    id: u64,
    pre_master_pct: Option<i64>,
    applied_master_pct: Option<i64>,
    target_level: i64,
    pre_level: Option<i64>,
    used_alice_fallback: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum AnnounceVolumeRestore {
    Master { pct: i64, level: i64 },
    Alice { expected: i64, to: i64 },
}

impl AnnounceVol {
    fn restore_target(&self, current_master_pct: Option<i64>) -> Option<AnnounceVolumeRestore> {
        if let (Some(pre_pct), Some(applied_pct)) = (self.pre_master_pct, self.applied_master_pct) {
            if !current_master_pct.is_some_and(|now| (now - applied_pct).abs() <= 1) {
                return None;
            }
            let level = self
                .pre_level
                .unwrap_or_else(|| master_level_from_pct(pre_pct).round() as i64);
            Some(AnnounceVolumeRestore::Master { pct: pre_pct, level })
        } else if self.used_alice_fallback {
            self.pre_level.map(|to| AnnounceVolumeRestore::Alice {
                expected: self.target_level,
                to,
            })
        } else {
            None
        }
    }
}

static ANNOUNCE_VOL: Mutex<Option<AnnounceVol>> = Mutex::new(None);
static ANNOUNCE_VOL_NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) struct AnnounceVolumeGuard {
    id: u64,
}

impl Drop for AnnounceVolumeGuard {
    fn drop(&mut self) {
        announce_vol_end(self.id);
    }
}

pub fn is_announce_vol_active() -> bool {
    ANNOUNCE_VOL.lock().unwrap().is_some()
}

fn announce_active_level() -> Option<f64> {
    let st = ANNOUNCE_VOL.lock().unwrap();
    st.as_ref()
        .filter(|a| a.applied_master_pct.is_some())
        .map(|a| a.target_level as f64)
}

fn announce_pre_level() -> Option<i64> {
    let st = ANNOUNCE_VOL.lock().unwrap();
    let a = st.as_ref()?;
    a.applied_master_pct?;
    a.pre_level
        .or_else(|| a.pre_master_pct.map(|pct| master_level_from_pct(pct).round() as i64))
}

fn announce_needs_change(pre_level: Option<i64>, target: i64, alarm: bool, muted: bool) -> bool {
    !alarm && !muted && pre_level != Some(target)
}

fn announce_marker_path() -> std::path::PathBuf {
    #[cfg(test)]
    return std::env::temp_dir().join(format!("jarvisd-announce-test-{}", std::process::id()));
    #[cfg(not(test))]
    std::env::temp_dir().join("jarvisd-announce-master")
}

fn save_announce_marker(pre_pct: i64, applied_pct: i64) {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(announce_marker_path()) {
        let _ = write!(file, "{pre_pct} {applied_pct}");
    }
}

fn clear_announce_marker() {
    let _ = std::fs::remove_file(announce_marker_path());
}

/// Что вернуть в Master по метке прерванного объявления (оно может быть как тише, так и громче).
fn stale_announce_restore(marker: &str, now_pct: i64) -> Option<i64> {
    let mut it = marker.split_whitespace().map(|v| v.parse::<i64>().ok());
    let (pre, applied) = (it.next()??, it.next()??);
    if it.next().is_some() || !(0..=100).contains(&pre) || !(0..=100).contains(&applied) {
        return None;
    }
    (now_pct.abs_diff(applied) <= 1 && pre != now_pct).then_some(pre)
}

/// При старте: если прошлый запуск упал во время объявления, не оставлять временную громкость.
pub fn recover_stale_announce() {
    use std::io::Read;
    let path = announce_marker_path();
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let Ok(file) = options.open(&path) else { return };
    let Ok(meta) = file.metadata() else { return };
    if !meta.is_file() || meta.len() > 16 { return; }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 { return; }
    }
    let mut marker = String::new();
    if file.take(17).read_to_string(&mut marker).is_err() { return; }
    let _ = std::fs::remove_file(&path);
    if is_announce_vol_active() || is_alarm_vol_active() {
        return;
    }
    let Some((now, _)) = master_state() else { return };
    if let Some(pre) = stale_announce_restore(&marker, now)
        && amixer_set(&[&format!("{pre}%")]).is_ok()
    {
        log::info!("громкость колонки возвращена после прерванного объявления: {now}% → {pre}%");
    }
}

/// Временно выставить громкость объявления (1..10). При наличии ALSA Master меняет его напрямую
/// без сигналов подтверждения и цифр на экране; Алиса используется только как запасной путь.
pub(crate) fn announce_vol_begin(target_level: i64) -> Option<AnnounceVolumeGuard> {
    let target = target_level.clamp(1, 10);
    let _write = VOLUME_WRITE.lock().unwrap();
    if is_alarm_vol_active() || is_muted() {
        return None;
    }
    duck_end();
    let _ = announce_vol_end_locked();
    let pre_level = speaker_volume();
    if !announce_needs_change(pre_level, target, false, false) {
        return None;
    }
    let pre_master_pct = master_percent();
    let alice_worker_active = VOL.lock().unwrap().busy;
    let id = ANNOUNCE_VOL_NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if !alice_worker_active
        && let Some(pre_pct) = pre_master_pct
    {
        let target_pct = direct_master_pct(target);
        if (pre_pct - target_pct).abs() <= 1 {
            return None;
        }
        if let Ok(applied) = amixer_set_read(&format!("{target_pct}%")) {
            let applied_pct = applied.unwrap_or(target_pct);
            save_announce_marker(pre_pct, applied_pct);
            crate::vqe_ctl::set_volume(target);
            *ANNOUNCE_VOL.lock().unwrap() = Some(AnnounceVol {
                id,
                pre_master_pct: Some(pre_pct),
                applied_master_pct: Some(applied_pct),
                target_level: target,
                pre_level,
                used_alice_fallback: false,
            });
            log::info!("объявление: временная громкость Master {pre_pct}% → {applied_pct}% (уровень {target})");
            return Some(AnnounceVolumeGuard { id });
        }
    }
    // Без исходного уровня возврат через Алису невозможен. Не перезаписываем
    // незавершённую ручную регулировку или сохранённый уровень прямого выхода.
    if pre_level.is_none() || alice_worker_active || !is_alice_available() || mini1_direct_active()
        || apply_volume_level(target).is_err() {
        return None;
    }
    *ANNOUNCE_VOL.lock().unwrap() = Some(AnnounceVol {
        id,
        pre_master_pct: None,
        applied_master_pct: None,
        target_level: target,
        pre_level,
        used_alice_fallback: true,
    });
    drop(_write);
    service_volume_changed(target * 10);
    Some(AnnounceVolumeGuard { id })
}

fn announce_vol_end(id: u64) {
    let _write = VOLUME_WRITE.lock().unwrap();
    let taken = {
        let mut st = ANNOUNCE_VOL.lock().unwrap();
        if st.as_ref().is_some_and(|a| a.id == id) {
            st.take()
        } else {
            None
        }
    };
    let Some(a) = taken else { return };
    let alice_restore = restore_announce_locked(&a);
    drop(_write);
    if let Some(to) = alice_restore {
        service_volume_changed(to.clamp(0, 10) * 10);
    }
}

fn announce_vol_end_locked() -> Option<i64> {
    let a = ANNOUNCE_VOL.lock().unwrap().take()?;
    restore_announce_locked(&a)
}

fn restore_announce_locked(a: &AnnounceVol) -> Option<i64> {
    clear_announce_marker();
    let current_pct = a.applied_master_pct.and_then(|_| master_percent());
    match a.restore_target(current_pct) {
        Some(AnnounceVolumeRestore::Master { pct, level }) => {
            match amixer_set(&[&format!("{pct}%")]) {
                Ok(()) => {
                    crate::vqe_ctl::set_volume(level);
                    log::info!("объявление: громкость колонки возвращена к Master {pct}%");
                }
                Err(e) => log::warn!("объявление: не удалось вернуть громкость колонки к Master {pct}%: {e}"),
            }
            None
        }
        Some(AnnounceVolumeRestore::Alice { expected, to }) => {
            if speaker_volume() == Some(expected) && apply_volume_level(to).is_ok() {
                Some(to)
            } else {
                None
            }
        }
        None => None,
    }
}

fn cancel_announce_vol_restore(only_master: bool) {
    let removed = {
        let mut st = ANNOUNCE_VOL.lock().unwrap();
        if st.as_ref().is_some_and(|a| !only_master || !a.used_alice_fallback) {
            st.take().is_some()
        } else {
            false
        }
    };
    if removed {
        clear_announce_marker();
    }
}

pub fn is_alarm_vol_active() -> bool {
    ALARM_VOL.lock().unwrap().is_some()
}

fn alarm_active_level() -> Option<f64> {
    let st = ALARM_VOL.lock().unwrap();
    st.as_ref()
        .filter(|a| a.last_master_pct.is_some())
        .map(|a| a.current_level)
}

/// A volume command during an alarm changes the ring without saving a speaker setting.
/// The caller holds VOLUME_WRITE for the duration of the write.
fn set_alarm_volume(level: i64) -> Option<Result<(), String>> {
    let (alice, has_master) = {
        let alarm = ALARM_VOL.lock().unwrap();
        let a = alarm.as_ref()?;
        (a.used_alice_fallback, a.pre_master_pct.is_some())
    };
    let master_pct = if alice {
        queue_alice_volume(level);
        None
    } else if has_master {
        let pct = direct_master_pct(level);
        if let Err(e) = amixer_set(&[&format!("{pct}%")]) {
            return Some(Err(e));
        }
        crate::vqe_ctl::set_volume(level);
        Some(pct)
    } else {
        return Some(Err("Не удалось определить исходную громкость колонки".into()));
    };
    if let Some(a) = ALARM_VOL.lock().unwrap().as_mut() {
        a.set_manual_level(level, master_pct);
    }
    publish_volume(level * 10);
    Some(Ok(()))
}

/// Подготавливает громкость колонки к будильнику: запоминает исходную громкость (не перезаписывая
/// сохранённую на диске), снимает mute и при наличии ALSA Master выставляет стартовый уровень
/// (`0%` при `fade_in_s > 0` или сразу `target_level`). Возвращает `true`, если активен аппаратный ramp.
pub fn alarm_vol_begin(target_level: u8, fade_in_s: u16) -> bool {
    let _write = VOLUME_WRITE.lock().unwrap();
    let target_level = target_level.clamp(1, 10);
    duck_end();
    let _ = announce_vol_end_locked();
    let existing = {
        let st = ALARM_VOL.lock().unwrap();
        st.as_ref().map(|a| (a.pre_master_pct, a.pre_level, a.pre_muted))
    };
    let (pre_master_pct, pre_level, pre_muted) = match existing {
        Some(prev) => prev,
        None => (master_percent(), speaker_volume(), is_muted()),
    };
    if pre_muted {
        let _ = apply_mute(false);
    }
    let start_level = alarm_ramp_level(0.0,fade_in_s,target_level);
    let start_pct = direct_master_pct_f(start_level);
    let alice_worker_active = VOL.lock().unwrap().busy;
    let hw_ok = !alice_worker_active && pre_master_pct.is_some() && amixer_set(&[&format!("{start_pct}%")]).is_ok();
    if hw_ok {
        publish_volume(start_level.round() as i64 * 10);
        crate::vqe_ctl::set_volume(start_level.round() as i64);
        let now = Instant::now();
        *ALARM_VOL.lock().unwrap() = Some(AlarmVol {
            pre_master_pct,
            last_master_pct: Some(start_pct),
            last_step_at: now,
            current_level: start_level,
            reached_target: fade_in_s == 0,
            pre_level,
            pre_muted,
            used_alice_fallback: false,
            target_level,
            ramp_paused: false,
        });
        if fade_in_s > 0 {
            log::info!(
                "будильник: плавная громкость {start_level} → {target_level} за {} с (Master {start_pct}% → {}%)",
                if fade_in_s == crate::timers::GENTLE_RAMP_S { 60 } else { fade_in_s },
                direct_master_pct(i64::from(target_level))
            );
        } else {
            log::info!("будильник: громкость {target_level} (Master {start_pct}%)");
        }
        return true;
    }

    let used_alice = pre_level.is_some() && is_alice_available();
    if used_alice {
        queue_alice_volume(i64::from(target_level));
    }
    *ALARM_VOL.lock().unwrap() = Some(AlarmVol {
        pre_master_pct,
        last_master_pct: None,
        last_step_at: Instant::now(),
        current_level: f64::from(target_level),
        reached_target: true,
        pre_level,
        pre_muted,
        used_alice_fallback: used_alice,
        target_level,
        ramp_paused: false,
    });
    false
}

/// Делает шаг плавного повышения громкости ALSA Master для будильника.
pub fn alarm_vol_step(elapsed_s: f64, fade_in_s: u16) {
    let _write = VOLUME_WRITE.lock().unwrap();
    let (target_level, last_pct, last_step_at, reached_target) = {
        let st = ALARM_VOL.lock().unwrap();
        let Some(a) = st.as_ref() else { return };
        if a.ramp_paused {
            return;
        }
        let Some(last_pct) = a.last_master_pct else { return };
        (a.target_level, last_pct, a.last_step_at, a.reached_target)
    };
    let level = alarm_ramp_level(elapsed_s, fade_in_s, target_level);
    let next_pct = direct_master_pct_f(level);
    let done = fade_in_s == 0 || elapsed_s >= f64::from(fade_in_s);
    if (reached_target && next_pct == last_pct)
        || (!done && (next_pct == last_pct || last_step_at.elapsed() < Duration::from_millis(200)))
    {
        return;
    }
    if amixer_set(&[&format!("{next_pct}%")]).is_err() {
        return;
    }
    crate::vqe_ctl::set_volume(level.round() as i64);
    let now = Instant::now();
    let mut st = ALARM_VOL.lock().unwrap();
    let Some(a) = st.as_mut() else { return };
    let first_reach = done && !a.reached_target;
    a.last_master_pct = Some(next_pct);
    a.last_step_at = now;
    a.current_level = level;
    publish_volume(level.round() as i64 * 10);
    if done {
        a.reached_target = true;
    }
    if first_reach {
        log::info!("будильник: громкость достигла {} (Master {next_pct}%)", a.target_level);
    }
}

/// Возвращает громкость и состояние mute, которые были до будильника.
pub fn alarm_vol_end() {
    let _write = VOLUME_WRITE.lock().unwrap();
    let Some(a) = ALARM_VOL.lock().unwrap().take() else { return };
    match a.restore_target() {
        Some(AlarmVolumeRestore::Master { pct, level }) => {
            crate::vqe_ctl::set_volume(level);
            match amixer_set(&[&format!("{pct}%")]) {
                Ok(()) => {
                    remember_live_level(level);
                    publish_volume(level * 10);
                    log::info!("будильник: громкость колонки возвращена к {level} (Master {pct}%)");
                }
                Err(e) => log::warn!("будильник: не удалось вернуть громкость колонки к {level}: {e}"),
            }
        }
        Some(AlarmVolumeRestore::Alice(level)) => {
            queue_alice_volume(level);
            log::info!("будильник: возвращаю громкость колонки к {level} через Алису");
        }
        None => {}
    }
    if is_muted() != a.pre_muted && let Err(e) = apply_mute(a.pre_muted) {
        log::warn!("будильник: не удалось вернуть состояние звука: {e}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeAction {
    Set(i64),
    Step(i64),
    StationStep(i64),
    Channel(ChannelVolume),
    Mute(bool),
}

impl VolumeAction {
    /// Детский разговор: громкость не выше `limit`. «Громче» у предела выставляет сам предел,
    /// а если взрослый уже сделал громче, оставляет как есть.
    pub fn capped(self, limit: Option<i64>) -> Self {
        match limit {
            Some(limit) => self.capped_at(limit, speaker_volume),
            None => self,
        }
    }

    pub fn capped_with_store(self, limit: Option<i64>, store: &Store) -> Self {
        match self {
            Self::Channel(change) => Self::Channel(change.capped(limit, store)),
            other => other.capped(limit),
        }
    }

    fn capped_at(self, limit: i64, now: impl FnOnce() -> Option<i64>) -> Self {
        match self {
            Self::Set(n) => Self::Set(n.min(limit)),
            Self::Step(d) | Self::StationStep(d) if d > 0 => {
                let now = now().unwrap_or(limit);
                if now + d > limit { Self::Set(now.max(limit)) } else { self }
            }
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Music,
    Voice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelVolume {
    Step(Channel, i64),
    Set(Channel, i64),
}

impl ChannelVolume {
    /// Детский разговор: отдельный канал музыки/голоса не поднимается выше `limit * 10%`.
    pub fn capped(self, limit: Option<i64>, store: &Store) -> Self {
        let Some(limit) = limit else { return self };
        let max_pct = (limit * 10).clamp(10, 100);
        match self {
            Self::Set(channel, percent) => Self::Set(channel, percent.min(max_pct)),
            Self::Step(channel, dir) if dir > 0 => {
                let dialog = store.dialog_profile_id();
                let current = store.with(|s| match channel {
                    Channel::Music => s.music_volume,
                    Channel::Voice => s.voice_volume_target(dialog.as_deref()).1,
                });
                if current + 5 * dir > max_pct {
                    Self::Set(channel, current.max(max_pct))
                } else {
                    self
                }
            }
            other => other,
        }
    }

    /// Меняем обычный уровень, даже когда плеер приглушён на время ответа.
    pub fn apply(self, store: &Store) -> std::io::Result<i64> {
        self.apply_for(store, None)
    }

    pub fn apply_for(self, store: &Store, expected_profile: Option<&str>) -> std::io::Result<i64> {
        let mut level = 0;
        store.update::<std::io::Error>(|s| {
            let (Self::Step(channel, _) | Self::Set(channel, _)) = self;
            let change = |current: i64| match self {
                Self::Step(_, dir) => current + 5 * dir,
                Self::Set(_, percent) => percent,
            };
            level = match channel {
                Channel::Music => {
                    s.music_volume = change(s.music_volume).clamp(10, 100);
                    s.music_volume
                }
                Channel::Voice => s.change_voice_volume(store.dialog_profile_id().as_deref(), expected_profile, change)?,
            };
            Ok(())
        })?;
        Ok(level)
    }

    pub fn spoken(self, store: &Store) -> std::io::Result<i64> {
        if let Self::Step(channel, dir) = self
            && !LAST_STEP.lock().unwrap().claim(StepSource::Transcript(Some(channel)), dir, Instant::now()) {
            let dialog = store.dialog_profile_id();
            return Ok(store.with(|s| match channel {
                Channel::Music => s.music_volume,
                Channel::Voice => s.voice_volume_target(dialog.as_deref()).1,
            }));
        }
        self.apply(store)
    }

    pub fn reply(self, result: std::io::Result<i64>) -> String {
        let (Self::Step(channel, _) | Self::Set(channel, _)) = self;
        let what = match channel { Channel::Music => "музыки", Channel::Voice => "голоса" };
        match result {
            Ok(level) => format!("Громкость {what} {level}%."),
            Err(_) => format!("Не удалось изменить громкость {what}."),
        }
    }
}

pub fn parse_volume_command(text: &str) -> Option<VolumeAction> {
    let norm = crate::fastcmd::norm_text(text);
    let command = crate::fastcmd::strip_lead(&norm);
    let t = command.strip_suffix(" пожалуйста").unwrap_or(&command).trim();
    if text.trim_end().ends_with('?') {
        return None;
    }
    let request = t.strip_prefix("сделай ").unwrap_or(t);
    use Channel::{Music, Voice};
    for (target, channel) in [
        ("музыку", Music), ("музыка", Music), ("громкость музыки", Music),
        ("голос", Voice), ("себя", Voice), ("говори", Voice), ("громкость голоса", Voice),
    ] {
        let Some(word) = request.strip_prefix(target).and_then(|s| s.strip_prefix(' '))
            .or_else(|| request.strip_suffix(target)?.strip_suffix(' ')) else { continue };
        let dir = match word {
            "тише" | "потише" | "убавь" | "уменьши" => -1,
            "громче" | "погромче" | "прибавь" | "увеличь" => 1,
            _ => continue,
        };
        return Some(VolumeAction::Channel(ChannelVolume::Step(channel, dir)));
    }
    let bare = [" на колонке", " колонки", " динамика"]
        .iter()
        .find_map(|suffix| t.strip_suffix(suffix))
        .unwrap_or(t);
    // An explicit destination overrides the active Bluetooth source.
    let step = |d| if bare == t { VolumeAction::Step(d) } else { VolumeAction::StationStep(d) };
    if [
        "выключи звук",
        "выруби звук",
        "отключи звук",
        "убери звук",
        "без звука",
        "режим без звука",
        "замьют",
    ]
    .contains(&bare)
    {
        return Some(VolumeAction::Mute(true));
    }
    if ["включи звук", "верни звук", "размьют"].contains(&bare) {
        return Some(VolumeAction::Mute(false));
    }
    if [
        "громче",
        "погромче",
        "прибавь звук",
        "прибавь громкость",
        "сделай громче",
        "сделай погромче",
        "увеличь громкость",
    ]
    .contains(&bare)
    {
        return Some(step(1));
    }
    if [
        "тише",
        "потише",
        "убавь звук",
        "убавь громкость",
        "сделай тише",
        "сделай потише",
        "уменьши громкость",
    ]
    .contains(&bare)
    {
        return Some(step(-1));
    }
    let t = ["поставь ", "установи ", "выставь ", "сделай ", "измени ", "поменяй "]
        .iter()
        .find_map(|prefix| t.strip_prefix(prefix))
        .unwrap_or(t);
    for (prefix, channel) in [("громкость музыки ", Music), ("музыку на ", Music),
                              ("громкость голоса ", Voice), ("голос на ", Voice)] {
        let Some(value) = t.strip_prefix(prefix) else { continue };
        let value = value.strip_prefix("на ").or_else(|| value.strip_prefix("до ")).unwrap_or(value);
        let words: Vec<_> = value.split_whitespace().collect();
        let (level, used) = crate::timers::consume_ru_num(&words)?;
        if matches!(&words[used..], [] | ["процент" | "процента" | "процентов"]) && (10..=100).contains(&level) {
            return Some(VolumeAction::Channel(ChannelVolume::Set(channel, level)));
        }
        return None;
    }
    let t = ["увеличь ", "уменьши ", "прибавь ", "убавь "]
        .iter().find_map(|prefix| t.strip_prefix(prefix)).unwrap_or(t);
    let t = t.strip_prefix("громкость ")?;
    let t = ["на колонке ", "колонки ", "динамика "]
        .iter()
        .find_map(|prefix| t.strip_prefix(prefix))
        .unwrap_or(t);
    let t = ["на ", "до ", "уровень "]
        .iter()
        .find_map(|prefix| t.strip_prefix(prefix))
        .unwrap_or(t);
    match t {
        "максимум" | "полную" => return Some(VolumeAction::Set(10)),
        "минимум" => return Some(VolumeAction::Set(1)),
        _ => {}
    }
    let (value, units) = t.split_once(' ').unwrap_or((t, ""));
    let percent = match units {
        "процент" | "процента" | "процентов" => true,
        "" => text.contains('%'),
        _ => return None,
    };
    const LEVEL_WORDS: [&str; 11] = ["ноль", "один", "два", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять", "десять"];
    let n = value.parse::<i64>().ok()
        .or_else(|| LEVEL_WORDS.iter().position(|word| *word == value).map(|i| i as i64))?;
    let level = if percent || n > 10 { (n as f64 / 10.0).round() as i64 } else { n };
    Some(VolumeAction::Set(level.clamp(0, 10)))
}

/// Поставить уровень Алисы lvl (0..10). Сразу возвращается: шагает фоновый поток, а частые нажатия
/// в панели просто меняют цель. Шаги — «громче»/«тише»: их Алиса выполняет на колонке сама, без облака
/// и без ответа голосом. Шаг засчитываем по свежей строке журнала или по сдвигу Master.
pub fn set_alice_volume(lvl: i64) -> Result<(), String> {
    note_user_volume_change();
    set_volume_internal(lvl, false)?;
    volume_changed(lvl.clamp(0, 10) * 10);
    Ok(())
}

fn set_volume_internal(lvl: i64, refuse_temporary: bool) -> Result<(), String> {
    let clamped = lvl.clamp(0, 10);
    let _write = VOLUME_WRITE.lock().unwrap();
    if refuse_temporary && (is_alarm_vol_active() || is_announce_vol_active()) {
        return Err("громкость сейчас у будильника или объявления".into());
    }
    apply_volume_level(clamped)?;
    drop(_write);
    if refuse_temporary { plugin::notify(clamped * 10); }
    Ok(())
}

fn mini1_direct_active() -> bool {
    crate::mini1::has_master() && MINI1_ALICE_DIRECT.load(Ordering::Acquire)
}

fn should_fallback_mini1_direct(has_mini1_master: bool, log_changed: bool, master_changed: bool) -> bool {
    has_mini1_master && !log_changed && !master_changed
}

fn mini1_direct_fallback(lvl: i64) -> Result<i64, String> {
    set_direct_volume(lvl)?;
    if !MINI1_ALICE_DIRECT.swap(true, Ordering::AcqRel) {
        log::info!("громкость: Алиса на Мини 1 не отреагировала на IPC, переключаюсь на прямое управление ALSA Master (mini1-pcm)");
    }
    Ok(lvl)
}

/// Поставить уровень громкости и дождаться подтверждения (для голосового инструмента set_speaker_volume).
pub fn set_volume_verified(lvl: i64) -> Result<i64, String> {
    note_user_volume_change();
    let clamped = lvl.clamp(0, 10);
    if is_alarm_vol_active() || !is_alice_available() || mini1_direct_active() {
        let _write = VOLUME_WRITE.lock().unwrap();
        if let Some(res) = set_alarm_volume(clamped) {
            res?;
        } else {
            set_direct_volume(clamped)?;
        }
        drop(_write);
        volume_changed(clamped * 10);
        return Ok(clamped);
    }
    let rx = request_alice_volume(clamped, false)?;
    let applied = rx
        .recv_timeout(Duration::from_secs(7))
        .map_err(|_| "Алиса не подтвердила смену громкости".to_string())??;
    volume_changed(applied * 10);
    Ok(applied)
}

fn request_alice_volume(level: i64, refuse_busy: bool) -> Result<std::sync::mpsc::Receiver<Result<i64, String>>, String> {
    let mut v = VOL.lock().unwrap();
    if refuse_busy && v.busy { return Err("Громкость занята".into()); }
    let (tx, rx) = std::sync::mpsc::channel();
    v.waiters.push(tx);
    v.set = Some(level);
    v.set_at = Some(Instant::now());
    let start = !v.busy;
    v.busy = true;
    drop(v);
    crate::vqe_ctl::set_volume(level);
    if start { std::thread::spawn(worker); }
    Ok(rx)
}

fn apply_volume_level(lvl: i64) -> Result<(), String> {
    if let Some(result) = set_alarm_volume(lvl) {
        return result;
    }
    if is_alice_available() && !mini1_direct_active() {
        queue_alice_volume(lvl);
        return Ok(());
    }
    set_direct_volume(lvl)
}

fn queue_alice_volume(lvl: i64) {
    crate::vqe_ctl::set_volume(lvl);
    let start = {
        let mut v = VOL.lock().unwrap();
        v.set = Some(lvl);
        v.set_at = Some(Instant::now());
        publish_volume(lvl * 10);
        let start = !v.busy;
        v.busy = true;
        start
    };
    if start {
        std::thread::spawn(worker);
    }
}

fn finish() -> i64 {
    let pct = master_percent();
    let (_, stamp) = alice_volume_log();
    let mut v = VOL.lock().unwrap();
    v.busy = false;
    v.set_at = Some(Instant::now());
    let level = v.set.unwrap_or(0);
    v.know(level as f64);
    if !stamp.is_empty() {
        v.last_stamp = stamp.clone();
    }
    v.own = Some(OwnLevel { level, pct, stamp });
    publish_volume(level * 10);
    for tx in v.waiters.drain(..) {
        let _ = tx.send(Ok(level));
    }
    level
}

fn finish_with(result: Result<i64, String>) {
    match result {
        Ok(_) => {
            finish();
        }
        Err(err) => {
            let mut v = VOL.lock().unwrap();
            v.busy = false;
            v.set_at = Some(Instant::now());
            for tx in v.waiters.drain(..) {
                let _ = tx.send(Err(err.clone()));
            }
        }
    }
}

fn worker() {
    let Some(mut cur) = current_volume() else {
        let lvl = VOL.lock().unwrap().set.unwrap_or(0);
        let res = match alice::text(&format!("громкость {lvl}"), true) {
            Ok(()) => Ok(lvl),
            Err(e) if crate::mini1::has_master() => mini1_direct_fallback(lvl),
            Err(e) => Err(e),
        };
        finish_with(res);
        return;
    };
    for _ in 0..30 {
        let lvl = VOL.lock().unwrap().set.unwrap_or(0);
        if cur.round() as i64 == lvl {
            finish();
            return;
        }
        let (dir, word) = if cur > lvl as f64 { (-1.0, "тише") } else { (1.0, "громче") };
        let (_, stamp0) = alice_volume_log();
        let pct0 = master_percent();
        if let Err(e) = alice::text(word, true) {
            log::info!("громкость: {e}");
            if crate::mini1::has_master() {
                finish_with(mini1_direct_fallback(lvl));
            } else {
                finish_with(Err(e));
            }
            return;
        }
        let mut changed = false;
        // до 2 с: журнал — каждые 50 мс, Master — раз в 250 мс, если журнал молчит
        for j in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            if let (Some(v), stamp) = alice_volume_log()
                && stamp != stamp0
            {
                cur = v;
                changed = true;
            } else if j % 5 == 4
                && let (Some(p), Some(p0)) = (master_percent(), pct0)
                && p != p0
            {
                cur = (cur.round() + dir).clamp(0.0, 10.0);
                changed = true;
            }
            if changed {
                break;
            }
        }
        if !changed {
            let lvl = VOL.lock().unwrap().set.unwrap_or(0);
            log::info!("громкость: шаг «{word}» не сработал — прошу у Алисы «громкость {lvl}»");
            let (_, fb_stamp0) = alice_volume_log();
            let fb_pct0 = master_percent();
            if let Err(e) = alice::text(&format!("громкость {lvl}"), true) {
                log::info!("громкость: {e}");
                if crate::mini1::has_master() {
                    finish_with(mini1_direct_fallback(lvl));
                } else {
                    finish_with(Err(e));
                }
                return;
            }
            if crate::mini1::has_master() {
                let target_pct = direct_master_pct(lvl);
                let (mut log_changed, mut master_changed) = (false, fb_pct0 == Some(target_pct));
                for _ in 0..15 {
                    std::thread::sleep(Duration::from_millis(100));
                    if alice_volume_log().1 != fb_stamp0 {
                        log_changed = true;
                        break;
                    }
                    if let (Some(p), Some(p0)) = (master_percent(), fb_pct0)
                        && p != p0
                    {
                        master_changed = true;
                        break;
                    }
                }
                if should_fallback_mini1_direct(true, log_changed, master_changed) {
                    finish_with(mini1_direct_fallback(lvl));
                    return;
                }
            }
            finish();
            return;
        }
        if let Some(p) = master_percent() {
            let (_, stamp) = alice_volume_log();
            let mut v = VOL.lock().unwrap();
            v.by_pct.insert(p, cur);
            v.know(cur);
            if !stamp.is_empty() {
                v.last_stamp = stamp;
            }
        }
    }
    finish();
}

// Голос Джарвиса идёт через тот же регулятор Master, что и Алиса, но сам ещё усилен, чтобы его было слышно
// на тихой колонке. Выше уровня 3 каждый уровень колонки снимает 2 дБ усиления: на 10 — примерно как Алиса.
const TRIM_FROM: f64 = 3.0;
const TRIM_STEP: f64 = 2.0;

/// Множитель громкости голоса при громкости колонки level (0..10).
pub fn voice_trim(level: f64) -> f64 {
    let cut = (level - TRIM_FROM).max(0.0) * TRIM_STEP;
    10f64.powf(-cut / 20.0)
}

/// На сколько децибел голос Джарвиса на громкости `level` слышнее, чем на громкости `than`.
pub fn voice_louder_db(level: f64, than: f64) -> f64 {
    let db = |level: f64| {
        let level = level.clamp(0.0, 10.0);
        let low = (level as usize).min(9);
        MIDI_DB[low] + (MIDI_DB[low + 1] - MIDI_DB[low]) * (level - low as f64) + 20.0 * voice_trim(level).log10()
    };
    db(level) - db(than)
}

/// Громкость колонки 0..10 для поправки голоса: читается в фоне не чаще раза в 3 с — звук не ждёт amixer.
pub fn speaker_level() -> f64 {
    if let Some(level) = alarm_active_level() {
        return level;
    }
    if let Some(level) = announce_active_level() {
        return level;
    }
    if let Some(level) = ducked_level() {
        return level;
    }
    if let Some(v) = live_volume() {
        return v;
    }
    let mut v = VOL.lock().unwrap();
    if let Some(set) = v.set
        && recent(v.set_at, Duration::from_secs(4))
    {
        return set as f64;
    }
    if !recent(v.pct_at, Duration::from_secs(3)) && !v.pct_busy {
        v.pct_busy = true;
        std::thread::spawn(|| {
            let p = master_percent();
            let mut v = VOL.lock().unwrap();
            if let Some(p) = p {
                v.pct = Some(p as f64 / 10.0);
            }
            v.pct_at = Some(Instant::now());
            v.pct_busy = false;
        });
    }
    v.pct.unwrap_or(TRIM_FROM) // ещё не знаем — без поправки
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct NightVolume {
    restore: Option<i64>,
    dismissed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NightVolumeAction {
    None,
    Cap { from: i64, to: i64 },
    Restore { to: i64 },
}

impl NightVolume {
    /// Пользователь сам изменил громкость: цель возврата больше не нужна,
    /// до конца ночного окна ограничение и возврат не применяются.
    fn dismiss(&mut self) -> bool {
        let changed = self.restore.take().is_some() | !self.dismissed;
        self.dismissed = true;
        changed
    }

    fn action(&self, night: bool, cap: i64, current: Option<i64>, alarm: bool) -> NightVolumeAction {
        if alarm {
            return NightVolumeAction::None;
        }
        if night {
            if self.dismissed {
                return NightVolumeAction::None;
            }
            let Some(current) = current else { return NightVolumeAction::None };
            if current <= cap {
                return NightVolumeAction::None;
            }
            return NightVolumeAction::Cap { from: current, to: cap };
        }
        match self.restore {
            Some(to) => NightVolumeAction::Restore { to },
            None => NightVolumeAction::None,
        }
    }

    fn sync(
        &mut self,
        night: bool,
        cap: i64,
        alarm: bool,
        current: impl Fn() -> Option<i64>,
        apply: impl FnOnce(i64) -> Result<(), String>,
    ) -> NightVolumeAction {
        if !night {
            self.dismissed = false;
        }
        let current = if night && !alarm && !self.dismissed { current() } else { None };
        let action = self.action(night, cap, current, alarm);
        match action {
            NightVolumeAction::None => {}
            NightVolumeAction::Cap { from, to } => {
                let remember = self.restore.is_none();
                match apply(to) {
                    Ok(()) => {
                        if remember {
                            self.restore = Some(from);
                        }
                        log::info!("ночной режим: громкость колонки {from} → {to}");
                    }
                    Err(e) => log::warn!(
                        "ночной режим: не удалось ограничить громкость колонки до {to}: {e}"
                    ),
                }
            }
            NightVolumeAction::Restore { to } => match apply(to) {
                Ok(()) => {
                    self.restore = None;
                    log::info!("ночной режим: громкость колонки возвращена к {to}");
                }
                Err(e) => log::warn!(
                    "ночной режим: не удалось вернуть громкость колонки к {to}: {e}"
                ),
            },
        }
        action
    }
}

/// Перезагрузка посреди ночи не должна оставить колонку тихой на весь день.
fn save_night_level(state: &NightVolume) {
    if let Some(dir) = LEVELS.get() {
        write_level(dir, NIGHT_LEVEL, state.restore.map(|v| v as f64));
    }
}

static NIGHT_VOLUME: Mutex<NightVolume> = Mutex::new(NightVolume { restore: None, dismissed: false });

/// Активен ли сейчас ночной режим; задаётся в `watch_night`.
static NIGHT_ACTIVE: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

/// Явное изменение громкости пользователем на самой колонке. Ночью отменяет
/// ночной режим по громкости до конца окна; служебные записи его не вызывают.
/// Должен вызываться до захвата `VOLUME_WRITE`.
pub fn note_user_volume_change() {
    cancel_announce_vol_restore(false);
    if is_alarm_vol_active() {
        return;
    }
    let Some(night) = NIGHT_ACTIVE.get() else { return };
    if !night() {
        return;
    }
    let changed = {
        let mut state = NIGHT_VOLUME.lock().unwrap();
        let changed = state.dismiss();
        save_night_level(&state);
        changed
    };
    if changed {
        log::info!("ночной режим: громкость изменена пользователем — ограничение и возврат до конца ночи отключены");
    }
}

fn night_volume_ready(
    clock_set: bool,
    boot_restore_pending: bool,
    alice_expected: bool,
    alice_available: bool,
    uptime_secs: Option<f64>,
) -> bool {
    if !clock_set || boot_restore_pending {
        return false;
    }
    if alice_expected && !alice_available && uptime_secs.is_some_and(|u| u < BOOT_ALICE_WAIT_SECS) {
        return false;
    }
    true
}

fn night_cap_checked(store: &Store) -> bool {
    // Ядро могли перезапустить и без перезагрузки колонки: Алиса ещё не поднялась, а запись ушла бы в Master.
    if alice_booting(WAITING_ALICE.get().map(Instant::elapsed), is_alice_available) {
        return false;
    }
    let (night, cap, alice_expected) = store.with(|s| (s.is_night(), s.night.speaker, !s.standalone_no_alice));
    if !night_volume_ready(
        crate::clock_sync::is_set(),
        BOOT_RESTORE_PENDING.load(Ordering::Acquire),
        alice_expected,
        is_alice_available(),
        boot_uptime_secs(),
    ) {
        return false;
    }
    let mut state = NIGHT_VOLUME.lock().unwrap();
    let _ = state.sync(
        night,
        cap,
        is_alarm_vol_active() || is_announce_vol_active(),
        || speaker_volume(),
        |lvl| set_volume_internal(lvl, true),
    );
    save_night_level(&state);
    true
}

/// Ночью громкость колонки (Алиса, музыка) не выше заданной; после ночи — возврат
/// запомненного до первого ограничения уровня. Cap и возврат локальные, без синхронизации.
pub fn night_cap(store: &Store) {
    let _ = night_cap_checked(store);
}

/// Следить за ночью раз в минуту; на переходе день↔ночь перенастроить кольцо.
/// Синхронизация громкости идёт и днём: так возвращается запомненный уровень.
pub fn watch_night(store: Store, leds: std::sync::Arc<Leds>) {
    let night_store = store.clone();
    let _ = NIGHT_ACTIVE.set(Box::new(move || night_store.is_night()));
    tokio::spawn(async move {
        let mut was = false;
        let mut lamp = LampWatch::default();
        loop {
            let night = store.is_night();
            if night != was {
                was = night;
                leds.configure(&store.led_for());
                if night {
                    let (from, to) = store.with(|s| (s.night.from.clone(), s.night.to.clone()));
                    log::info!("ночной режим: начался ({from}–{to})");
                }
            }
            let now = store.now();
            let (wanted, inside) = store.with(|s| (crate::led_scene::Lamp::parse(&s.lamp_schedule.lamp), s.lamp_schedule.inside(&now)));
            // Лампы из расписания на этой колонке может не быть (настройки с другой модели): берём свою.
            let wanted = wanted.filter(|lamp| leds.lamps().contains(lamp)).or_else(|| leds.lamps().first().copied());
            // Сразу после включения часы без сети стоят на прошлом времени.
            if let Some(wanted) = wanted && uptime_s() > 300.0 {
                lamp.step(inside, wanted, leds.lamp(), |lamp| leds.set_lamp(lamp));
            }
            let s = store.clone();
            let ready = tokio::task::spawn_blocking(move || night_cap_checked(&s)).await.unwrap_or(true);
            tokio::time::sleep(if ready { Duration::from_secs(60) } else { Duration::from_secs(10) }).await;
        }
    });
}

fn uptime_s() -> f64 {
    std::fs::read_to_string("/proc/uptime").ok()
        .and_then(|raw| raw.split_whitespace().next()?.parse().ok()).unwrap_or(f64::MAX)
}

use crate::led_scene::Lamp;

/// Ночник по расписанию. Действует только на границах окна: лампу, которую человек погасил или
/// сменил посреди ночи, до утра не трогает. После перезапуска внутри окна включает снова.
#[derive(Default)]
struct LampWatch {
    /// Где были в прошлый раз; None — только запустились или расписание выключено.
    inside: Option<bool>,
    /// Лампа, которую зажгло расписание.
    lit: Option<Lamp>,
}

impl LampWatch {
    /// `set` вернёт false, если такой лампы на колонке нет: попробуем через минуту.
    fn step(&mut self, inside: Option<bool>, wanted: Lamp, current: Option<Lamp>, mut set: impl FnMut(Option<Lamp>) -> bool) {
        let ours = self.lit.is_some() && current == self.lit;
        let done = match (self.inside == Some(true), inside) {
            // Уже горит та же лампа — утром гасим и её, другую не трогаем.
            (false, Some(true)) => {
                self.lit = (current.is_none() || current == Some(wanted)).then_some(wanted);
                current.is_some() || set(Some(wanted))
            }
            // В расписании выбрали другую лампу.
            (true, Some(true)) if ours && current != Some(wanted) => {
                self.lit = Some(wanted);
                set(Some(wanted))
            }
            // Утром гасим только свою лампу: другую включили руками.
            (true, Some(false)) => !ours || set(None),
            _ => true,
        };
        if done { self.inside = inside; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_volume_never_goes_above_the_limit() {
        use VolumeAction::{Mute, Set, StationStep, Step};
        assert_eq!(Set(9).capped_at(5, || Some(3)), Set(5));
        assert_eq!(Set(4).capped_at(5, || Some(3)), Set(4));
        assert_eq!(Step(1).capped_at(5, || Some(3)), Step(1));
        assert_eq!(Step(3).capped_at(5, || Some(3)), Set(5));
        assert_eq!(StationStep(1).capped_at(5, || Some(5)), Set(5));
        assert_eq!(Step(1).capped_at(5, || Some(8)), Set(8), "«громче» не должно делать тише");
        // Громкость не узнать — шаг вверх всё равно не выше предела.
        assert_eq!(Step(1).capped_at(5, || None), Set(5));
        // Тише и выключение звука не трогаем.
        assert_eq!(Step(-2).capped_at(5, || Some(9)), Step(-2));
        assert_eq!(Mute(false).capped_at(5, || Some(9)), Mute(false));
        assert_eq!(Set(9).capped(None), Set(9));
    }

    #[test]
    fn lamp_schedule_acts_only_at_the_edges() {
        use Lamp::{Lava, Night};
        // Прогоняем минуту за минутой: что горело, что хочет расписание, что стало.
        fn run(watch: &mut LampWatch, inside: Option<bool>, wanted: Lamp, current: Option<Lamp>) -> Option<Lamp> {
            let mut now = current;
            watch.step(inside, wanted, current, |lamp| { now = lamp; true });
            now
        }
        let mut w = LampWatch::default();
        assert_eq!(run(&mut w, Some(false), Night, Some(Night)), Some(Night), "днём лампу включили руками");
        assert_eq!(run(&mut w, Some(true), Night, None), Some(Night), "вечер");
        assert_eq!(run(&mut w, Some(true), Night, None), None, "погасили руками — до утра не трогаем");
        assert_eq!(run(&mut w, Some(true), Night, Some(Lava)), Some(Lava));
        assert_eq!(run(&mut w, Some(false), Night, Some(Lava)), Some(Lava), "чужую лампу утром не гасим");
        assert_eq!(run(&mut w, Some(true), Night, None), Some(Night));
        assert_eq!(run(&mut w, Some(true), Lava, Some(Night)), Some(Lava), "в расписании выбрали другую");
        assert_eq!(run(&mut w, Some(false), Lava, Some(Lava)), None, "утро");
        assert_eq!(run(&mut w, Some(true), Night, Some(Night)), Some(Night), "ночник уже горит");
        assert_eq!(run(&mut w, Some(false), Night, Some(Night)), None, "утром гаснет и он");
        // Вечером уже горела другая лампа: не подменяем и утром не гасим.
        assert_eq!(run(&mut w, Some(true), Night, Some(Lava)), Some(Lava));
        assert_eq!(run(&mut w, Some(false), Night, Some(Lava)), Some(Lava));
        // Лампу показать пока нельзя — пробуем снова; расписание выключили — ничего не трогаем.
        w.step(Some(true), Night, None, |_| false);
        assert_eq!(run(&mut w, Some(true), Night, None), Some(Night));
        assert_eq!(run(&mut w, None, Night, Some(Night)), Some(Night));
        assert_eq!(run(&mut w, Some(false), Night, Some(Night)), Some(Night));
    }

    #[test]
    fn music_rises_smoothly_after_a_dialogue() {
        let at = |ms| rising_pct(48, 72, Duration::from_millis(ms));
        assert_eq!((at(0), at(700), at(1400), at(5000)), (48, 60, 72, 72));
        // Миди: 60 дБ на 100% шкалы. Ни один шаг не громче полутора децибел.
        for ms in (0..1400).step_by(80) {
            assert!(((at(ms + 80) - at(ms)) as f64) * 0.6 <= 1.5, "{ms} мс");
        }
    }

    #[test]
    fn volume_event_once_per_value_and_last_value_after_a_turn() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut ev = VolumeEvents { sent: None, at: None, pending: None, waiting: false };
        assert_eq!(ev.change(50, t0), VolumeStep::Send(50));
        assert_eq!(ev.change(50, ms(2000)), VolumeStep::Skip);
        // Поворот колёсика: первое сразу, дальше одно ожидание, итог — последнее значение.
        assert_eq!(ev.change(55, ms(3000)), VolumeStep::Send(55));
        assert_eq!(ev.change(60, ms(3100)), VolumeStep::Wait(Duration::from_millis(900)));
        assert_eq!(ev.change(70, ms(3200)), VolumeStep::Skip);
        assert_eq!(ev.change(100, ms(3300)), VolumeStep::Skip);
        assert_eq!(ev.flush(ms(4000)), Some(100));
        assert_eq!(ev.change(100, ms(6000)), VolumeStep::Skip);
        // Вернули как было за время ожидания — события нет.
        assert_eq!(ev.change(90, ms(6100)), VolumeStep::Send(90));
        assert!(matches!(ev.change(80, ms(6200)), VolumeStep::Wait(_)));
        assert_eq!(ev.change(90, ms(6300)), VolumeStep::Skip);
        assert_eq!(ev.flush(ms(7100)), None);
        assert_eq!(ev.change(80, ms(7200)), VolumeStep::Send(80));
    }

    // /etc/asound.conf Станции Миди
    const MIDI_ASOUND: &str = r#"
pcm.mixer {
  type dmix
  ipc_key 1024
  slave {
    pcm "hw:0,0"
    channels 4
    rate 96000

    buffer_size 15360
    period_size 1920
  }
}

pcm.speakers {
  type softvol
  min_dB -60.0

  slave.pcm {
    type plug
    slave.pcm "mixer"

    rate_converter "speexrate_medium"
    route_policy duplicate
  }

  control {
    name "Master Playback Volume"
  }
}

pcm.!default {
  type asym

  playback.pcm "speakers"
  capture.pcm "loopback"
}
"#;

    // /etc/asound.conf Станции Лайт (прошивка 0.369)
    const LITE_ASOUND: &str = r#"pcm.!default {
  type asym
  playback.pcm "soft_volume"
  capture.pcm "multi_capture"
}

pcm.soft_volume {
  type softvol
  slave.pcm "dmix_spk_plug"

  control {
    name "Master Playback Volume"
  }
}

pcm.multi_capture {
  type multi
  slaves {
    mics     { pcm "hw:0,1"; channels 8 }
    loopback { pcm "hw:0,0"; channels 2 }
  }
}

pcm.dmix_spk_plug {
  type plug
  slave.pcm "dmix_spk"
}

pcm.dmix_spk {
  type dmix
  ipc_key 1024
  slave {
    pcm "hw:0,0"
    channels 2
  }
}
"#;

    #[test]
    fn finds_pcm_behind_master_softvol() {
        assert_eq!(softvol_slave(LITE_ASOUND).as_deref(), Some("dmix_spk_plug"));
        assert_eq!(softvol_slave(""), None);
        // default без softvol: обходить нечего
        let plain = "pcm.!default {\n  type asym\n  playback.pcm \"dmix_spk\"\n}\npcm.dmix_spk {\n  type dmix\n}\n";
        assert_eq!(softvol_slave(plain), None);
        // slave, которого нет в конфиге, не используем
        let broken = LITE_ASOUND.replace("pcm.dmix_spk_plug {", "pcm.other {");
        assert_eq!(softvol_slave(&broken), None);
    }

    #[test]
    fn parses_master_percent_and_db() {
        let out = "Simple mixer control 'Master',0\n  Front Left: Playback 140 [55%] [-23.00dB]\n";
        assert_eq!(parse_master(out), Some((55, Some(-23.0))));
        assert_eq!(parse_master("  Mono: Playback 64 [25%]\n"), Some((25, None)));
        assert_eq!(parse_master("nothing"), None);
    }

    #[test]
    fn lowering_a_loud_source_does_not_raise_a_quiet_station() {
        assert_eq!(phone_target(15, 100, 90), 5);
        assert_eq!(phone_target(70, 40, 0), 0);
        assert_eq!(phone_target(15, 90, 100), 25);
        assert_eq!(phone_target(45, 45, 70), 70);
        for station in (0..=100).step_by(5) {
            for from in 0..=100 {
                for to in 0..=100 {
                    let requested = phone_target(station, from, to);
                    for whole in [false, true] {
                        let result = checked_player_volume(requested, station, Some(station), whole, false, Ok)
                            .unwrap().unwrap();
                        assert!((0..=100).contains(&result));
                        assert!(from < to || result <= station);
                        assert!(from > to || result >= station);
                    }
                }
            }
        }
    }

    #[test]
    fn a2dp_gain_tracks_master_without_amplifying() {
        assert_eq!(bt_gain(0, Some(0.0)), 0);
        assert_eq!(bt_gain(100, None), 32768);
        assert_eq!(bt_gain(100, Some(6.0)), 32768);
        assert_eq!(bt_gain(80, Some(-20.0)), 3277);
        assert_eq!(bt_gain(55, Some(f64::NAN)), bt_gain(55, None));
        for pct in 1..=100 {
            assert!(bt_gain(pct, None) > bt_gain(pct - 1, None));
        }
    }

    #[test]
    fn softvol_scale_roundtrips() {
        assert_eq!(softvol_pct(0.0), 100);
        assert_eq!(softvol_pct(-51.0), 0);
        assert!((softvol_db(55) + 22.95).abs() < 0.01);
        // приглушение на 14 дБ с уровня 5 (55%)
        assert_eq!(ducked_pct(55, softvol_db(55), SOFTVOL_MIN_DB, DEFAULT_DUCK_DB), 28);
        // Миди: шкала от −60 дБ, при 72% регулятор показывает −17.68 дБ, при 48% около −31.7
        assert_eq!(ducked_pct(72, -17.68, -60.0, DEFAULT_DUCK_DB), 48);
        assert_eq!(ducked_pct(10, -54.0, -60.0, 30.0), 1);
        assert_eq!(ducked_pct(1, -60.0, -60.0, 14.0), 1);
        assert_eq!(softvol_min_db(""), SOFTVOL_MIN_DB);
        assert_eq!(softvol_min_db(MIDI_ASOUND), -60.0);
        assert_eq!(softvol_min_db(LITE_ASOUND), SOFTVOL_MIN_DB);
        assert_eq!(softvol_slave(MIDI_ASOUND).as_deref(), Some("plug:mixer"));
    }

    #[test]
    fn stale_duck_marker_restores_only_untouched_master() {
        assert_eq!(stale_duck_restore("55 28", 28), Some(55));
        assert_eq!(stale_duck_restore("55 28", 29), Some(55));
        // громкость успели поменять руками — не трогаем
        assert_eq!(stale_duck_restore("55 28", 40), None);
        assert_eq!(stale_duck_restore("55 28", 55), None);
        assert_eq!(stale_duck_restore("мусор", 28), None);
        assert_eq!(stale_duck_restore("", 28), None);
    }

    #[test]
    fn panel_ignores_late_reads_even_after_a_round_trip() {
        let start = Instant::now();
        let mut state = PanelVolume::default();
        assert!(state.event(40, start, None));
        assert!(state.event(55, start + Duration::from_millis(5), None));
        assert!(state.event(40, start + Duration::from_millis(7), None));
        assert!(!state.measure(start + Duration::from_millis(3), Some(55), Some(50), None));
        assert_eq!(state.pct, Some(40));
        assert_eq!(state.master, None);
    }

    #[test]
    fn panel_deduplicates_both_logs_across_volume_sources() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let stamp = "2026-11-17 03:14:57.123".parse().unwrap();
        let mut state = PanelVolume::default();
        assert!(state.measure(at(0), Some(25), Some(20), None));
        assert!(!state.measure(at(1), Some(25), Some(20), Some((stamp, 55))));
        assert!(state.event(55, at(2), Some(stamp)));
        assert!(state.event(70, at(3), None));
        assert!(!state.measure(at(53), Some(75), Some(70), Some((stamp, 55))));
        assert!(!state.event(55, at(55), Some(stamp)));
        assert_eq!(state.pct, Some(70));
        assert!(state.measure(at(120), Some(45), Some(40), Some((stamp, 55))));
        assert_eq!(state.pct, Some(40));
        assert!(state.event(45, at(125), Some(stamp)));
    }

    #[test]
    fn panel_uses_new_evidence_instead_of_cache_expiry() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let older = "2026-11-17 03:14:57.123".parse().unwrap();
        let newer = "2026-11-17 03:14:57.321".parse().unwrap();
        let mut state = PanelVolume::default();
        assert!(state.event(20, at(0), None));
        assert!(state.event(55, at(1), Some(newer)));
        assert!(!state.event(20, at(2), Some(older)));
        assert!(!state.measure(at(50), Some(60), Some(20), Some((newer, 55))));
        assert!(!state.measure(at(3200), Some(60), Some(20), Some((older, 20))));
        assert_eq!(state.pct, Some(55));
        assert!(state.measure(at(3350), Some(45), Some(40), Some((newer, 55))));
        assert!(state.event(70, at(3400), None));
        assert!(!state.measure(at(3500), Some(75), Some(55), Some((newer, 55))));
        assert!(!state.measure(at(20000), Some(75), Some(55), Some((newer, 55))));
        assert_eq!(state.pct, Some(70));
        assert!(state.measure(at(21000), Some(0), Some(0), None));
        assert_eq!(state.pct, Some(0));
    }

    #[test]
    fn volume_line() {
        let log = "x\n[2026-11-17 03:14:57.123] glagol: Changed volume to 0.55 by user\n[2026-11-17 03:15:00] other\n";
        let (v, stamp) = parse_volume_line(log);
        assert_eq!(v, Some(5.5));
        assert_eq!(stamp, "2026-11-17 03:14:57.123");
        assert_eq!(parse_volume_line("Changed volume to 1.7\n").0, None);
        assert!((voice_trim(3.0) - 1.0).abs() < 1e-9 && voice_trim(10.0) < 0.2);
    }

    #[test]
    fn volume_step_has_one_owner_in_either_order() {
        use StepSource::{Spot, Transcript};
        let now = Instant::now();
        for target in [None, Some(Channel::Music), Some(Channel::Voice)] {
            for (first, second) in [(Spot, Transcript(target)), (Transcript(target), Spot)] {
                let mut guard = StepGuard::default();
                assert!(guard.claim(first, -1, now));
                assert!(!guard.claim(second, -1, now + Duration::from_secs(1)));
                assert!(guard.claim(second, -1, now + Duration::from_secs(3)));
                assert!(guard.claim(second, 1, now + Duration::from_secs(3)));
            }
        }
    }

    #[test]
    fn direct_volume_table_and_voice_parser() {
        assert_eq!(direct_master_pct(0), 0);
        assert_eq!(direct_master_pct(10), 100);
        assert_eq!(master_level_from_pct(55), 5.0);
        assert_eq!(parse_volume_command("сделай погромче"), Some(VolumeAction::Step(1)));
        assert_eq!(parse_volume_command("тише"), Some(VolumeAction::Step(-1)));
        use super::{Channel::{Music, Voice}, ChannelVolume::{Set, Step}, VolumeAction::Channel};
        assert_eq!(parse_volume_command("говори потише"), Some(Channel(Step(Voice, -1))));
        assert_eq!(parse_volume_command("сделай себя громче"), Some(Channel(Step(Voice, 1))));
        assert_eq!(parse_volume_command("громкость голоса 30%"), Some(Channel(Set(Voice, 30))));
        assert_eq!(parse_volume_command("громкость голоса тридцать пять процентов"), Some(Channel(Set(Voice, 35))));
        assert_eq!(parse_volume_command("сделай музыку потише"), Some(Channel(Step(Music, -1))));
        assert_eq!(parse_volume_command("громче музыку"), Some(Channel(Step(Music, 1))));
        assert_eq!(parse_volume_command("громкость музыки двадцать пять процентов"), Some(Channel(Set(Music, 25))));
        assert_eq!(parse_volume_command("поставь громкость музыки на 35%"), Some(Channel(Set(Music, 35))));
        for text in ["громкость музыки?", "музыку тише?", "включи песню тише", "громкость музыки 200%",
                     "прибавь громкость музыки на 20 процентов", "музыка в спальне тише"] {
            assert_eq!(parse_volume_command(text), None, "{text}");
        }
        assert_eq!(parse_volume_command("Джарвис, громче на колонке"), Some(VolumeAction::StationStep(1)));
        assert_eq!(parse_volume_command("убавь громкость колонки"), Some(VolumeAction::StationStep(-1)));
        assert_eq!(parse_volume_command("тише на колонке, пожалуйста"), Some(VolumeAction::StationStep(-1)));
        assert_eq!(parse_volume_command("громкость на 7"), Some(VolumeAction::Set(7)));
        assert_eq!(parse_volume_command("громкость пять"), Some(VolumeAction::Set(5)));
        assert_eq!(parse_volume_command("поставь громкость на пять процентов"), Some(VolumeAction::Set(1)));
        assert_eq!(parse_volume_command("громкость 50%"), Some(VolumeAction::Set(5)));
        assert_eq!(parse_volume_command("Джарвис, громкость 5"), Some(VolumeAction::Set(5)));
        assert_eq!(parse_volume_command("выставь громкость колонки на пять, пожалуйста"), Some(VolumeAction::Set(5)));
        assert_eq!(parse_volume_command("поставь громкость телевизора 5"), None);
        assert_eq!(parse_volume_command("выключи звук на телевизоре"), None);
        assert_eq!(parse_volume_command("выключи звук"), Some(VolumeAction::Mute(true)));
        assert_eq!(parse_volume_command("включи звук"), Some(VolumeAction::Mute(false)));
        assert_eq!(parse_volume_command("почему громкость такая?"), None);
    }

    #[test]
    fn gentle_alarm_starts_at_one_and_never_overshoots() {
        for target in 1..=10u8 {
            let at = |s| alarm_ramp_level(s, crate::timers::GENTLE_RAMP_S, target);
            assert_eq!(at(0.0), 1.0);
            assert_eq!(at(30.0), (1.0 + f64::from(target)) / 2.0);
            assert_eq!(at(60.0), f64::from(target));
            assert_eq!(at(200.0), f64::from(target));
            for i in 1..=300 {
                let step = at(i as f64 / 5.) - at((i - 1) as f64 / 5.);
                assert!((0.0..=0.031).contains(&step));
            }
        }
        let preset = crate::timers::DEFAULT_ALARM_FADE_IN_S;
        let volume = crate::timers::DEFAULT_ALARM_VOLUME;
        assert_eq!(alarm_ramp_master_pct(0., preset, volume), direct_master_pct(1));
        assert_eq!(alarm_ramp_level(60., preset, volume), 7.);
    }

    #[test]
    fn alarm_ramp_maps_zero_to_target_master_pct() {
        assert_eq!(direct_master_pct_f(0.0), 0);
        assert_eq!(direct_master_pct_f(5.0), 55);
        assert_eq!(direct_master_pct_f(7.0), 75);
        assert_eq!(direct_master_pct_f(10.0), 100);
        assert_eq!(direct_master_pct_f(0.5), 8);

        assert!((alarm_ramp_level(0.0, 0, 10) - 10.0).abs() < 1e-9);
        assert!((alarm_ramp_level(0.0, 0, 7) - 7.0).abs() < 1e-9);
        assert!((alarm_ramp_level(0.0, 30, 10) - 0.0).abs() < 1e-9);
        assert!((alarm_ramp_level(15.0, 30, 10) - 5.0).abs() < 1e-9);
        assert!((alarm_ramp_level(30.0, 30, 10) - 10.0).abs() < 1e-9);
        assert!((alarm_ramp_level(90.0, 30, 10) - 10.0).abs() < 1e-9);
        assert!((alarm_ramp_level(15.0, 30, 7) - 3.5).abs() < 1e-9);
        assert!((alarm_ramp_level(30.0, 30, 0) - 1.0).abs() < 1e-9);
        assert_eq!(alarm_ramp_master_pct(0.0, 30, 10), 0);
        assert_eq!(alarm_ramp_master_pct(15.0, 30, 10), 55);
        assert_eq!(alarm_ramp_master_pct(30.0, 30, 10), 100);
        assert_eq!(alarm_ramp_master_pct(30.0, 30, 7), 75);
        assert_eq!(alarm_ramp_master_pct(0.0, 0, 8), 85);
    }

    #[test]
    fn mini1_arg_parser_and_hardware_status_work() {
        assert_eq!(parse_mini1_arg("mute").as_deref(), Ok("mute"));
        assert_eq!(parse_mini1_arg("unmute").as_deref(), Ok("unmute"));
        assert_eq!(parse_mini1_arg("20%").as_deref(), Ok("6"));
        assert_eq!(parse_mini1_arg("100%").as_deref(), Ok("32"));
        assert!(parse_mini1_arg("bad").is_err());
        let st = hardware_status();
        assert!(st["backend"].is_string());
        assert!(st["muted"].is_boolean());
    }

    #[test]
    fn night_volume_caps_once_then_restores_once() {
        let mut state = NightVolume::default();
        let mut applied = Vec::new();
        let action = state.sync(true, 3, false, || Some(6), |lvl| {
            applied.push(lvl);
            Ok(())
        });
        assert_eq!(action, NightVolumeAction::Cap { from: 6, to: 3 });
        assert_eq!(state.restore, Some(6));
        assert_eq!(applied, vec![3]);

        // Повторная проверка не меняет 3 и не перезаписывает цель.
        let action = state.sync(true, 3, false, || Some(3), |lvl| {
            applied.push(lvl);
            Ok(())
        });
        assert_eq!(action, NightVolumeAction::None);
        assert_eq!(state.restore, Some(6));
        assert_eq!(applied, vec![3]);

        let action = state.sync(false, 3, false, || Some(3), |lvl| {
            applied.push(lvl);
            Ok(())
        });
        assert_eq!(action, NightVolumeAction::Restore { to: 6 });
        assert_eq!(state.restore, None);
        assert_eq!(applied, vec![3, 6]);

        let action = state.sync(false, 3, false, || Some(6), |lvl| {
            applied.push(lvl);
            Ok(())
        });
        assert_eq!(action, NightVolumeAction::None);
        assert_eq!(state.restore, None);
        assert_eq!(applied, vec![3, 6]);
    }

    #[test]
    fn night_volume_leaves_quiet_speaker_alone() {
        let mut state = NightVolume::default();
        let mut applied = 0;
        let action = state.sync(true, 3, false, || Some(2), |_| {
            applied += 1;
            Ok(())
        });
        assert_eq!(action, NightVolumeAction::None);
        assert_eq!(state.restore, None);
        assert_eq!(applied, 0);

        let action = state.sync(
            true,
            3,
            false,
            || -> Option<i64> { None },
            |_| -> Result<(), String> { panic!("неизвестную громкость не трогаем") },
        );
        assert_eq!(action, NightVolumeAction::None);
        assert_eq!(state.restore, None);
    }

    #[test]
    fn night_volume_user_change_dismisses_until_next_night() {
        let mut state = NightVolume::default();
        let mut applied = Vec::new();
        assert_eq!(
            state.sync(true, 3, false, || Some(6), |lvl| {
                applied.push(lvl);
                Ok(())
            }),
            NightVolumeAction::Cap { from: 6, to: 3 }
        );
        assert_eq!(state.restore, Some(6));

        // Пользователь сам изменил громкость: цель очищена, до конца ночи ночь не вмешивается.
        assert!(state.dismiss());
        assert_eq!(state.restore, None);
        assert!(state.dismissed);
        assert_eq!(
            state.sync(
                true,
                3,
                false,
                || -> Option<i64> { panic!("после отмены ночь не читает громкость") },
                |_| -> Result<(), String> { panic!("после отмены ночь не пишет громкость") },
            ),
            NightVolumeAction::None
        );

        // День сбрасывает отмену, возвращать нечего.
        assert_eq!(
            state.sync(
                false,
                3,
                false,
                || -> Option<i64> { panic!("день не читает громкость") },
                |_| -> Result<(), String> { panic!("возвращать нечего") },
            ),
            NightVolumeAction::None
        );
        assert!(!state.dismissed);
        assert_eq!(state.restore, None);

        // Следующей ночью режим снова ограничивает и запоминает уровень 5.
        assert_eq!(
            state.sync(true, 3, false, || Some(5), |lvl| {
                applied.push(lvl);
                Ok(())
            }),
            NightVolumeAction::Cap { from: 5, to: 3 }
        );
        assert_eq!(state.restore, Some(5));
        assert_eq!(applied, vec![3, 3]);
    }

    #[test]
    fn night_volume_user_change_before_first_cap() {
        let mut state = NightVolume::default();
        // Пользователь изменил громкость до первой минутной проверки.
        assert!(state.dismiss());
        assert!(state.dismissed);
        assert_eq!(state.restore, None);

        // Ночь не ограничивает до конца окна.
        assert_eq!(
            state.sync(
                true,
                3,
                false,
                || -> Option<i64> { panic!("после отмены ночь не читает громкость") },
                |_| -> Result<(), String> { panic!("после отмены ночь не пишет громкость") },
            ),
            NightVolumeAction::None
        );

        // День сбрасывает отмену.
        assert_eq!(
            state.sync(
                false,
                3,
                false,
                || -> Option<i64> { panic!("день не читает громкость") },
                |_| -> Result<(), String> { panic!("возвращать нечего") },
            ),
            NightVolumeAction::None
        );
        assert!(!state.dismissed);

        // Следующей ночью снова ограничивает и запоминает.
        let mut applied = Vec::new();
        assert_eq!(
            state.sync(true, 3, false, || Some(6), |lvl| {
                applied.push(lvl);
                Ok(())
            }),
            NightVolumeAction::Cap { from: 6, to: 3 }
        );
        assert_eq!(state.restore, Some(6));
        assert_eq!(applied, vec![3]);
    }

    #[test]
    fn night_volume_dismiss_is_idempotent() {
        let mut state = NightVolume::default();
        assert!(state.dismiss());
        assert!(!state.dismiss());
        assert!(state.dismissed);
        assert_eq!(state.restore, None);

        // Повторная отмена при сохранённой цели чистит её и сообщает об изменении.
        state.restore = Some(6);
        assert!(state.dismiss());
        assert_eq!(state.restore, None);
        assert!(state.dismissed);
        assert!(!state.dismiss());
    }

    #[cfg(feature = "lua")]
    #[test]
    fn player_sync_preserves_local_changes_and_night_limit() {
        let never = |_| -> Result<i64, String> { panic!("unexpected mixer write") };
        for (requested, expected) in [(-1, 30), (101, 30), (30, -1), (30, 101)] {
            assert_eq!(checked_player_volume(requested, expected, Some(30), false, false, never), Ok(None));
        }
        assert_eq!(checked_player_volume(25, 30, None, false, false, never), Ok(None));
        assert_eq!(checked_player_volume(25, 30, Some(40), false, false, never), Ok(Some(40)));
        assert_eq!(checked_player_volume(31, 30, Some(30), false, false, never), Ok(Some(30)));
        assert_eq!(checked_player_volume(35, 30, Some(30), true, true, never), Ok(Some(30)));
        assert_eq!(checked_player_volume(0, 30, Some(30), false, true, Ok), Ok(Some(0)));
        assert_eq!(checked_player_volume(23, 30, Some(30), false, false, Ok), Ok(Some(25)));
        assert_eq!(checked_player_volume(23, 30, Some(30), true, false, Ok), Ok(Some(20)));
        assert!(checked_player_volume(35, 30, Some(30), false, false, |_| Err("mixer".into())).is_err());
    }

    #[test]
    fn sync_raise_blocked_checks_raise_and_night_state() {
        let never = || -> Option<i64> { panic!("current не читается, когда ночь не блокирует") };
        // Неактивный ночной режим и отмена ночи: current не читается, sync применяется.
        assert_eq!(sync_raise_blocked(false, false, never, 60), None);
        assert_eq!(sync_raise_blocked(true, true, never, 60), None);
        assert_eq!(sync_raise_blocked(false, true, never, 60), None);
        // Активный ночной режим: повышение отклоняется с возвратом текущей громкости.
        assert_eq!(sync_raise_blocked(true, false, || Some(30), 60), Some(30));
        assert_eq!(sync_raise_blocked(true, false, || Some(30), 20), None);
        assert_eq!(sync_raise_blocked(true, false, || Some(30), 30), None);
        // Текущая громкость неизвестна: не блокируем.
        assert_eq!(sync_raise_blocked(true, false, || None, 60), None);
    }

    #[test]
    fn night_volume_alarm_defers_cap_and_restore() {
        let mut state = NightVolume::default();
        // При активном будильнике не снижаем и не запоминаем.
        assert_eq!(
            state.sync(
                true,
                3,
                true,
                || -> Option<i64> { panic!("при будильнике не читаем громкость") },
                |_| -> Result<(), String> { panic!("при будильнике не пишем громкость") },
            ),
            NightVolumeAction::None
        );
        assert_eq!(state.restore, None);

        assert_eq!(
            state.sync(true, 3, false, || Some(6), |lvl| {
                assert_eq!(lvl, 3);
                Ok(())
            }),
            NightVolumeAction::Cap { from: 6, to: 3 }
        );
        assert_eq!(state.restore, Some(6));

        // Ночь закончилась при активном будильнике: цель сохранена.
        assert_eq!(
            state.sync(
                false,
                3,
                true,
                || -> Option<i64> { panic!("день не читает громкость") },
                |_| -> Result<(), String> { panic!("при будильнике не пишем громкость") },
            ),
            NightVolumeAction::None
        );
        assert_eq!(state.restore, Some(6));

        // Будильник завершился: следующая проверка возвращает цель.
        assert_eq!(
            state.sync(false, 3, false, || Some(3), |lvl| {
                assert_eq!(lvl, 6);
                Ok(())
            }),
            NightVolumeAction::Restore { to: 6 }
        );
        assert_eq!(state.restore, None);
    }

    #[test]
    fn night_volume_restore_error_keeps_target_and_retries() {
        let mut state = NightVolume { restore: Some(6), dismissed: false };
        let mut applied = Vec::new();
        let action = state.sync(
            false,
            3,
            false,
            || -> Option<i64> { panic!("день не читает громкость") },
            |lvl| {
                applied.push(lvl);
                Err("amixer: нет связи".into())
            },
        );
        assert_eq!(action, NightVolumeAction::Restore { to: 6 });
        assert_eq!(state.restore, Some(6));
        assert_eq!(applied, vec![6]);

        let action = state.sync(
            false,
            3,
            false,
            || -> Option<i64> { panic!("день не читает громкость") },
            |lvl| {
                applied.push(lvl);
                Ok(())
            },
        );
        assert_eq!(action, NightVolumeAction::Restore { to: 6 });
        assert_eq!(state.restore, None);
        assert_eq!(applied, vec![6, 6]);
    }

    #[test]
    fn night_volume_cap_error_does_not_save_target() {
        let mut state = NightVolume::default();
        let mut applied = Vec::new();
        let action = state.sync(true, 3, false, || Some(6), |lvl| {
            applied.push(lvl);
            Err("amixer: нет связи".into())
        });
        assert_eq!(action, NightVolumeAction::Cap { from: 6, to: 3 });
        assert_eq!(state.restore, None);
        assert_eq!(applied, vec![3]);

        let action = state.sync(true, 3, false, || Some(6), |lvl| {
            applied.push(lvl);
            Ok(())
        });
        assert_eq!(action, NightVolumeAction::Cap { from: 6, to: 3 });
        assert_eq!(state.restore, Some(6));
        assert_eq!(applied, vec![3, 3]);
    }

    #[test]
    fn night_volume_waits_for_clock_and_boot_volume() {
        assert!(!night_volume_ready(false, false, false, false, Some(200.0)));
        assert!(!night_volume_ready(true, true, false, false, Some(11.0)));
        assert!(!night_volume_ready(true, false, true, false, Some(11.0)));
        assert!(night_volume_ready(true, false, true, true, Some(11.0)));
        assert!(night_volume_ready(true, false, true, false, Some(95.0)));
        assert!(night_volume_ready(true, false, false, false, Some(11.0)));
        assert!(night_volume_ready(true, false, true, false, None));
    }
}

#[cfg(test)]
mod voice_step_tests {
    use super::*;

    #[test]
    fn volume_line_from_previous_boot_is_stale() {
        let tz = jiff::tz::TimeZone::UTC;
        let boot = "2026-12-10 12:11:03".parse::<jiff::civil::DateTime>().unwrap();
        let boot_ms = boot.to_zoned(tz.clone()).unwrap().timestamp().as_millisecond();
        assert!(stamp_ms_before("2026-12-09 22:40:01.512", boot_ms, &tz));
        assert!(!stamp_ms_before("2026-12-10 12:13:22.272", boot_ms, &tz));
        assert!(!stamp_ms_before("", boot_ms, &tz));
    }

    #[test]
    fn direct_level_is_read_from_the_mixer_not_from_alices_old_log() {
        // Ночной режим поставил 3: следующая проверка должна увидеть 3, что бы ни осталось в журнале Алисы.
        for level in 0..=10 {
            assert_eq!(own_direct_level(Some(level), Some(direct_master_pct(level))), Some(level as f64));
        }
        // Кнопка поставила 5,5, запомнилось 6.
        assert_eq!(own_direct_level(Some(6), Some(direct_master_pct_f(5.5))), Some(5.5));
        // Master сдвинул кто-то другой, или мы ещё ничего не ставили: сами уровень не знаем.
        assert_eq!(own_direct_level(Some(3), Some(100)), None);
        assert_eq!(own_direct_level(None, Some(35)), None);
        assert_eq!(own_direct_level(Some(3), None), None);
    }

    #[test]
    fn midi_level_comes_from_alice_and_is_unknown_after_a_reboot() {
        let line = |time: &str, level: i64, stream: &str| format!(
            "[1:2] [2026-12-10 {time}] [volume] [info] onVolumeChanged: platformVolume: {level}, source: voice, stream: {stream}, isMuted: 0\n");
        let log = line("12:00:00.000", 7, "MEDIA") + &line("12:00:01.000", 9, "MEDIA") + &line("12:00:02.000", 20, "ALARM");
        assert_eq!(parse_midi_volume(&log), (Some(4.5), "2026-12-10 12:00:01.000".into()));
        assert_eq!(parse_midi_volume("Number to draw 45"), (None, String::new()));
        // Ядро поднялось раньше Алисы: Master 100 % ещё ничего не значит.
        assert!(alice_booting(Some(Duration::from_secs(1)), || false));
        assert!(!alice_booting(Some(Duration::from_secs(1)), || true));
        assert!(!alice_booting(Some(ALICE_BOOT), || false), "Алиса так и не поднялась");
        assert!(!alice_booting(None, || false), "режим без Алисы");
        let mut vol = Vol::default();
        // Сразу после перезагрузки уровня не знает никто: ночному режиму нечего убавлять и возвращать.
        assert_eq!(vol.learn(None, ""), None);
        let mut night = NightVolume::default();
        night.sync(true, 3, false, || None, |_| unreachable!("громкость неизвестна"));
        night.sync(false, 3, false, || None, |_| unreachable!("утром возвращать нечего"));
        assert_eq!(vol.learn(Some(4.5), "a"), Some(4.5));
        // Поставили сами, а журнал повторяет прежнюю строку или уже сменился.
        vol.known = Some(3.0);
        assert_eq!(vol.learn(Some(4.5), "a"), Some(3.0));
        assert_eq!(vol.learn(None, ""), Some(3.0));
        assert_eq!(vol.learn(Some(6.0), "b"), Some(6.0));
    }

    #[test]
    fn midi_levels_survive_a_reboot() {
        let dir = std::env::temp_dir().join(format!("jarvis-levels-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let recall = || {
            let (mut vol, mut night) = (Vol::default(), NightVolume::default());
            recall_levels(&dir, &mut vol, &mut night);
            (vol, night)
        };
        assert_eq!((recall().0.known, recall().1.restore), (None, None));
        // Вечером было 4,5, ночной режим убавил до 2, и колонку перезагрузили.
        write_level(&dir, ALICE_LEVEL, Some(2.0));
        write_level(&dir, NIGHT_LEVEL, Some(5.0));
        let (mut vol, mut night) = recall();
        assert_eq!(vol.learn(None, ""), Some(2.0));
        let level = vol.known.map(|v| v as i64);
        assert_eq!(night.sync(true, 2, false, || level, |_| unreachable!("уже тихо")), NightVolumeAction::None);
        assert_eq!(night.sync(false, 2, false, || level, |_| Ok(())), NightVolumeAction::Restore { to: 5 });
        // Вернули: больше не возвращать. Битый файл - не уровень.
        write_level(&dir, NIGHT_LEVEL, night.restore.map(|v| v as f64));
        assert!(!dir.join(NIGHT_LEVEL).exists());
        for bad in ["", "NaN", "40", "-1", "x"] {
            std::fs::write(dir.join(ALICE_LEVEL), bad).unwrap();
            assert_eq!(recall().0.known, None, "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn own_level_survives_until_someone_else_changes_volume() {
        // Миди: после «громче» до 5 журнал и Master молчат — верим своему уровню.
        let own = OwnLevel { level: 5, pct: Some(60), stamp: "2026-12-10 11:40:00.000".into() };
        assert!(own_level_holds(&own, Some(60), "2026-12-10 11:40:00.000"));
        // Алиса записала новый уровень или сдвинулся Master — значит, меняли снаружи.
        assert!(!own_level_holds(&own, Some(60), "2026-12-10 11:52:30.000"));
        assert!(!own_level_holds(&own, Some(40), "2026-12-10 11:40:00.000"));
    }

    fn ms(s: &str) -> i64 {
        s.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }
    fn line(time: &str, directive: &str, request: &str) -> String {
        format!(
            "[1:2] [2026-11-27 {time}] [sdk] [info] routeDirective (xx1){directive} via VolumeCapability, vins={request}\n"
        )
    }
    fn events(log: &str, dir: i64, hit: i64) -> Vec<NativeStep> {
        native_steps(log, dir, hit, hit + 400, &jiff::tz::TimeZone::UTC)
    }
    #[test]
    fn native_volume_before_or_after_jarvis_is_recognized() {
        let later = line("13:47:58.639", "sound_louder.command", "native-later");
        let hit = ms("2026-11-27T13:47:58.574Z");
        assert_eq!(events(&later, 1, hit).len(), 1);
        let earlier = line("13:48:07.047", "sound_quiter.command", "native-earlier");
        let hit = ms("2026-11-27T13:48:07.071Z");
        assert_eq!(events(&earlier, -1, hit).len(), 1);
    }
    // Настоящий журнал Миди из #300: шаг Алисы записан через 609 мс после фразы.
    const SPOTTED: &str = "\
[2026-12-26 21:20:20.632] [sdk] [info] [command_spotter_capability.cpp:309] Command phrase spotted: тише
[2026-12-26 21:20:20.636] [sdk] [info] [directive_sequencer.cpp:758] routeDirective (xx99f06981)alice_request.TEXT_INPUT via AliceCapability, vins=c10bae8b-0649
[2026-12-26 21:20:20.645] [info] [fast_command_classifier.cpp:97] Parsed frames=[personal_assistant.scenarios.sound.quiter]
";
    const STEPPED: &str = "\
[2026-12-26 21:20:21.241] [sdk] [info] [directive_sequencer.cpp:758] routeDirective (xx4f51345e)sound_quiter.command via VolumeCapability, vins=c10bae8b-0649
[2026-12-26 21:20:21.246] [sdk] [info] [directive_sequencer.cpp:758] routeDirective (xx0af054c9)alice_request.TEXT_INPUT via AliceCapability, vins=jarvis-1798320021129780809
";
    #[test]
    fn phrase_spotted_by_alice_counts_before_her_volume_step() {
        let hit = ms("2026-12-26T21:20:20.729Z");
        assert_eq!(events(SPOTTED, -1, hit), [NativeStep { at_ms: ms("2026-12-26T21:20:20.632Z"), request: "c10bae8b-0649".into() }]);
        // Не та команда, и запрос самого Джарвиса Алиса не «услышала».
        assert!(events(SPOTTED, 1, hit).is_empty());
        let ours = SPOTTED.replace("c10bae8b-0649", "jarvis-1");
        assert!(events(&ours, -1, hit).is_empty());
        // Запрос ещё не записан: решаем на следующей проверке.
        assert!(events(SPOTTED.lines().next().unwrap(), -1, hit).is_empty());
        // «Сделай потише» через секунду после обычного разговора не приклеивается к чужому запросу.
        let far = SPOTTED.replace("21:20:20.636", "21:20:22.900");
        assert!(native_steps(&far, -1, hit, hit + 5_000, &jiff::tz::TimeZone::UTC).is_empty());
    }
    #[test]
    fn one_phrase_in_both_log_lines_is_one_step() {
        let log = format!("{SPOTTED}{STEPPED}");
        let hit = ms("2026-12-26T21:20:20.729Z");
        let steps = || native_steps(&log, -1, hit, hit + 900, &jiff::tz::TimeZone::UTC);
        assert_eq!(steps().len(), 2);
        let mut used = VecDeque::new();
        assert!(claim_native(steps(), hit, &mut used));
        assert!(!claim_native(steps(), hit + 100, &mut used));
    }
    #[test]
    fn ignores_jarvis_wrong_direction_and_stale_events() {
        let hit = ms("2026-11-27T13:48:07.100Z");
        let log = line("13:48:07.111", "sound_quiter", "jarvis-1")
            + &line("13:48:07.120", "sound_quiter.command", "jarvis-2")
            + &line("13:48:07.130", "sound_louder.command", "wrong-dir")
            + &line("13:48:06.300", "sound_quiter.command", "old")
            + &line("13:48:07.600", "sound_quiter.command", "future");
        assert!(events(&log, -1, hit).is_empty());
        assert!(events("", -1, hit).is_empty());
    }
    #[test]
    fn one_native_event_only_satisfies_one_hit_even_across_rotated_logs() {
        let hit = ms("2026-11-27T13:48:07.045Z");
        let event = line("13:48:07.047", "sound_quiter.command", "native-1");
        let log = event.clone() + &event;
        let mut used = VecDeque::new();
        assert!(claim_native(events(&log, -1, hit), hit, &mut used));
        assert!(!claim_native(events(&log, -1, hit + 200), hit + 200, &mut used));
        let next = line("13:48:07.300", "sound_quiter.command", "native-2");
        assert!(claim_native(events(&(log + &next), -1, hit + 200), hit + 200, &mut used));
    }

    /// Чем кончилось ожидание и сколько оно длилось.
    fn waited(log: &str, dir: i64, hit: i64, used: &Mutex<VecDeque<(i64, String)>>) -> (bool, i64) {
        let mut now = hit;
        let native = native_handled(dir, hit, &jiff::tz::TimeZone::UTC, used, |wait| {
            now += wait.as_millis() as i64;
            (log.to_owned(), now)
        });
        (native, now - hit)
    }

    #[test]
    fn waits_for_alice_when_she_heard_the_command_too() {
        // Журнал Миди из #300: «тише» услышали оба, громкость Алиса меняет через 0,6 с.
        let heard = "[2026-12-26 21:20:20.632] [sdk] [info] [command_spotter_capability.cpp:309] Command phrase spotted: тише\n\
            [2026-12-26 21:20:20.636] [sdk] [info] [directive_sequencer.cpp:758] routeDirective (xx99f06981)alice_request.TEXT_INPUT via AliceCapability, vins=c10bae8b\n\
            [2026-12-26 21:20:20.645] [info] [fast_command_classifier.cpp:97] Parsed frames=[personal_assistant.scenarios.sound.quiter]\n";
        let step = "[2026-12-26 21:20:21.241] [sdk] [info] [directive_sequencer.cpp:758] routeDirective (xx4f51345e)sound_quiter.command via VolumeCapability, vins=c10bae8b\n";
        let hit = ms("2026-12-26T21:20:20.729Z");
        let used = Mutex::default();
        let log = format!("{heard}{step}");
        // Её запрос уже ушёл: шаг за ней, самой громкости ждать не нужно.
        assert_eq!(waited(&log, -1, hit, &used), (true, 100));
        // Услышала, но ни о чём не попросила: шаг наш, хоть и позже.
        let silent: String = heard.lines().filter(|l| !l.contains("TEXT_INPUT")).map(|l| format!("{l}\n")).collect();
        assert_eq!(waited(&silent, -1, hit, &used), (false, NATIVE_WAIT_MS));
        // Не слышала совсем, просили другое или это было давно: ждать нечего.
        assert_eq!(waited("", -1, hit, &used), (false, VOICE_GRACE_MS));
        assert_eq!(waited(heard, 1, hit, &used), (false, VOICE_GRACE_MS));
        assert_eq!(waited(heard, -1, hit + 5_000, &used), (false, VOICE_GRACE_MS));
        // Второе «тише» подряд: прошлый шаг Алисы за него не считается.
        let again = hit + 900;
        let next = "[2026-12-26 21:20:21.540] [sdk] [info] Command phrase spotted: тише\n\
            [2026-12-26 21:20:22.150] [sdk] [info] routeDirective (xx1)sound_quiter.command via VolumeCapability, vins=c10bae8c\n";
        assert_eq!(waited(&format!("{log}{next}"), -1, again, &used), (true, 600));
        assert_eq!(waited(&log, -1, again, &used), (false, VOICE_GRACE_MS));
    }

    #[test]
    fn alice_called_by_name_finishes_listening_first() {
        // «Алиса, громче» на Мини 2: распознаватель слышит слово раньше, чем она дослушала фразу.
        let name = "[2026-12-27 16:00:06.618] [sdk] [info] [alice_capability.cpp:604] onPhraseSpotted: алиса {}\n";
        let step = "[2026-12-27 16:00:09.859] [sdk] [info] [directive_sequencer.cpp:758] routeDirective (xx05ea0009)sound_set_level.activation via VolumeCapability, vins=native\n";
        let hit = ms("2026-12-27T16:00:07.900Z");
        let log = format!("{name}{step}");
        assert_eq!(waited(&log, 1, hit, &Mutex::default()), (true, 2_000));
        // Отвечает медленно: на Мини 2 от имени до громкости бывало и 4,8 с.
        let slow = format!("{name}{}", step.replace("16:00:09.859", "16:00:11.413"));
        assert_eq!(waited(&slow, 1, hit, &Mutex::default()), (true, 3_600));
        assert_eq!(waited(name, 1, hit, &Mutex::default()), (false, NAME_WAIT_MS));
        // Готовый уровень, который поставили мы сами, её шагом не считается.
        let ours = log.replace("vins=native", "vins=jarvis-1");
        assert_eq!(waited(&ours, 1, hit, &Mutex::default()), (false, NAME_WAIT_MS));
        // Имя звучало давно и к этому «громче» не относится.
        assert_eq!(waited(&log, 1, hit + 10_000, &Mutex::default()), (false, VOICE_GRACE_MS));
    }

    #[test]
    fn proc_net_tcp_detects_listening_port() {
        let hdr = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        let ipv4_loop = format!("{hdr}   0: 0100007F:2693 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 100\n");
        let ipv4_any = format!("{hdr}   0: 00000000:2693 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 101\n");
        let ipv6_loop = format!("{hdr}   0: 00000000000000000000000001000000:2693 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 102\n");
        let established = format!("{hdr}   0: 0100007F:2693 0100007F:C123 01 00000000:00000000 00:00000000 00000000 0 0 103\n");
        let time_wait = format!("{hdr}   0: 0100007F:2693 0100007F:C124 06 00000000:00000000 00:00000000 00000000 0 0 104\n");
        let other_port = format!("{hdr}   0: 0100007F:2694 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 105\n");

        assert!(proc_net_has_listener(&ipv4_loop, 9875));
        assert!(proc_net_has_listener(&ipv4_any, 9875));
        assert!(proc_net_has_listener(&ipv6_loop, 9875));
        assert!(!proc_net_has_listener(&established, 9875));
        assert!(!proc_net_has_listener(&time_wait, 9875));
        assert!(!proc_net_has_listener(&other_port, 9875));
        assert!(!proc_net_has_listener(hdr, 9875));
    }

    #[test]
    fn announce_volume_restore_preserves_exact_pre_master_and_user_changes() {
        let master = AnnounceVol {
            id: 1,
            pre_master_pct: Some(50),
            applied_master_pct: Some(35),
            target_level: 3,
            pre_level: Some(5),
            used_alice_fallback: false,
        };
        assert_eq!(master.restore_target(Some(35)), Some(AnnounceVolumeRestore::Master { pct: 50, level: 5 }));
        assert_eq!(master.restore_target(Some(34)), Some(AnnounceVolumeRestore::Master { pct: 50, level: 5 }));
        assert_eq!(master.restore_target(Some(36)), Some(AnnounceVolumeRestore::Master { pct: 50, level: 5 }));
        assert_eq!(master.restore_target(Some(40)), None);
        assert_eq!(master.restore_target(None), None);

        let alice = AnnounceVol {
            id: 2,
            pre_master_pct: None,
            applied_master_pct: None,
            target_level: 6,
            pre_level: Some(4),
            used_alice_fallback: true,
        };
        assert_eq!(alice.restore_target(None), Some(AnnounceVolumeRestore::Alice { expected: 6, to: 4 }));
        assert_eq!(
            AnnounceVol { pre_level: None, ..alice }.restore_target(None),
            None
        );
    }

    #[test]
    fn announce_volume_skips_same_level_alarm_and_muted() {
        assert!(announce_needs_change(Some(5), 3, false, false));
        assert!(announce_needs_change(None, 3, false, false));
        assert!(!announce_needs_change(Some(3), 3, false, false));
        assert!(!announce_needs_change(Some(5), 3, true, false));
        assert!(!announce_needs_change(Some(5), 3, false, true));
    }

    #[test]
    fn announce_volume_cancel_suppresses_restore_and_respects_mode() {
        *ANNOUNCE_VOL.lock().unwrap() = Some(AnnounceVol {
            id: 10,
            pre_master_pct: Some(50),
            applied_master_pct: Some(35),
            target_level: 3,
            pre_level: Some(5),
            used_alice_fallback: false,
        });
        save_announce_marker(50, 35);
        // Старый guard не должен завершать новое объявление.
        drop(AnnounceVolumeGuard { id: 9 });
        assert!(is_announce_vol_active());
        cancel_announce_vol_restore(true);
        assert!(!is_announce_vol_active());
        assert!(!announce_marker_path().exists());

        *ANNOUNCE_VOL.lock().unwrap() = Some(AnnounceVol {
            id: 11,
            pre_master_pct: None,
            applied_master_pct: None,
            target_level: 6,
            pre_level: Some(4),
            used_alice_fallback: true,
        });
        cancel_announce_vol_restore(true);
        assert!(is_announce_vol_active());
        note_user_volume_change();
        drop(AnnounceVolumeGuard { id: 11 });
        assert!(!is_announce_vol_active());
    }

    #[test]
    fn stale_announce_marker_restores_quieter_and_louder_untouched_master() {
        assert_eq!(stale_announce_restore("70 45", 45), Some(70));
        assert_eq!(stale_announce_restore("70 45", 46), Some(70));
        assert_eq!(stale_announce_restore("40 75", 75), Some(40));
        assert_eq!(stale_announce_restore("40 75", 74), Some(40));
        assert_eq!(stale_announce_restore("70 45", 60), None);
        assert_eq!(stale_announce_restore("70 70", 70), None);
        assert_eq!(stale_announce_restore("мусор", 45), None);
        assert_eq!(stale_announce_restore("", 45), None);
        for bad in ["120 45", "-1 45", "90 45 12", "80 -9223372036854775808"] {
            assert_eq!(stale_announce_restore(bad, 45), None);
        }
    }

    #[test]
    #[ignore]
    fn announce_volume_live_master_roundtrip() {
        let pre_pct = master_percent().expect("ALSA Master должен быть доступен на колонке");
        let target = if master_level_from_pct(pre_pct).round() as i64 == 3 { 5 } else { 3 };
        let expected_pct = direct_master_pct(target);
        let t0 = Instant::now();
        let guard = announce_vol_begin(target).expect("должен примениться временный уровень Master");
        let begin_ms = t0.elapsed().as_millis();
        assert!(is_announce_vol_active());
        assert_eq!(announce_active_level(), Some(target as f64));
        let during_pct = master_percent().expect("Master читается во время объявления");
        assert!(
            (during_pct - expected_pct).abs() <= 1,
            "ожидался Master ~{expected_pct}%, получен {during_pct}%"
        );
        assert!(announce_marker_path().exists(), "метка восстановления должна существовать");
        let t1 = Instant::now();
        drop(guard);
        let restore_ms = t1.elapsed().as_millis();
        assert!(!is_announce_vol_active());
        assert!(!announce_marker_path().exists(), "метка восстановления должна быть удалена");
        let after_pct = master_percent().expect("Master читается после возврата");
        assert_eq!(after_pct, pre_pct, "Master должен вернуться ровно к исходному {pre_pct}%");
        println!(
            "announce_volume_live_master_roundtrip ok: pre={pre_pct}% -> during={during_pct}% (level {target}, {begin_ms}ms) -> after={after_pct}% ({restore_ms}ms)"
        );
    }
}
