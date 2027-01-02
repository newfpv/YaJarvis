//! Тонкая настройка звука: девять полос, ровная громкость, бас на тихой громкости и ночью, тембр голоса.
//! Здесь только решения «что и насколько»; сами фильтры музыки собирает `mp3_stream::Eq`.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};

use crate::{
    mp3_stream::Biquad,
    settings::{SoundSettings, Store},
};

/// Октавы, которые динамик колонки действительно играет.
pub const BANDS: [f32; 9] = [63., 125., 250., 500., 1000., 2000., 4000., 8000., 16_000.];
/// Готовые пресеты эквалайзера: их показывает панель и называют вслух. Третье — начала слов, по которым узнаём пресет.
pub const READY: [(&str, [i64; 9], &[&str]); 9] = [
    ("Ровно", [0; 9], &["ровн", "обычн", "стандартн", "нейтральн"]),
    ("Бас", [5, 5, 3, 0, 0, 0, 0, 0, 0], &["бас"]),
    ("Вокал", [-3, -2, -1, 1, 3, 3, 2, 0, 0], &["вокал"]),
    ("Рок", [4, 3, 1, -1, -1, 1, 2, 3, 3], &["рок"]),
    ("Джаз", [3, 2, 1, 1, -1, -1, 0, 2, 3], &["джаз"]),
    ("Классика", [2, 2, 1, 0, 0, 0, 0, 1, 2], &["классик", "классическ"]),
    ("Электроника", [5, 4, 1, 0, -2, 1, 1, 3, 4], &["электрон"]),
    ("Подкаст", [-6, -4, 0, 2, 3, 3, 2, 0, -2], &["подкаст"]),
    ("Тише бас", [-8, -6, -3, 0, 0, 0, 0, 0, 0], &["тише бас", "тихий бас", "меньше бас", "без бас"]),
];
/// Голос: низ, середина, верх.
const VOICE: [(u8, f32); 3] = [(0, 220.), (1, 1500.), (2, 5000.)];

const RATE: f32 = 48_000.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Tone {
    bands: [i64; 9],
    level: Level,
    quiet_bass: bool,
    night_bass: i64,
    /// На Bluetooth-колонке звук не трогать: её динамик настраивали не мы.
    skip_bluetooth: bool,
    /// Добавка баса из-за малой громкости, дБ. Пока громкость неизвестна — ноль.
    lift: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Level {
    #[default]
    Off,
    /// Песни примерно одинаковой громкости.
    Tracks,
    /// Ещё и тихие места ближе к громким: для ночи и фильмов.
    Close,
}

impl Level {
    pub fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "" => Self::Off,
            "tracks" => Self::Tracks,
            "close" => Self::Close,
            _ => return None,
        })
    }
}

static TONE: Mutex<Option<Tone>> = Mutex::new(None);
static VOICE_DB: Mutex<[i64; 3]> = Mutex::new([0; 3]);
static VOICE_GEN: AtomicU64 = AtomicU64::new(1);
/// Музыка шла через нас с прошлой проверки: громкость узнаём, только пока она нужна.
static PLAYED: AtomicBool = AtomicBool::new(false);
/// Во сколько раз плагин сейчас убавляет свою музыку (громкость музыки и приглушение под голос).
static PLUGIN_GAIN: Mutex<Option<(String, f32)>> = Mutex::new(None);

pub fn played() {
    PLAYED.store(true, Relaxed);
}

pub fn set_plugin_gain(source: Option<(&str, f64)>) {
    *PLUGIN_GAIN.lock().unwrap() = source.map(|(id, gain)| (id.to_owned(), gain as f32));
}

/// Только активный плагин получил команду volume. У каждого пакета ещё свой gain_percent.
pub fn plugin_gain(id: &str, percent: i32) -> f32 {
    let source = PLUGIN_GAIN.lock().unwrap();
    let before = source.as_ref().filter(|(owner, _)| owner == id).map_or(1., |(_, g)| *g);
    before * (percent as f32 / 100.)
}

fn change(edit: impl FnOnce(&mut Tone)) {
    let mut slot = TONE.lock().unwrap();
    let old = slot.unwrap_or_default();
    let mut next = old;
    edit(&mut next);
    *slot = Some(next);
    if next != old {
        crate::mp3_stream::eq_changed();
    }
}

/// Взять настройки из хранилища.
pub fn apply(store: &Store) {
    let (sound, bands, night) = store.with(|s| (s.sound.clone(), s.eq_bands(), s.is_night()));
    set(&sound, bands, night);
}

pub fn set(s: &SoundSettings, bands: [i64; 9], night: bool) {
    change(|t| {
        if t.bands != bands {
            log::info!("эквалайзер музыки: {bands:?} дБ");
        }
        t.bands = bands;
        t.level = Level::parse(&s.level).unwrap_or_default();
        t.quiet_bass = s.quiet_bass;
        t.night_bass = if night { s.night_bass } else { 0 };
        t.skip_bluetooth = !s.bluetooth;
    });
    let mut voice = VOICE_DB.lock().unwrap();
    if *voice != s.voice {
        *voice = s.voice;
        VOICE_GEN.fetch_add(1, Relaxed);
    }
}

/// Просьба о пресете эквалайзера.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Set(String),
    Reset,
    Next,
    Previous,
    Which,
    List,
}

/// «Включи пресет рок», «эквалайзер джаз», «следующий пресет», «какой сейчас пресет». Слово «пресет» или
/// «эквалайзер» обязательно: «включи рок» — это музыка. Текст уже приведён `norm_text`, имя колонки убрано.
pub fn asked(cmd: &str) -> Option<Ask> {
    let about = |w: &str| ["пресет", "прессет", "эквалайзер", "эквалайзор", "эквалазер"].iter().any(|s| w.starts_with(s));
    let words: Vec<&str> = cmd.split_whitespace().collect();
    if words.len() > 9 || !words.iter().any(|w| about(w)) {
        return None;
    }
    let first = words[0];
    let filler = |w: &&str| matches!(*w, "на" | "в" | "с" | "для" | "мне" | "режим" | "звука" | "звук" | "музыки" | "колонки" | "сейчас" | "название");
    let rest: Vec<&str> = words.iter().copied().filter(|w| !about(w) && !filler(w)).collect();
    let only = |known: &[&str]| rest.iter().all(|w| known.contains(w));
    if ["какой", "что"].contains(&first) && only(&["какой", "что", "за", "у", "тебя", "нас", "стоит", "включен", "включён", "выбран", "играет", "установлен"]) {
        return Some(Ask::Which);
    }
    if ["какие", "перечисли", "список", "назови"].contains(&first) && only(&["какие", "перечисли", "список", "назови", "все", "есть", "у", "тебя", "нас", "бывают", "доступны", "можно", "включить", "поставить"]) {
        return Some(Ask::List);
    }
    if ["сбрось", "выключи", "отключи", "убери"].contains(&first) && rest.len() == 1 {
        return Some(Ask::Reset);
    }
    const DO: &[&str] = &["включи", "поставь", "переключи", "переключись", "выбери", "сделай", "установи", "смени", "поменяй", "измени", "верни", "активируй", "давай", "вруби"];
    if !about(first) && !DO.contains(&first) && !["следующий", "другой", "предыдущий", "прошлый"].contains(&first) {
        return None;
    }
    // Предлоги внутри названия значимы, например «Рок в машине» и «Рок для дома».
    let name: Vec<&str> = words.into_iter()
        .filter(|w| !about(w) && !DO.contains(w))
        .skip_while(filler)
        .collect();
    match name[..] {
        [] => Some(if ["переключи", "смени", "поменяй", "измени"].contains(&first) { Ask::Next } else { Ask::List }),
        ["следующий" | "другой"] => Some(Ask::Next),
        ["предыдущий" | "прошлый"] => Some(Ask::Previous),
        _ => {
            let name = name.join(" ");
            // «Включи песню «Эквалайзер»», «сделай эквалайзером побольше баса» — не название пресета.
            let other = ["песн", "трек", "альбом", "музык", "групп", "плейлист", "радио", "больше", "побольше", "меньше", "поменьше", "громче", "прибавь", "добавь", "убавь"];
            (ready(&name).is_some() || !name.split(' ').any(|w| other.iter().any(|o| w.starts_with(o)))).then_some(Ask::Set(name))
        }
    }
}

fn ready(spoken: &str) -> Option<usize> {
    READY.iter().position(|(_, _, stems)| stems.iter().any(|stem| spoken.starts_with(stem) && spoken.chars().count() <= stem.chars().count() + 5))
}

/// Все пресеты по порядку: готовые и свои.
fn presets(s: &SoundSettings) -> Vec<(String, [i64; 9])> {
    READY.iter().map(|(name, bands, _)| (name.to_string(), *bands)).chain(s.presets.iter().map(|p| (p.name.clone(), p.bands))).collect()
}

/// Свой пресет называют в любом падеже и не всегда слышат точно, поэтому сравниваем с запасом.
fn find(s: &SoundSettings, spoken: &str) -> Option<usize> {
    use crate::fastcmd::{edit_distance, norm_text};
    let spoken = norm_text(spoken);
    let own = |near: bool| s.presets.iter().position(|p| {
        let name = norm_text(&p.name);
        name == spoken || near && name.chars().count() >= 4 && edit_distance(&name, &spoken) <= 1 + usize::from(name.chars().count() >= 7)
    });
    own(false).map(|i| i + READY.len()).or_else(|| ready(&spoken)).or_else(|| own(true).map(|i| i + READY.len()))
}

/// Выполнить просьбу о пресете. Ответ говорит сама колонка.
pub fn answer(store: &Store, ask: &Ask) -> Result<String, String> {
    let (sound, bands) = store.with(|s| (s.sound.clone(), s.eq_bands()));
    let all = presets(&sound);
    let now = all.iter().position(|(_, b)| *b == bands);
    let names = || all.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ");
    let index = match ask {
        Ask::Which => return Ok(now.map_or("Эквалайзер настроен вручную, без пресета.".into(), |i| format!("Сейчас пресет «{}».", all[i].0))),
        Ask::List => return Ok(format!("Есть пресеты: {}.", names())),
        Ask::Set(name) => find(&sound, name).ok_or_else(|| format!("Нет пресета «{name}». Есть: {}.", names()))?,
        Ask::Reset => 0,
        Ask::Next => now.map_or(0, |i| (i + 1) % all.len()),
        Ask::Previous => now.map_or(0, |i| (i + all.len() - 1) % all.len()),
    };
    let (name, bands) = &all[index];
    store.update(|s| -> std::io::Result<()> { s.sound.bands = Some(*bands); Ok(()) }).map_err(|e| e.to_string())?;
    apply(store);
    Ok(if *ask == Ask::Reset { "Сбросил эквалайзер.".into() } else { format!("Включил пресет «{name}».") })
}

/// Громкость колонки поменялась, проценты.
pub fn volume(pct: i64) {
    change(|t| t.lift = lift(pct));
}

/// На тихой громкости ухо почти не слышит баса: от половины шкалы вниз добавляем до 8 дБ.
fn lift(pct: i64) -> i64 {
    ((50 - pct) / 5).clamp(0, 8)
}

pub fn watch(store: Store) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            let played = PLAYED.swap(false, Relaxed);
            apply(&store);
            if played && store.with(|s| s.sound.quiet_bass) {
                let pct = tokio::task::spawn_blocking(crate::speakervol::speaker_percent).await;
                if let Ok(Some(pct)) = pct {
                    volume(pct);
                }
            }
        }
    });
}

/// Что делать с музыкой сейчас.
#[derive(Default)]
pub struct Plan {
    /// Вид фильтра (0 — полка снизу, 1 — колокол, 2 — полка сверху), частота, дБ, добротность.
    pub bands: Vec<(u8, f32, f32, f32)>,
    /// Заранее убавить, чтобы подъём полос не перегрузил звук.
    pub pre: f32,
    pub level: Level,
}

pub fn plan(room: [i64; 5], bluetooth: bool) -> Plan {
    let t = TONE.lock().unwrap().unwrap_or_default();
    if bluetooth && t.skip_bluetooth {
        return Plan { pre: 1.0, ..Plan::default() };
    }
    let mut bands: Vec<(u8, f32, f32, f32)> = BANDS.into_iter().zip(t.bands).map(|(f, db)| (1, f, db as f32, 1.4)).collect();
    if !bluetooth {
        bands.extend(crate::acoustics::BANDS.into_iter().zip(room).map(|(f, cut)| (1, f, cut as f32, 0.8)));
        bands.push((0, 150., -t.night_bass as f32, 0.8));
    }
    bands.retain(|b| b.2.abs() >= 0.5);
    let mut headroom = peak_db(&bands);
    // Громкость Bluetooth-колонки у неё своя. Половину добавки прячем в запас, редкие пики снимет ограничитель.
    if t.quiet_bass && !bluetooth && t.lift > 0 {
        bands.push((0, 110., t.lift as f32, 0.8));
        bands.push((2, 8000., t.lift as f32 * 0.35, 0.8));
        headroom = headroom.max(peak_db(&bands) - t.lift as f32 / 2.);
    }
    Plan { pre: 10f32.powf(-headroom / 20.), bands, level: t.level }
}

/// Есть ли что делать: звук плагинов без нужды через ядро не гоняем.
pub fn active() -> bool {
    TONE.lock().unwrap().is_some_and(|t| {
        t.bands != [0; 9] || t.level != Level::Off || t.quiet_bass || t.night_bass > 0
    })
}

/// Прежние три ползунка (бас, середина, верха) девятью полосами: подобрано так, чтобы звук не изменился
/// (в среднем расходится на 0,3 дБ).
pub fn from_three(db: [i64; 3]) -> [i64; 9] {
    const SHARE: [[f32; 9]; 3] = [
        [0.99, 0.31, -0.06, 0., 0., 0., 0., 0., 0.],
        [0., 0., 0., 0.25, 1., 0.25, 0., 0., 0.],
        [0., 0., 0., 0., 0., 0., -0.06, 0.68, 1.6],
    ];
    std::array::from_fn(|i| {
        let sum: f32 = SHARE.iter().zip(db).map(|(share, db)| share[i] * db as f32).sum();
        (sum.round() as i64).clamp(-12, 12)
    })
}

/// Самый большой подъём всей цепочки, дБ (не ниже нуля): соседние полосы складываются.
fn peak_db(bands: &[(u8, f32, f32, f32)]) -> f32 {
    let filters: Vec<Biquad> = bands.iter().map(|&(k, f, db, q)| Biquad::with(k, f, db, q, RATE)).collect();
    (0..72)
        .map(|i| 20. * 2f32.powf(i as f32 / 7.3))
        .map(|f| filters.iter().map(|b| b.gain_db(f, RATE)).sum::<f32>())
        .fold(0., f32::max)
}

/// Ровная громкость: громкие песни тише, тихие громче. Меняется медленно, чтобы песня не «дышала».
#[derive(Default)]
pub struct Leveler {
    low: [f32; 2],
    sum: f32,
    n: u32,
    loud: f32,
    blocks: u32,
    target: f32,
    gain: f32,
    fast: f32,
    squeeze: f32,
    squeeze_target: f32,
    /// Во сколько раз звук убавлен до нас и сколько блоков не верить замеру после перемены.
    before: f32,
    hold: u32,
}

impl Leveler {
    const BLOCK: u32 = 2400;
    const TARGET_DB: f32 = -17.;

    pub fn new() -> Self {
        Self { target: 1., gain: 1., squeeze: 1., squeeze_target: 1., before: 1., ..Self::default() }
    }

    /// Звук придёт уже убавленным в `before` раз. Без этого ровная громкость спорила бы с ползунком
    /// «Громкость музыки» и поднимала музыку, приглушённую под голос.
    pub fn expect(&mut self, before: f32) {
        if (before - self.before).abs() > 0.005 {
            self.before = before;
            // Плагин меняет громкость плавно и с запасом в очереди: пока не дошло, не меряем.
            self.hold = 30;
        }
    }

    pub fn process(&mut self, l: f32, r: f32, level: Level) -> (f32, f32) {
        // Бас ухо слышит тише, чем показывает измеритель, поэтому ниже 100 Гц не считаем.
        let mut power = 0.;
        for (low, x) in self.low.iter_mut().zip([l, r]) {
            *low += (x - *low) * 0.013;
            power += (x - *low) * (x - *low) * 0.5;
        }
        self.sum += power;
        self.n += 1;
        if self.n == Self::BLOCK {
            self.measure();
        }
        self.gain += (self.target - self.gain) * 0.0004;
        let mut gain = self.gain;
        if level == Level::Close {
            self.fast += (power - self.fast) * if power > self.fast { 0.002 } else { 0.000_07 };
            if self.n.is_multiple_of(32) {
                let scale = self.gain / self.before.max(0.02);
                let over = (10. * (self.fast * scale * scale).max(1e-9).log10() + 26.).max(0.);
                self.squeeze_target = 10f32.powf((5. - over * 0.66) / 20.);
            }
            self.squeeze += (self.squeeze_target - self.squeeze) * 0.005;
            gain *= self.squeeze;
        }
        (l * gain, r * gain)
    }

    fn measure(&mut self) {
        let power = self.sum / self.n as f32 / (self.before * self.before).max(4e-4);
        (self.sum, self.n) = (0., 0);
        if self.hold > 0 {
            self.hold -= 1;
            return;
        }
        // Тишина между песнями ничего не говорит о громкости.
        if power < 1e-5 {
            return;
        }
        self.blocks += 1;
        let speed = match self.blocks {
            n @ 1..=20 => 1. / n as f32,
            _ if power > self.loud => 0.035,
            _ => 0.003,
        };
        self.loud += (power - self.loud) * speed;
        let db = (Self::TARGET_DB - 10. * self.loud.log10()).clamp(-12., 6.);
        self.target = 10f32.powf(db / 20.);
    }
}

/// Последняя защита от хрипа: пик убавляется сразу, громкость возвращается за десятые доли секунды.
pub struct Ceiling(f32);

impl Ceiling {
    const TOP: f32 = 0.98;

    pub fn new() -> Self {
        Self(1.)
    }

    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let peak = l.abs().max(r.abs());
        let want = if peak > Self::TOP { Self::TOP / peak } else { 1. };
        self.0 = if want < self.0 { want } else { self.0 + (want - self.0) * 0.000_17 };
        (l * self.0, r * self.0)
    }
}

/// Тембр голоса ассистента. Перегрузку снимает ограничитель плеера.
#[derive(Default)]
pub struct Voice {
    generation: u64,
    bands: Vec<Biquad>,
}

impl Voice {
    pub fn refresh(&mut self, rate: usize) {
        let generation = VOICE_GEN.load(Relaxed);
        if generation == self.generation {
            return;
        }
        self.generation = generation;
        let db = *VOICE_DB.lock().unwrap();
        self.bands = VOICE
            .into_iter()
            .zip(db)
            .filter(|((_, f), db)| *db != 0 && *f < rate as f32 * 0.45)
            .map(|((kind, f), db)| Biquad::with(kind, f, db as f32, 0.8, rate as f32))
            .collect();
    }

    pub fn run(&mut self, x: f32) -> f32 {
        self.bands.iter_mut().fold(x, |x, band| band.run(0, x))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::mp3_stream::Eq;

    /// Настройки звука общие на процесс: такие тесты идут по одному.
    pub(crate) static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn sine(f: f32, amp: f32, seconds: f32) -> Vec<f32> {
        (0..(RATE * seconds) as usize).map(|i| amp * (std::f32::consts::TAU * f * i as f32 / RATE).sin()).collect()
    }

    /// Громкость конца записи после обработки, дБ относительно входа.
    fn gain_db(eq: &mut Eq, f: f32, amp: f32) -> f32 {
        eq.refresh();
        let x = sine(f, amp, 1.);
        let out: Vec<f32> = x.iter().map(|&v| eq.process(v, v).0).collect();
        let peak = |x: &[f32]| x[x.len() / 2..].iter().fold(0f32, |m, v| m.max(v.abs()));
        20. * (peak(&out) / peak(&x)).log10()
    }

    #[test]
    fn bypass_starts_on_the_first_bluetooth_sample_and_drops_the_old_tail() {
        let _one = ONE.blocking_lock();
        let sound = SoundSettings { bluetooth: false, level: "tracks".into(), ..Default::default() };
        set(&sound, [6; 9], false);
        let mut eq = Eq::new();
        eq.refresh();
        for _ in 0..480 { eq.process(0.7, -0.5); }
        eq.bluetooth = true;
        eq.refresh();
        assert_eq!(eq.process(0.4, -0.2), (0.4, -0.2));
        eq.bluetooth = false;
        eq.refresh();
        assert_eq!(eq.process(0., 0.), (0., 0.));
        set(&SoundSettings::default(), [0; 9], false);
    }

    #[test]
    fn packet_gain_is_scoped_to_the_active_source() {
        let _one = ONE.blocking_lock();
        set_plugin_gain(Some(("a", 0.125)));
        assert_eq!(plugin_gain("a", 50), 0.0625);
        assert_eq!(plugin_gain("b", 50), 0.5);
        assert_eq!(plugin_gain("a", 0), 0.);
        set_plugin_gain(None);
        assert_eq!(plugin_gain("a", 100), 1.);
    }

    #[test]
    fn nine_bands_never_overload() {
        let _one = ONE.blocking_lock();
        let mut bands = [0; 9];
        bands[5] = 6;
        set(&SoundSettings::default(), bands, false);
        let at = |f| gain_db(&mut Eq::new(), f, 0.3);
        assert!((at(2000.) - at(125.) - 6.).abs() < 0.5, "{} {}", at(2000.), at(125.));
        // Подъём спрятан в запас: громче исходного не становится.
        assert!(at(2000.).abs() < 0.5, "{}", at(2000.));
        // Все полосы вверх складываются, но и полная громкость не хрипит.
        set(&SoundSettings::default(), [12; 9], false);
        for f in [90., 700., 5600.] {
            assert!(gain_db(&mut Eq::new(), f, 1.) <= 0.1, "{f}");
        }
        set(&SoundSettings::default(), [0; 9], false);
        assert!(!active());
        assert_eq!(at(2000.), 0.);
        // Прежние «Бас +4, верха −1» и «Вокал» звучат так же.
        assert_eq!(from_three([4, 0, -1]), [4, 1, 0, 0, 0, 0, 0, -1, -2]);
        assert_eq!(from_three([-2, 3, 1]), [-2, -1, 0, 1, 3, 1, 0, 1, 2]);
        assert_eq!(from_three([12, 12, 12])[8], 12);
    }

    #[test]
    fn quiet_volume_brings_bass_and_night_takes_it_away() {
        let _one = ONE.blocking_lock();
        assert_eq!([100, 50, 45, 30, 10, 0].map(lift), [0, 0, 1, 4, 8, 8]);
        let tilt = || gain_db(&mut Eq::new(), 60., 0.2) - gain_db(&mut Eq::new(), 1000., 0.2);
        set(&SoundSettings { quiet_bass: true, ..Default::default() }, [0; 9], false);
        volume(80);
        assert!(tilt().abs() < 0.3);
        volume(20);
        assert!((4.5..7.).contains(&tilt()), "{}", tilt());
        let night = SoundSettings { night_bass: 10, ..Default::default() };
        set(&night, [0; 9], true);
        assert!((-10.5..-8.).contains(&tilt()), "{}", tilt());
        set(&night, [0; 9], false);
        assert!(tilt().abs() < 0.3);
        // На Bluetooth-колонке по желанию ничего не меняем.
        set(&SoundSettings { bluetooth: false, ..Default::default() }, [6, 0, 0, 0, 0, 0, 0, 0, 0], false);
        let mut eq = Eq::new();
        eq.bluetooth = true;
        assert_eq!(gain_db(&mut eq, 63., 0.2), 0.);
        set(&SoundSettings::default(), [0; 9], false);
        volume(50);
    }

    #[test]
    fn presets_are_switched_by_voice() {
        let set = |name: &str| Some(Ask::Set(name.into()));
        for (text, ask) in [
            ("включи пресет рок", set("рок")),
            ("включи пресет рок для дома", set("рок для дома")),
            ("переключи пресет на рок в машине", set("рок в машине")),
            ("поставь эквалайзер на джаз", set("джаз")),
            ("эквалайзер вокал", set("вокал")),
            ("переключи пресет на кухню", set("кухню")),
            ("включи эквалайзер тише бас", set("тише бас")),
            ("пресет меньше баса", set("меньше баса")),
            ("сбрось эквалайзер", Some(Ask::Reset)),
            ("выключи эквалайзер", Some(Ask::Reset)),
            ("следующий пресет", Some(Ask::Next)),
            ("включи следующий пресет эквалайзера", Some(Ask::Next)),
            ("переключи пресет", Some(Ask::Next)),
            ("предыдущий пресет", Some(Ask::Previous)),
            ("какой сейчас пресет", Some(Ask::Which)),
            ("какой стоит эквалайзер", Some(Ask::Which)),
            ("какие есть пресеты", Some(Ask::List)),
            ("включи эквалайзер", Some(Ask::List)),
            // Музыка и разговоры об эквалайзере остаются модели.
            ("включи рок", None),
            ("включи песню эквалайзер", None),
            ("сделай эквалайзером побольше баса", None),
            ("что такое эквалайзер", None),
            ("расскажи как настроить эквалайзер", None),
            ("удали пресет рок", None),
            ("выключи музыку и поставь пресет рок", None),
        ] {
            assert_eq!(asked(text), ask, "{text}");
        }
        let own = |name: &str| crate::settings::SoundPreset { name: name.into(), bands: [1; 9] };
        let s = SoundSettings { presets: vec![own("Кухня"), own("Рок в машине"), own("Бас")], ..Default::default() };
        let named = |spoken: &str| find(&s, spoken).map(|i| presets(&s)[i].0.clone());
        for (spoken, name) in [("кухню", "Кухня"), ("кухня", "Кухня"), ("рок в машине", "Рок в машине"), ("рок", "Рок"),
            ("джазовый", "Джаз"), ("классический", "Классика"), ("без баса", "Тише бас"), ("электронная", "Электроника")] {
            assert_eq!(named(spoken).as_deref(), Some(name), "{spoken}");
        }
        // Свой «Бас» важнее готового.
        assert_eq!(find(&s, "бас"), Some(READY.len() + 2));
        for spoken in ["метал", "рокот волн", "баснословный"] { assert_eq!(named(spoken), None, "{spoken}"); }
    }

    #[test]
    fn a_spoken_preset_is_saved() {
        let _one = ONE.blocking_lock();
        let dir = std::env::temp_dir().join(format!("yj-tone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let say = |ask| answer(&store, &ask);
        assert_eq!(say(Ask::Which).unwrap(), "Сейчас пресет «Ровно».");
        assert_eq!(say(Ask::Set("рок".into())).unwrap(), "Включил пресет «Рок».");
        assert_eq!(store.with(|s| s.eq_bands()), [4, 3, 1, -1, -1, 1, 2, 3, 3]);
        assert_eq!(say(Ask::Next).unwrap(), "Включил пресет «Джаз».");
        assert_eq!(say(Ask::Previous).unwrap(), "Включил пресет «Рок».");
        assert!(say(Ask::Set("метал".into())).unwrap_err().starts_with("Нет пресета «метал». Есть: Ровно, "));
        assert_eq!(say(Ask::Reset).unwrap(), "Сбросил эквалайзер.");
        assert!(!active());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn songs_become_equally_loud() {
        let run = |amp: f32, level| {
            let mut leveler = Leveler::new();
            let x = sine(700., amp, 6.);
            let out: Vec<f32> = x.iter().map(|&v| leveler.process(v, v, level).0).collect();
            20. * out[out.len() / 2..].iter().fold(0f32, |m, v| m.max(v.abs())).log10()
        };
        let (loud, quiet) = (run(0.8, Level::Tracks), run(0.1, Level::Tracks));
        assert!(loud - quiet < 1.5, "{loud} {quiet}: между ними было 18 дБ");
        // Тихий куплет после громкого припева: «ближе» подтягивает его, «песни» оставляют как есть.
        let verse = |level| {
            let mut leveler = Leveler::new();
            let mut last = [0f32; 2];
            for (i, amp) in [0.5, 0.06].into_iter().enumerate() {
                let out: Vec<f32> = sine(700., amp, 3.).iter().map(|&v| leveler.process(v, v, level).0).collect();
                last[i] = 20. * out[out.len() / 2..].iter().fold(0f32, |m, v| m.max(v.abs())).log10();
            }
            last[0] - last[1]
        };
        let (songs, close) = (verse(Level::Tracks), verse(Level::Close));
        assert!(songs > 15. && close < songs - 4., "{songs} {close}");
    }

    /// Под голосом плагин убавляет музыку сам: ровная громкость не должна вернуть её назад.
    #[test]
    fn ducked_music_stays_quiet() {
        let mut leveler = Leveler::new();
        leveler.expect(0.475);
        let mut play = |amp: f32, seconds| {
            let out: Vec<f32> = sine(700., amp, seconds).iter().map(|&v| leveler.process(v, v, Level::Tracks).0).collect();
            20. * out[out.len() * 3 / 4..].iter().fold(0f32, |m, v| m.max(v.abs())).log10()
        };
        let usual = play(0.6 * 0.475, 4.);
        leveler.expect(0.1);
        let mut play = |amp: f32, seconds| {
            let out: Vec<f32> = sine(700., amp, seconds).iter().map(|&v| leveler.process(v, v, Level::Tracks).0).collect();
            20. * out[out.len() * 3 / 4..].iter().fold(0f32, |m, v| m.max(v.abs())).log10()
        };
        play(0.6 * 0.475, 0.4);
        let ducked = play(0.6 * 0.1, 20.);
        assert!((usual - ducked - 13.5).abs() < 0.7, "{usual} {ducked}");
    }

    #[test]
    fn a_changed_setting_does_not_click() {
        let _one = ONE.blocking_lock();
        set(&SoundSettings::default(), [0; 9], false);
        let mut eq = Eq::new();
        eq.refresh();
        let x = sine(100., 0.5, 0.4);
        let mut out = Vec::new();
        for (i, chunk) in x.chunks(960).enumerate() {
            if i == 8 {
                set(&SoundSettings::default(), [0, 12, 0, 0, 0, 0, 0, 0, 0], false);
            }
            eq.refresh();
            out.extend(chunk.iter().map(|&v| eq.process(v, v).0));
        }
        let step = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        // У самого синуса шаг 0,0065 за отсчёт.
        assert!(step < 0.012, "{step}");
        set(&SoundSettings::default(), [0; 9], false);
    }

    #[test]
    fn the_voice_has_its_own_tone() {
        let _one = ONE.blocking_lock();
        set(&SoundSettings { voice: [6, 0, -6], ..Default::default() }, [0; 9], false);
        let at = |f: f32| {
            let mut voice = Voice::default();
            voice.refresh(24_000);
            let out: Vec<f32> = (0..24_000).map(|i| voice.run((std::f32::consts::TAU * f * i as f32 / 24_000.).sin())).collect();
            20. * out[12_000..].iter().fold(0f32, |m, v| m.max(v.abs())).log10()
        };
        assert!(at(100.) > 5. && at(1000.).abs() < 1. && at(9000.) < -5., "{} {} {}", at(100.), at(1000.), at(9000.));
        // Музыку тембр голоса не трогает.
        assert!(!active());
        set(&SoundSettings::default(), [0; 9], false);
        assert!((at(100.)).abs() < 0.01);
    }
}
