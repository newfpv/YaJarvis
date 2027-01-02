//! Уровни микрофонов от jarvis-vqe (`/tmp/jarvisd/mics.txt`, блоки по 0,5 с, dBFS):
//! шум в комнате для умной громкости колонки (таблица `smart_volume` из quasar.cfg Алисы)
//! и детектор умершего микрофона (как штатный `brokenMicDetector`).

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const STAT_PATH: &str = "/tmp/jarvisd/mics.txt";
// Match STAT_BLOCKS and STAT_MAX_MICS in station/jarvis_vqe.c.
const MAX_BLOCKS: usize = 40;
const MAX_MICS: usize = 8;
const MAX_STAT_BYTES: u64 = 4096;
/// dBFS → дБ звукового давления, калибровка Midi из quasar.cfg (`splCalibShift`).
const SPL_CALIB_SHIFT: f64 = 121.8;
/// Динамик молчит: опорный сигнал тише этого (иначе микрофон слышит саму колонку).
const SPEAKER_SILENT_DBFS: f32 = -70.0;
/// После ручной смены громкости умная громкость молчит 5 минут (`volumeChangeDisableTimeout`).
const MANUAL_HOLD: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub mics: Vec<f32>,
    pub spk: f32,
}

/// Разобрать файл jarvis-vqe: строки «mic0 .. micN spk», старые сверху.
pub fn parse(text: &str) -> Vec<Block> {
    // Dropping one bad value would shift channel indices or misidentify the speaker reference.
    let mut blocks = Vec::new();
    let mut channels = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with('#') {
            for count in line.split_whitespace().filter_map(|s| s.strip_prefix("mics=")) {
                let Ok(n @ 1..=MAX_MICS) = count.parse::<usize>() else { return vec![] };
                if channels.is_some_and(|c| c != n) { return vec![]; }
                channels = Some(n);
            }
            continue;
        }
        if blocks.len() == MAX_BLOCKS { return vec![]; }
        let mut row = [0.0; MAX_MICS + 1];
        let mut len = 0;
        for token in line.split_whitespace() {
            let Ok(db) = token.parse::<f32>() else { return vec![] };
            if len == row.len() || !db.is_finite() { return vec![]; }
            row[len] = db;
            len += 1;
        }
        if len < 2 || *channels.get_or_insert(len - 1) != len - 1 { return vec![]; }
        blocks.push(Block { mics: row[..len - 1].to_vec(), spk: row[len - 1] });
    }
    blocks
}

/// Свежие блоки (файл обновлялся за последние 3 с), иначе пусто — старый jarvis-vqe или Алиса.
pub fn read_blocks() -> Vec<Block> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let Ok(file) = options.open(STAT_PATH) else { return vec![] };
    let fresh = file.metadata()
        .ok()
        .filter(|m| m.is_file() && m.len() <= MAX_STAT_BYTES)
        .and_then(|m| m.modified().ok())
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < Duration::from_secs(3));
    if !fresh {
        return vec![];
    }
    let mut text = String::new();
    match file.take(MAX_STAT_BYTES + 1).read_to_string(&mut text) {
        Ok(n) if n <= MAX_STAT_BYTES as usize => parse(&text),
        _ => vec![],
    }
}

/// Средняя мощность нескольких уровней в dB.
fn power_mean_db(levels: &[f32]) -> f64 {
    let p: f64 = levels.iter().map(|&d| 10f64.powf(f64::from(d) / 10.0)).sum::<f64>() / levels.len().max(1) as f64;
    10.0 * p.max(1e-14).log10()
}

// All channels at the digital floor means a muted or unavailable source.
// Such a block is not a measurement of room noise or relative mic health.
fn measurable(b: &Block) -> bool {
    b.spk.is_finite() && b.spk < SPEAKER_SILENT_DBFS
        && b.mics.iter().all(|v| v.is_finite())
        && b.mics.iter().any(|&v| v > -110.0)
}

/// Шум в комнате, дБ SPL: пока динамик молчал, без последних `skip_recent` блоков (там слово активации).
/// Берём нижнюю треть уровней — фон, а не голос.
pub fn ambient_spl(blocks: &[Block], skip_recent: usize) -> Option<f64> {
    let usable = blocks.len().checked_sub(skip_recent)?;
    let mut levels: Vec<f64> = blocks[..usable]
        .iter()
        .filter(|b| measurable(b))
        .map(|b| power_mean_db(&b.mics))
        .collect();
    if levels.len() < 4 {
        return None;
    }
    levels.sort_by(f64::total_cmp);
    Some(levels[levels.len() / 3] + SPL_CALIB_SHIFT)
}

/// Правило из таблицы `percentThresholds`: при громкости от `from` %; шум ниже `upper` дБ —
/// поставить `vol` (None — оставить как есть).
struct Rule {
    from: f64,
    to: &'static [(Option<f64>, Option<i64>)],
}

const RULES: &[Rule] = &[
    Rule { from: 0.0, to: &[(None, Some(10))] },
    Rule { from: 14.9999, to: &[(Some(36.65), None), (None, Some(30))] },
    Rule { from: 24.9999, to: &[(Some(40.65), None), (None, Some(40))] },
    Rule { from: 34.9999, to: &[(Some(45.15), None), (None, Some(50))] },
    Rule { from: 44.9999, to: &[(Some(50.15), None), (None, Some(60))] },
    Rule { from: 54.9999, to: &[(Some(55.15), None), (None, Some(70))] },
    Rule { from: 64.9999, to: &[(Some(59.65), None), (None, Some(80))] },
    Rule { from: 74.9999, to: &[(Some(55.15), Some(50)), (None, None)] },
    Rule { from: 84.9999, to: &[(Some(59.65), Some(60)), (None, None)] },
    Rule { from: 94.9999, to: &[(Some(64.65), Some(70)), (None, None)] },
    Rule { from: 100.0, to: &[(Some(69.65), Some(80)), (None, None)] },
];

/// Громкость колонки по шуму, как у Алисы: тихая колонка в шумной комнате — громче,
/// слишком громкая в тихой — тише. None — менять не нужно.
pub fn choose_percent(current: i64, spl: f64) -> Option<i64> {
    let rule = RULES.iter().rev().find(|r| current as f64 >= r.from)?;
    let vol = rule
        .to
        .iter()
        .find(|(upper, _)| upper.is_none_or(|u| spl < u))
        .and_then(|(_, vol)| *vol)?;
    (vol != current).then_some(vol)
}

struct Watch {
    last_seen: Option<i64>,
    ours: Option<i64>,
    manual_at: Option<Instant>,
}

static WATCH: Mutex<Watch> = Mutex::new(Watch { last_seen: None, ours: None, manual_at: None });

/// Отметить громкость, которую сейчас видим: если её поменяли не мы — это ручная смена.
pub fn observe_volume(pct: Option<i64>) {
    let Some(pct) = pct else { return };
    let mut w = WATCH.lock().unwrap();
    if w.last_seen.is_some_and(|prev| prev != pct) && w.ours != Some(pct) {
        w.manual_at = Some(Instant::now());
    }
    w.last_seen = Some(pct);
}

fn manual_recently() -> bool {
    WATCH.lock().unwrap().manual_at.is_some_and(|t| t.elapsed() < MANUAL_HOLD)
}

/// Умная громкость колонки при активации (без Алисы). `cap` — ночной потолок в процентах.
pub fn apply_on_wake(cap: Option<i64>) {
    let current = crate::speakervol::speaker_percent();
    observe_volume(current);
    let Some(current) = current else { return };
    if manual_recently() || crate::speakervol::is_alice_available() || crate::speakervol::is_alarm_vol_active() || crate::speakervol::is_announce_vol_active() {
        return;
    }
    // 3 последних блока (1,5 с) — само слово активации
    let Some(spl) = ambient_spl(&read_blocks(), 3) else { return };
    let Some(mut want) = choose_percent(current, spl) else {
        log::info!("умная громкость: шум {spl:.1} дБ, громкость {current}% подходит");
        return;
    };
    // Activation must not jump several levels, or unmute a silent speaker.
    if current == 0 { return; }
    want = want.min(current + 5);
    if let Some(cap) = cap {
        want = want.min(cap);
    }
    if want == current {
        return;
    }
    WATCH.lock().unwrap().ours = Some(want);
    match crate::speakervol::set_volume_percent_quiet(want) {
        Ok(set) => {
            let mut w = WATCH.lock().unwrap();
            w.ours = Some(set);
            w.last_seen = Some(set);
            drop(w);
            log::info!("умная громкость: шум {spl:.1} дБ — громкость {current}% → {set}%");
        }
        Err(e) => log::info!("умная громкость: {e}"),
    }
}

/// Состояние микрофонов для панели.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct MicHealth {
    /// Средний уровень каждого микрофона, dBFS (пока динамик молчал).
    pub levels: Vec<f64>,
    /// Номера микрофонов (с 1), которые давно молчат или сильно тише остальных.
    pub broken: Vec<usize>,
    /// Шум в комнате, дБ SPL.
    pub ambient_spl: Option<f64>,
}

static HEALTH: Mutex<(MicHealth, Vec<u32>)> = Mutex::new((
    MicHealth { levels: Vec::new(), broken: Vec::new(), ambient_spl: None },
    Vec::new(),
));

/// Сколько проверок подряд (по 30 с) микрофон должен выглядеть мёртвым — 5 минут.
const BROKEN_AFTER: u32 = 10;

/// Мёртвые сейчас: тишина в цифре (< -110 dBFS) или на 20 дБ тише медианы остальных.
pub fn suspicious(levels: &[f64]) -> Vec<bool> {
    levels
        .iter()
        .enumerate()
        .map(|(i, &l)| {
            let mut others: Vec<f64> = levels.iter().enumerate().filter(|&(j, _)| j != i).map(|(_, &v)| v).collect();
            others.sort_by(f64::total_cmp);
            let median = others.get(others.len() / 2).copied().unwrap_or(l);
            l < -110.0 || (others.len() >= 2 && l < median - 20.0)
        })
        .collect()
}

fn check_health() {
    let blocks = read_blocks();
    let quiet: Vec<&Block> = blocks.iter().filter(|b| measurable(b)).collect();
    let mut h = HEALTH.lock().unwrap();
    if blocks.is_empty() || blocks.iter().rev().take(4).all(|b| !b.mics.iter().any(|&v| v > -110.0)) {
        h.0 = MicHealth { levels: vec![], broken: vec![], ambient_spl: None };
        h.1.clear();
        return;
    }
    if quiet.len() < 8 {
        h.0.ambient_spl = ambient_spl(&blocks, 0).or(h.0.ambient_spl);
        return;
    }
    let n = quiet[0].mics.len();
    let levels: Vec<f64> = (0..n)
        .map(|c| power_mean_db(&quiet.iter().filter_map(|b| b.mics.get(c).copied()).collect::<Vec<_>>()))
        .collect();
    let sus = suspicious(&levels);
    let (health, streaks) = &mut *h;
    streaks.resize(n, 0);
    let before = health.broken.clone();
    let mut broken = vec![];
    for (i, bad) in sus.iter().enumerate() {
        streaks[i] = if *bad { streaks[i] + 1 } else { 0 };
        if streaks[i] >= BROKEN_AFTER {
            broken.push(i + 1);
        }
    }
    if broken != before {
        if broken.is_empty() {
            log::info!("микрофоны: все снова работают");
        } else {
            log::warn!("микрофоны: похоже, не работает микрофон {broken:?} (уровни {levels:.0?} dBFS)");
        }
    }
    health.levels = levels.iter().map(|l| (l * 10.0).round() / 10.0).collect();
    health.broken = broken;
    health.ambient_spl = ambient_spl(&blocks, 0).map(|s| (s * 10.0).round() / 10.0).or(health.ambient_spl);
}

pub fn health() -> MicHealth {
    HEALTH.lock().unwrap().0.clone()
}

/// Фоновая проверка микрофонов раз в 30 с и слежение за ручной сменой громкости раз в 2 с.
pub fn spawn_watch(store: crate::settings::Store) {
    let _ = std::thread::Builder::new()
        .name("mic-stats".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut tick = 0u32;
            loop {
                // Ручную смену громкости ждёт только «умная громкость», а спрашивать её — это запуск amixer.
                if store.with(|s| s.smart_speaker_volume) {
                    observe_volume(crate::speakervol::speaker_percent());
                } else {
                    WATCH.lock().unwrap().last_seen = None;
                }
                if tick % 15 == 0 {
                    check_health();
                }
                tick = tick.wrapping_add(1);
                std::thread::sleep(Duration::from_secs(2));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_stats_cannot_shift_channels_or_fake_silence() {
        for row in ["-40 bad -96", "-40 -96", "-40 -60 NaN", "-40 inf -96", "-40 -60 -96 -90"] {
            assert!(parse(&format!("# jarvis-vqe mics=2 rate=48000 block_ms=500\n{row}\n")).is_empty(), "{row}");
        }
        assert!(parse("# mics=2 mics=3\n-50 -60 -96").is_empty());
        assert_eq!(parse(&"-50 -60 -96\n".repeat(40)).len(), 40);
        assert!(parse("-50 -60 -96\n-40 -95").is_empty());
        assert!(parse(&"-50 -60 -96\n".repeat(41)).is_empty());
        assert!(parse("-50 -50 -50 -50 -50 -50 -50 -50 -50 -96").is_empty());
    }

    #[test]
    fn parses_vqe_levels() {
        let b = parse("# jarvis-vqe mics=4 rate=96000 block_ms=500\n-80.0 -81.0 -79.5 -80.2 -120.0\n-70.0 -71.0 -69.5 -70.2 -40.0\n");
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].mics, vec![-80.0, -81.0, -79.5, -80.2]);
        assert_eq!(b[1].spk, -40.0);
    }

    #[test]
    fn ambient_ignores_playback_and_the_wake_word() {
        let quiet = Block { mics: vec![-85.0; 4], spk: -120.0 };
        let playing = Block { mics: vec![-30.0; 4], spk: -20.0 };
        let word = Block { mics: vec![-40.0; 4], spk: -120.0 };
        let mut blocks = vec![quiet.clone(); 6];
        blocks.push(playing);
        blocks.extend(vec![word; 3]);
        let spl = ambient_spl(&blocks, 3).unwrap();
        assert!((spl - (-85.0 + SPL_CALIB_SHIFT)).abs() < 0.01, "{spl}");
        assert_eq!(ambient_spl(&blocks[..3], 0), None, "мало тихих блоков");
    }

    #[test]
    fn alice_table_raises_in_noise_and_lowers_in_silence() {
        // тихо (30 дБ): громкие 80 % → 50 %, обычные 40 % не трогаем
        assert_eq!(choose_percent(80, 30.0), Some(50));
        assert_eq!(choose_percent(40, 30.0), None);
        // шумно (50 дБ): 20 % → 30 %, 40 % → 50 %
        assert_eq!(choose_percent(20, 50.0), Some(30));
        assert_eq!(choose_percent(40, 50.0), Some(50));
        // совсем тихая колонка поднимается до 10 %
        assert_eq!(choose_percent(0, 30.0), Some(10));
        assert_eq!(choose_percent(10, 30.0), None);
        // громко и шумно — оставить
        assert_eq!(choose_percent(100, 75.0), None);
    }

    #[test]
    fn silent_capture_is_not_a_room_at_minus_eighteen_db() {
        for n in [3, 4] {
            let mute = Block { mics: vec![-140.0; n], spk: -140.0 };
            assert_eq!(ambient_spl(&vec![mute; 20], 0), None);
        }
    }

    #[test]
    fn dead_or_much_quieter_microphone_is_suspicious() {
        assert_eq!(suspicious(&[-80.0, -81.0, -79.0, -80.0]), vec![false; 4]);
        assert_eq!(suspicious(&[-80.0, -120.0, -79.0, -80.0]), vec![false, true, false, false]);
        assert_eq!(suspicious(&[-80.0, -81.0, -105.0, -80.0]), vec![false, false, true, false]);
    }
}
