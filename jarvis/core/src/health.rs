//! Как дела у колонки за сутки: исходы разговоров, задержка первого звука, удары в лимит.
//! Только числа в памяти, без текстов. После перезапуска всё начинается заново.
use serde::Serialize;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const HOURS: u64 = 24;
const DELAYS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// Сколько раз позвали (каждый разговор).
    pub wakes: u32,
    /// Ответил голосом или выполнил команду.
    pub answered: u32,
    /// Ложное срабатывание: имени не было или никто ничего не сказал.
    pub false_wake: u32,
    /// Промолчал: решил, что говорят не с ним.
    pub not_for_me: u32,
    pub errors: u32,
    /// Почти услышал имя.
    pub near_miss: u32,
    /// Ключ Gemini упёрся в лимит.
    pub limits: u32,
    /// Сам оборвал свой ответ.
    pub self_stops: u32,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.wakes += o.wakes;
        self.answered += o.answered;
        self.false_wake += o.false_wake;
        self.not_for_me += o.not_for_me;
        self.errors += o.errors;
        self.near_miss += o.near_miss;
        self.limits += o.limits;
        self.self_stops += o.self_stops;
    }
}

/// Чем кончился разговор. `reason` — как в событии dialog.ended для плагинов.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dialog<'a> {
    pub reason: &'a str,
    pub spoke: bool,
    pub not_for_me: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    #[serde(flatten)]
    pub counts: Counts,
    /// От активации до первого звука ответа, мс.
    pub first_sound_median_ms: Option<u32>,
    pub first_sound_p90_ms: Option<u32>,
    pub first_sound_n: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tip {
    pub id: &'static str,
    pub text: &'static str,
    /// Страница панели; «@» — страница текущего ассистента.
    pub link: &'static str,
    /// Подпись настройки на странице: панель прокрутит к ней.
    pub label: &'static str,
    /// Вкладка страницы, если настройка не на первой.
    pub tab: &'static str,
}

/// Часовые корзины за сутки и последние задержки. Время — секунды монотонных часов.
#[derive(Default)]
pub struct Stats {
    hours: Vec<(u64, Counts)>,
    delays: Vec<(u64, u32)>,
}

impl Stats {
    pub const fn new() -> Self {
        Self { hours: Vec::new(), delays: Vec::new() }
    }

    fn hour(&mut self, now: u64) -> &mut Counts {
        let hour = now / 3600;
        self.hours.retain(|(h, _)| hour.saturating_sub(*h) < HOURS);
        if self.hours.last().map(|(h, _)| *h) != Some(hour) {
            self.hours.push((hour, Counts::default()));
        }
        &mut self.hours.last_mut().unwrap().1
    }

    pub fn dialog(&mut self, now: u64, d: Dialog) {
        let c = self.hour(now);
        c.wakes += 1;
        match d.reason {
            "false_wake" if d.not_for_me => c.not_for_me += 1,
            "false_wake" => c.false_wake += 1,
            "error" => c.errors += 1,
            _ => {}
        }
        if d.spoke || matches!(d.reason, "command" | "stop") {
            c.answered += 1;
        }
    }

    pub fn near_miss(&mut self, now: u64) {
        self.hour(now).near_miss += 1;
    }

    pub fn limit_hit(&mut self, now: u64) {
        self.hour(now).limits += 1;
    }

    pub fn self_stop(&mut self, now: u64) {
        self.hour(now).self_stops += 1;
    }

    pub fn first_sound(&mut self, now: u64, ms: u32) {
        if self.delays.len() >= DELAYS {
            self.delays.remove(0);
        }
        self.delays.push((now / 3600, ms));
    }

    pub fn summary(&self, now: u64) -> Summary {
        let hour = now / 3600;
        let fresh = |h: u64| hour.saturating_sub(h) < HOURS;
        let mut counts = Counts::default();
        self.hours.iter().filter(|(h, _)| fresh(*h)).for_each(|(_, c)| counts.add(c));
        let mut ms: Vec<u32> = self.delays.iter().filter(|(h, _)| fresh(*h)).map(|(_, ms)| *ms).collect();
        ms.sort_unstable();
        // Ближайший ранг: медиана из двух — меньшее, p90 из десяти — девятое.
        let rank = |p: usize| (!ms.is_empty()).then(|| ms[(ms.len() * p).div_ceil(100).max(1) - 1]);
        Summary { counts, first_sound_median_ms: rank(50), first_sound_p90_ms: rank(90), first_sound_n: ms.len() }
    }
}

/// Не больше трёх советов. При нуле данных советов нет.
pub fn advice(s: &Summary) -> Vec<Tip> {
    let c = &s.counts;
    let share = |n: u32| c.wakes > 0 && n >= 3 && n as f32 / c.wakes as f32 > 0.15;
    let mut tips = Vec::new();
    let false_wakes = share(c.false_wake);
    if false_wakes {
        tips.push(Tip { id: "false_wake", text: "Часто просыпается зря. Понизьте чувствительность слова активации.",
            link: "/speaker#wake", label: "Чувствительность", tab: "" });
    }
    if share(c.not_for_me) {
        tips.push(Tip { id: "not_for_me", text: "Часто молчит, решив, что говорят не с ним. Если обращались к нему, выключите «Не отвечать, когда говорят о нём».",
            link: "/speaker#wake", label: "Не отвечать, когда говорят о нём", tab: "" });
    }
    // Противоположный совет рядом с «понизьте» только запутает.
    if !false_wakes && c.near_miss >= 5 && c.near_miss > c.answered {
        tips.push(Tip { id: "near_miss", text: "Часто почти слышит имя, но не откликается. Повысьте чувствительность.",
            link: "/speaker#wake", label: "Чувствительность", tab: "" });
    }
    if s.first_sound_n >= 3 && s.first_sound_median_ms.is_some_and(|ms| ms > 2500) {
        tips.push(Tip { id: "slow", text: "Ответ начинается медленно. Проверьте Wi-Fi и VPN или выберите модель быстрее.",
            link: "@", label: "Голосовой режим", tab: "Модель" });
    }
    if c.limits >= 2 {
        tips.push(Tip { id: "limits", text: "Ключи Gemini упирались в лимит. Добавьте ещё ключ.",
            link: "/connections", label: "Google Gemini", tab: "" });
    }
    if c.self_stops >= 2 {
        tips.push(Tip { id: "self_stops", text: "Сам обрывал свой ответ. Уменьшите громкость или выключите «Перебивать голосом».",
            link: "/speaker#wake", label: "Перебивать голосом", tab: "" });
    }
    tips.truncate(3);
    tips
}

static STATS: Mutex<Stats> = Mutex::new(Stats::new());

fn now() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs()
}

pub fn dialog_ended(d: Dialog) {
    STATS.lock().unwrap().dialog(now(), d);
}

/// Первый звук ответа. Старше 30 с — это уже не ответ на активацию.
pub fn first_sound(age: Option<Duration>) {
    if let Some(age) = age.filter(|age| *age < Duration::from_secs(30)) {
        STATS.lock().unwrap().first_sound(now(), age.as_millis() as u32);
    }
}

pub fn near_miss() {
    STATS.lock().unwrap().near_miss(now());
}

pub fn limit_hit() {
    STATS.lock().unwrap().limit_hit(now());
}

pub fn self_stop() {
    STATS.lock().unwrap().self_stop(now());
}

pub fn summary() -> Summary {
    STATS.lock().unwrap().summary(now())
}

/// Раздел [health] отчёта: только числа.
pub fn report(s: &Summary, uptime_s: u64) -> String {
    let c = &s.counts;
    let window = if uptime_s < HOURS * 3600 { format!("с момента запуска ({} мин)", uptime_s / 60) } else { "24 ч".into() };
    let sound = match (s.first_sound_median_ms, s.first_sound_p90_ms) {
        (Some(m), Some(p)) => format!("медиана {m} мс, p90 {p} мс (n={})", s.first_sound_n),
        _ => "нет данных".into(),
    };
    let tips: Vec<&str> = advice(s).iter().map(|t| t.id).collect();
    format!(
        "window: {window}\nwakes: {}, answered: {}, false_wake: {}, not_for_me: {}, errors: {}\nnear_miss: {}, limits: {}, self_stops: {}\nfirst_sound: {sound}\ntips: {}",
        c.wakes, c.answered, c.false_wake, c.not_for_me, c.errors, c.near_miss, c.limits, c.self_stops,
        if tips.is_empty() { "нет".into() } else { tips.join(", ") }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3600;

    fn said(stats: &mut Stats, now: u64, reason: &str, spoke: bool) {
        stats.dialog(now, Dialog { reason, spoke, not_for_me: false });
    }

    #[test]
    fn hours_roll_and_stay_bounded() {
        let mut stats = Stats::new();
        for h in 0..30 {
            said(&mut stats, h * H + 5, "idle", true);
        }
        assert!(stats.hours.len() <= HOURS as usize);
        assert_eq!(stats.summary(29 * H).counts.wakes, 24);
        // Через сутки тишины старое не считается.
        assert_eq!(stats.summary(60 * H).counts, Counts::default());
    }

    #[test]
    fn outcomes_are_counted_apart() {
        let mut stats = Stats::new();
        said(&mut stats, 10, "idle", true);
        said(&mut stats, 10, "command", false);
        said(&mut stats, 10, "false_wake", false);
        stats.dialog(10, Dialog { reason: "false_wake", spoke: false, not_for_me: true });
        said(&mut stats, 10, "error", false);
        stats.near_miss(10);
        stats.limit_hit(10);
        stats.self_stop(10);
        let c = stats.summary(20).counts;
        assert_eq!(c, Counts { wakes: 5, answered: 2, false_wake: 1, not_for_me: 1, errors: 1, near_miss: 1, limits: 1, self_stops: 1 });
    }

    #[test]
    fn median_and_p90() {
        let mut stats = Stats::new();
        assert_eq!(stats.summary(0).first_sound_median_ms, None);
        for ms in [100, 1000, 900, 200, 800, 300, 700, 400, 600, 500] {
            stats.first_sound(0, ms);
        }
        let s = stats.summary(0);
        assert_eq!((s.first_sound_median_ms, s.first_sound_p90_ms, s.first_sound_n), (Some(500), Some(900), 10));
        for _ in 0..DELAYS {
            stats.first_sound(H, 2000);
        }
        let s = stats.summary(H);
        assert_eq!((s.first_sound_median_ms, s.first_sound_n), (Some(2000), DELAYS));
        assert_eq!(stats.summary(H * 30).first_sound_n, 0);
    }

    #[test]
    fn advice_thresholds() {
        assert!(advice(&Summary::default()).is_empty());
        let tips = |counts: Counts, median: Option<u32>| {
            let s = Summary { counts, first_sound_median_ms: median, first_sound_p90_ms: median, first_sound_n: 5 };
            advice(&s).iter().map(|t| t.id).collect::<Vec<_>>()
        };
        let calm = Counts { wakes: 34, answered: 30, false_wake: 3, ..Default::default() };
        assert!(tips(calm, Some(1400)).is_empty());
        // Мини 2 из отчёта: 8 из 35 промолчал — совет про «не отвечать», а не про чувствительность.
        assert_eq!(tips(Counts { wakes: 35, answered: 25, not_for_me: 8, ..Default::default() }, None), ["not_for_me"]);
        assert_eq!(tips(Counts { wakes: 20, false_wake: 6, near_miss: 9, ..Default::default() }, None), ["false_wake"]);
        assert_eq!(tips(Counts { wakes: 4, answered: 2, near_miss: 7, ..Default::default() }, None), ["near_miss"]);
        assert_eq!(tips(Counts { wakes: 10, answered: 10, ..Default::default() }, Some(2900)), ["slow"]);
        let all = Counts { wakes: 10, false_wake: 3, not_for_me: 3, limits: 2, self_stops: 2, ..Default::default() };
        assert_eq!(tips(all, Some(3000)), ["false_wake", "not_for_me", "slow"]);
    }

    #[test]
    fn json_for_the_panel() {
        let s = Summary { counts: Counts { wakes: 10, false_wake: 5, ..Default::default() }, ..Default::default() };
        let v = serde_json::json!({"summary": s, "tips": advice(&s)});
        assert_eq!((v["summary"]["wakes"].as_u64(), v["summary"]["false_wake"].as_u64()), (Some(10), Some(5)));
        assert!(v["summary"]["first_sound_median_ms"].is_null());
        assert_eq!(v["tips"][0]["link"], "/speaker#wake");
        assert_eq!(v["tips"][0]["label"], "Чувствительность");
    }

    #[test]
    fn report_has_only_numbers() {
        let mut stats = Stats::new();
        said(&mut stats, 0, "idle", true);
        stats.first_sound(0, 1400);
        let text = report(&stats.summary(0), 600);
        assert!(text.starts_with("window: с момента запуска (10 мин)"), "{text}");
        assert!(text.contains("wakes: 1, answered: 1") && text.contains("медиана 1400 мс") && text.contains("tips: нет"), "{text}");
        assert!(report(&Summary::default(), 90_000).contains("first_sound: нет данных"));
    }
}
