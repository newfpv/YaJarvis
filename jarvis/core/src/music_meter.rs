//! Слух подсветки Миди: что сейчас играет колонка, разложенное на полосы частот.
//!
//! Звук берём из общего микса ALSA dmix (только чтение, без открытия PCM и без микрофона),
//! раз в кадр считаем спектр (БПФ на 2048 отсчётов) и превращаем его в то, что удобно рисовать:
//! 12 полос от баса к верхам, удар бочки, всплески верхов, громкость и «где звучит» музыка.

use std::{
    f64::consts::PI,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub const BANDS: usize = 12;
const N: usize = 2048;
#[derive(Clone, Copy)]
struct Mixer {
    rate: f64,
    frames: usize,
    channels: usize,
}

const MIDI: Mixer = Mixer { rate: 96_000.0, frames: 15_360, channels: 4 };
const PICKLE: Mixer = Mixer { rate: 48_000.0, frames: 7_680, channels: 2 };
const ORION: Mixer = Mixer { rate: 48_000.0, frames: 15_360, channels: 6 };
// Только на Станции 3 микс динамиков использует pcm1p и отдельный IPC-ключ.
fn playback_source(model: &str) -> (i32, &'static str, &'static str) {
    if model == "station3" {
        (1029, "/proc/asound/card0/pcm1p/sub0/status", "/proc/asound/card0/pcm1p/sub0/hw_params")
    } else {
        (1025, "/proc/asound/card0/pcm0p/sub0/status", "/proc/asound/card0/pcm0p/sub0/hw_params")
    }
}

const KNOWN_MIXERS: [Mixer; 2] = [MIDI, PICKLE];

impl Mixer {
    const fn bytes(self) -> usize {
        self.frames * self.channels * std::mem::size_of::<i32>()
    }
}

fn mixer_for(model: &str) -> Option<Mixer> {
    match model {
        "station3" => Some(ORION),
        "midi" => Some(MIDI),
        // Lite 2 (plum) was verified: pcm.dmix_spk uses 48 kHz, stereo, 7680
        // frames, S16_LE and IPC key 1024 (61440-byte sample sums at key+1).
        "mini3pro" | "lite" | "lite2" => Some(PICKLE),
        _ => None,
    }
}

fn known_model_mixer() -> Option<Mixer> {
    mixer_for(crate::hardware::station_model().id)
}

#[cfg(target_os = "linux")]
fn match_hw_params(hw: &str, m: Mixer) -> bool {
    let rate_ok = hw.lines().find_map(|l| l.strip_prefix("rate:")).is_none_or(|v| {
        v.trim().split_whitespace().next().and_then(|n| n.parse::<u32>().ok()) == Some(m.rate as u32)
    });
    let ch_ok = hw.lines().find_map(|l| l.strip_prefix("channels:")).is_none_or(|v| {
        v.trim().parse::<usize>().ok() == Some(m.channels)
    });
    rate_ok && ch_ok
}

/// Определяет раскладку ALSA dmix (только чтение) без жёсткой привязки к модели.
#[cfg(target_os = "linux")]
fn detect_mixer() -> Option<Mixer> {
    static DETECTED: std::sync::Mutex<Option<Mixer>> = std::sync::Mutex::new(None);
    if let Some(m) = *DETECTED.lock().unwrap() {
        return Some(m);
    }
    let (key, _, params) = playback_source(crate::hardware::station_model().id);
    let id = unsafe { libc::shmget(key, 0, 0) };
    if id < 0 {
        return None;
    }
    let mut info = unsafe { std::mem::zeroed::<libc::shmid_ds>() };
    if unsafe { libc::shmctl(id, libc::IPC_STAT, &mut info) } != 0 {
        return None;
    }
    let hw = std::fs::read_to_string(params).unwrap_or_default();
    let matched = known_model_mixer()
        .filter(|m| m.bytes() == info.shm_segsz)
        .or_else(|| KNOWN_MIXERS.iter().copied().find(|m| m.bytes() == info.shm_segsz && match_hw_params(&hw, *m)));
    if let Some(m) = matched {
        *DETECTED.lock().unwrap() = Some(m);
    }
    matched
}

#[cfg(not(target_os = "linux"))]
fn detect_mixer() -> Option<Mixer> {
    None
}

/// Спектр доступен на всех моделях с проверенным буфером ALSA dmix (read-only).
pub fn model_supported() -> bool {
    cfg!(target_os = "linux") && (known_model_mixer().is_some() || detect_mixer().is_some())
}

/// Идёт ли сейчас воспроизведение в ALSA dmix (работает для любых источников, включая Алису и BT).
#[cfg(target_os = "linux")]
pub fn playback_active() -> bool {
    std::fs::read_to_string(playback_source(crate::hardware::station_model().id).1)
        .is_ok_and(|s| s.starts_with("state: RUNNING"))
}

#[cfg(not(target_os = "linux"))]
pub fn playback_active() -> bool {
    false
}
const LOW_HZ: f64 = 45.0;
const HIGH_HZ: f64 = 16_000.0;
/// Тише этого — пауза, а не музыка. Порог низкий: ночью колонка играет на громкости 2–3,
/// и микс тогда на 30–40 дБ тише, но свет всё равно должен жить.
const QUIET_DB: f64 = -88.0;
/// Ниже этого полосы нет совсем (цифровой ноль, срез MP3 выше 16 кГц).
const BAND_FLOOR_DB: f64 = -115.0;
/// Где полоса держится в среднем: чуть ниже середины, чтобы было куда расти и куда падать.
const MIDDLE: f64 = 0.42;
/// Сколько шкалы на одно отклонение громкости полосы от её среднего.
const SPREAD: f64 = 0.24;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sound {
    /// Уровни полос 0..1 от баса к верхам: быстрый подъём, плавный спад.
    pub bands: [f64; BANDS],
    /// Пики полос, которые медленно опадают, — «шапки» эквалайзера.
    pub peaks: [f64; BANDS],
    /// Удар бочки: 1 в момент удара, быстро гаснет.
    pub kick: f64,
    /// Всплески верхов (тарелки, хай-хэт).
    pub hats: f64,
    /// Общая громкость 0..1.
    pub loud: f64,
    /// Где звучит музыка: 0 — бас, 1 — верха (сглаженный спектральный центр).
    pub tone: f64,
    /// В этом кадре пришёл удар.
    pub beat: bool,
    /// Секунд с прошлого кадра.
    pub dt: f64,
}

struct Tables {
    window: Vec<f32>,
    cos: Vec<f32>,
    sin: Vec<f32>,
    bins: [(usize, usize); BANDS],
}

fn tables_for(rate: f64) -> &'static Tables {
    static T48: OnceLock<Tables> = OnceLock::new();
    static T96: OnceLock<Tables> = OnceLock::new();
    if rate <= 64_000.0 {
        T48.get_or_init(|| build_tables(PICKLE.rate))
    } else {
        T96.get_or_init(|| build_tables(MIDI.rate))
    }
}

fn tables() -> &'static Tables {
    tables_for(MIDI.rate)
}

fn build_tables(rate: f64) -> Tables {
    let window = (0..N).map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / N as f64).cos()) as f32).collect();
    let cos = (0..N / 2).map(|i| (2.0 * PI * i as f64 / N as f64).cos() as f32).collect();
    let sin = (0..N / 2).map(|i| (-2.0 * PI * i as f64 / N as f64).sin() as f32).collect();
    let hz = rate / N as f64;
    let mut bins = [(0, 0); BANDS];
    let mut next = 1;
    for (b, range) in bins.iter_mut().enumerate() {
        let top = LOW_HZ * (HIGH_HZ / LOW_HZ).powf((b + 1) as f64 / BANDS as f64);
        let end = ((top / hz).round() as usize).max(next + 1).min(N / 2);
        *range = (next, end);
        next = end;
    }
    Tables { window, cos, sin, bins }
}

/// Быстрое преобразование Фурье на месте (радикс-2, N = 2048).
fn fft(re: &mut [f32], im: &mut [f32]) {
    fft_with_tables(re, im, tables());
}

fn fft_with_tables(re: &mut [f32], im: &mut [f32], t: &Tables) {
    let n = re.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = (t.cos[k * step], t.sin[k * step]);
                let (a, b) = (start + k, start + k + len / 2);
                let xr = re[b] * wr - im[b] * wi;
                let xi = re[b] * wi + im[b] * wr;
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
            }
        }
        len <<= 1;
    }
}

/// Мощность полос (полная синусоида ≈ 1) из N моно-отсчётов в диапазоне −1..1.
pub fn band_power(samples: &[f32]) -> [f64; BANDS] {
    band_power_at(samples, MIDI.rate)
}

fn band_power_at(samples: &[f32], rate: f64) -> [f64; BANDS] {
    band_power_with_tables(samples, tables_for(rate))
}

fn band_power_with_tables(samples: &[f32], t: &Tables) -> [f64; BANDS] {
    let mut re: Vec<f32> = samples.iter().zip(&t.window).map(|(s, w)| s * w).collect();
    re.resize(N, 0.0);
    let mut im = vec![0.0f32; N];
    fft_with_tables(&mut re, &mut im, t);
    let norm = (N as f64 / 4.0).powi(2);
    std::array::from_fn(|b| {
        let (from, to) = t.bins[b];
        let sum: f64 = (from..to).map(|k| f64::from(re[k] * re[k] + im[k] * im[k])).sum();
        sum / (to - from).max(1) as f64 / norm
    })
}

fn db(power: f64) -> f64 {
    10.0 * (power + 1e-12).log10()
}

fn ease(current: f64, target: f64, dt: f64, rise: f64, fall: f64) -> f64 {
    let tau = if target > current { rise } else { fall };
    current + (target - current) * (1.0 - (-dt / tau).exp())
}

// В dmix Orion окно у самого hw_ptr иногда захватывает следующий оборот.
// Берём конец окна на один период вперёд. Компенсация только для визуализации:
// 40 мс за выборку + пробные 40 мс на тракт после микшера, без задержки аудио.
fn visual_cursor(end: u64, model: &str) -> Option<u64> {
    if model == "station3" { end.checked_add(1920) } else { Some(end) }
}

#[derive(Default)]
struct OrionDelay(std::collections::VecDeque<(Instant, Option<[f64; BANDS]>)>);

impl OrionDelay {
    fn clear(&mut self) { self.0.clear(); }

    fn push(&mut self, now: Instant, power: Option<[f64; BANDS]>) -> Option<[f64; BANDS]> {
        const WAIT: Duration = Duration::from_millis(80);
        if self.0.back().is_some_and(|(t, _)| now.saturating_duration_since(*t) > WAIT) {
            self.clear();
        }
        let mut ready: Option<[f64; BANDS]> = None;
        while self.0.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) >= WAIT) {
            // Не теряем короткий удар, если за один тик подошли два кадра.
            if let Some((_, Some(bands))) = self.0.pop_front() {
                let peak = ready.get_or_insert([0.; BANDS]);
                for (v, x) in peak.iter_mut().zip(bands) { *v = v.max(x); }
            }
        }
        if self.0.len() >= 32 { self.0.pop_front(); }
        self.0.push_back((now, power));
        ready
    }
}

pub struct Meter {
    orion_delay: OrionDelay,
    samples: Vec<f32>,
    /// Средняя громкость полосы (дБ) и её разброс: уровень считаем от них, а не от пика,
    /// поэтому столбики живут вокруг середины — не пустые и не упёртые в потолок.
    mean_db: [f64; BANDS],
    var_db: [f64; BANDS],
    primed: [bool; BANDS],
    hold: [f64; BANDS],
    loud_top: f64,
    bass_avg: f64,
    bass_prev: f64,
    hats_avg: f64,
    hats_prev: f64,
    since_beat: f64,
    /// Секунд звука после тишины: в начале трека не бьём «удар» и не вспыхиваем.
    warm: f64,
    quiet_for: f64,
    out: Sound,
    last: Option<Instant>,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            orion_delay: OrionDelay::default(),
            samples: vec![0.0; N],
            mean_db: [QUIET_DB; BANDS],
            var_db: [36.0; BANDS],
            primed: [false; BANDS],
            hold: [0.0; BANDS],
            loud_top: QUIET_DB,
            bass_avg: 0.0,
            bass_prev: 0.0,
            hats_avg: 0.0,
            hats_prev: 0.0,
            since_beat: 1.0,
            warm: 0.0,
            quiet_for: 0.0,
            out: Sound::default(),
            last: None,
        }
    }
}

impl Meter {
    /// Новый кадр: прочитать микс колонки и разобрать его. Музыки нет — всё плавно гаснет.
    pub fn frame(&mut self, now: Instant) -> Sound {
        self.frame_inner(now, false)
    }

    pub fn orion_frame(&mut self, now: Instant) -> Sound {
        self.frame_inner(now, true)
    }

    pub fn clear_orion_delay(&mut self) { self.orion_delay.clear(); }

    fn frame_inner(&mut self, now: Instant, orion: bool) -> Sound {
        let dt = self.last.replace(now).map_or(1.0 / 60.0, |last| {
            now.saturating_duration_since(last).as_secs_f64().clamp(0.001, 0.1)
        });
        let power = capture(&mut self.samples, orion).map(|m| band_power_at(&self.samples, m.rate));
        let power = if orion { self.orion_delay.push(now, power) } else { power };
        self.step(power, dt)
    }

    /// Разбор готового спектра (отдельно — чтобы проверять без колонки).
    pub fn step(&mut self, power: Option<[f64; BANDS]>, dt: f64) -> Sound {
        let power = power.unwrap_or([0.0; BANDS]);
        let mut out = self.out;
        out.dt = dt;
        let mut weighted = 0.0;
        let mut total = 0.0;
        // Тишину решает общий уровень, а не полоса: у верхов своя энергия намного ниже баса,
        // но они тоже должны играть. Каждая полоса меряется своим средним.
        let all: f64 = power.iter().sum();
        let all_db = db(all / BANDS as f64);
        let loudest = power.iter().cloned().fold(0.0, f64::max);
        let silent = db(loudest) <= QUIET_DB;
        // Короткие паузы между нотами не должны заново запускать разгорание.
        // Сами полосы в паузе гаснут сразу, как и при остановке плеера.
        self.quiet_for = if silent { self.quiet_for + dt } else { 0.0 };
        // Даже на 70 BPM между короткими ударами бывает ~0,8 с тишины.
        if self.quiet_for > 0.85 {
            self.warm = 0.0;
        } else if !silent || self.warm > 0.0 {
            self.warm += dt;
        }
        let warm = (self.warm / 0.8).clamp(0.0, 1.0);
        let warm = warm * warm * (3.0 - 2.0 * warm);
        for b in 0..BANDS {
            let level_db = db(power[b]);
            let level = if silent || level_db <= BAND_FLOOR_DB {
                0.0
            } else {
                if !self.primed[b] {
                    self.primed[b] = true;
                    self.mean_db[b] = level_db - 3.0;
                }
                // Среднее и разброс полосы за последние секунды; тишина их не сбивает.
                let delta = level_db - self.mean_db[b];
                self.mean_db[b] += delta * (1.0 - (-dt / 1.3).exp());
                self.var_db[b] += (delta * delta - self.var_db[b]) * (1.0 - (-dt / 2.5).exp());
                let spread = self.var_db[b].sqrt().clamp(4.0, 10.0);
                // Среднее — чуть ниже середины, +2.4σ — потолок; вниз шкала круче:
                // уже на −1σ полоса гаснет совсем, чтобы между всплесками была честная темнота.
                // Вверх — мягко, с насыщением: к потолку подходит только настоящий всплеск,
                // поэтому столбик не долбится в 100 %. Вниз — круто, до честной темноты.
                let z = delta / spread;
                if z >= 0.0 {
                    MIDDLE + (1.0 - MIDDLE) * (0.4 * z).tanh()
                } else {
                    (MIDDLE + SPREAD * 1.8 * z).max(0.0)
                }
            };
            out.bands[b] = ease(out.bands[b], level * warm, dt, 0.018, 0.09);
            if out.bands[b] >= out.peaks[b] {
                out.peaks[b] = out.bands[b];
                self.hold[b] = 0.28;
            } else if self.hold[b] > 0.0 {
                self.hold[b] -= dt;
            } else {
                out.peaks[b] = (out.peaks[b] - 1.1 * dt).max(out.bands[b]);
            }
            weighted += out.bands[b] * b as f64;
            total += out.bands[b];
        }
        // После тишины (пауза, начало трека) средние не сбиваются, а свет разгорается плавно:
        // иначе первая же доля кажется «ударом» и всё кольцо вспыхивает целиком.
        if !silent {
            self.loud_top = (self.loud_top - 3.0 * dt).max(all_db).max(QUIET_DB);
        }
        let loud = if silent { 0.0 } else {
            warm * ((all_db - (self.loud_top - 30.0)) / 30.0).clamp(0.0, 1.0).powf(1.4)
        };
        out.loud = ease(out.loud, loud, dt, 0.03, 0.22);
        if total > 0.05 {
            let centre = weighted / total / (BANDS - 1) as f64;
            out.tone = ease(out.tone, centre, dt, 0.25, 0.25);
        }

        // Удар: энергия баса заметно выше своего среднего и только что выросла.
        let bass = power[0] + power[1] + power[2] * 0.6;
        if self.warm <= dt * 1.5 && !silent {
            // первый кадр после тишины: средние сразу по текущему звуку, без ложного удара
            self.bass_avg = bass;
            self.hats_avg = power[BANDS - 3] + power[BANDS - 2] + power[BANDS - 1];
        }
        // Учитываем и паузы между ударами. Иначе при одинаковых раздельных
        // ударах среднее останется равным пику и следующий удар не обнаружится.
        self.bass_avg += (bass - self.bass_avg) * (1.0 - (-dt / 0.45).exp());
        let ratio = bass / (self.bass_avg + 1e-9);
        self.since_beat += dt;
        out.beat = ratio > 1.45 && bass > self.bass_prev * 1.08 && self.since_beat > 0.16 && db(bass) > QUIET_DB + 6.0
            && self.warm > 0.3;
        out.kick *= (-dt / 0.14).exp();
        if out.beat {
            self.since_beat = 0.0;
            out.kick = out.kick.max(warm * ((ratio - 1.0) / 1.3).clamp(0.6, 1.0));
        }
        self.bass_prev = bass;

        let hats = power[BANDS - 3] + power[BANDS - 2] + power[BANDS - 1];
        self.hats_avg += (hats - self.hats_avg) * (1.0 - (-dt / 0.35).exp());
        out.hats *= (-dt / 0.09).exp();
        let lift = hats / (self.hats_avg + 1e-12);
        if lift > 1.6 && hats > self.hats_prev * 1.15 && db(hats) > QUIET_DB + 4.0 && self.warm > 0.3 {
            out.hats = out.hats.max(warm * ((lift - 1.0) / 2.0).clamp(0.4, 1.0));
        }
        self.hats_prev = hats;
        self.out = out;
        out
    }
}

// Extract the actual signed ALSA dmix sum samples. The caller must first
// validate the size and keep the shared segment attached read-only.
fn mix_window(out: &mut [f32], end: u64, mixer: Mixer, mut read: impl FnMut(usize) -> i32) -> Option<()> {
    let start = end.checked_sub(out.len() as u64)?;
    for (i, slot) in out.iter_mut().enumerate() {
        let offset = ((start + i as u64) % mixer.frames as u64) as usize * mixer.channels;
        let mut sum = 0i64;
        for channel in 0..mixer.channels {
            sum += i64::from(read(offset + channel).clamp(-32768, 32767));
        }
        *slot = sum as f32 / (32768.0 * mixer.channels as f32);
    }
    Some(())
}

#[cfg(test)]
pub(crate) fn lite2_fixture_power(samples: &[f32]) -> [f64; BANDS] {
    // Create the same stereo-interleaved i32 sum buffer as the actual dmix
    // driver. Pick a cursor beyond the end so the 2048-sample read wraps.
    let m = mixer_for("lite2").unwrap();
    let end = m.frames as u64 + 173;
    let start = end - N as u64;
    let mut buffer = vec![0i32; m.frames * m.channels];
    for (i, &v) in samples.iter().take(N).enumerate() {
        let off = ((start + i as u64) % m.frames as u64) as usize * m.channels;
        let value = (v.clamp(-1.0, 0.99997) * 32768.0).round() as i32;
        buffer[off..off+m.channels].fill(value);
    }
    let mut out = vec![0.0; N];
    mix_window(&mut out, end, m, |index|buffer[index]).unwrap();
    band_power_with_tables(&out, &build_tables(m.rate))
}

/// Cucumber, Pickle, Plum, Lite and other stations share the ALSA dmix key, but not the buffer layout.
/// The plugin keeps the signed sample sums in key + 1. Read a short window just
/// behind the playback cursor, without opening the PCM or sampling the mic.
#[cfg(target_os = "linux")]
fn capture(out: &mut [f32], orion: bool) -> Option<Mixer> {
    let m = detect_mixer()?;
    let (key, path, _) = playback_source(crate::hardware::station_model().id);
    let status = std::fs::read_to_string(path).ok()?;
    if !status.starts_with("state: RUNNING") {
        return None;
    }
    let end = status.lines()
        .find_map(|line| line.strip_prefix("hw_ptr").and_then(|line| line.split_once(':')))
        .and_then(|(_, value)| value.trim().parse::<u64>().ok())?;
    end.checked_sub(out.len() as u64)?;
    let end = if orion { visual_cursor(end, crate::hardware::station_model().id)? } else { end };
    let bytes = m.bytes();
    // SHM_RDONLY and no IPC_CREAT: this sampler never initializes or writes the mixer.
    unsafe {
        let id = libc::shmget(key, bytes, 0);
        if id < 0 {
            return None;
        }
        let mut info = std::mem::zeroed::<libc::shmid_ds>();
        if libc::shmctl(id, libc::IPC_STAT, &mut info) != 0 || info.shm_segsz != bytes {
            return None;
        }
        let shared = libc::shmat(id, std::ptr::null(), libc::SHM_RDONLY);
        if shared.is_null() || shared as isize == -1 {
            return None;
        }
        let samples = shared.cast::<i32>();
        let result = mix_window(out, end, m, |index|std::ptr::read_volatile(samples.add(index)));
        libc::shmdt(shared);
        result?;
    }
    Some(m)
}

#[cfg(not(target_os = "linux"))]
fn capture(_: &mut [f32], _: bool) -> Option<Mixer> {
    None
}

/// Сколько ждать следующего кадра музыки: ~60 кадров в секунду.
pub const FRAME: Duration = Duration::from_millis(16);

// Estimate broad resonances during music, never raise a band. The two
// windows need not be sample synchronous: median ratios reject short transients.
fn room_bands(samples:&[f32], rate:f64) -> [f64;3] {
    let mut re:Vec<_>=samples.iter().zip(&tables().window).map(|(s,w)|s*w).collect();
    re.resize(N,0.);
    let mut im=vec![0.;N];
    fft(&mut re,&mut im);
    [(80.,240.),(500.,1800.),(3000.,6200.)].map(|(lo,hi)| {
        let start=(lo*N as f64/rate).ceil() as usize;
        let end=(hi*N as f64/rate).ceil() as usize;
        (start..end).map(|k|f64::from(re[k]*re[k]+im[k]*im[k])).sum::<f64>()/(N*N) as f64
    })
}

fn correction(mut samples:Vec<[f64;3]>) -> Option<[i64;3]> {
    if samples.len()<30 { return None; }
    let med:[f64;3]=std::array::from_fn(|b| {
        samples.sort_by(|a,c|a[b].total_cmp(&c[b]));
        samples[samples.len()/2][b]
    });
    let mut sorted=med;
    sorted.sort_by(f64::total_cmp);
    Some(med.map(|d|(-0.5*(d-sorted[1])).round().clamp(-4.,0.) as i64))
}

pub async fn measure_room(engine:&crate::engine::Engine)->Option<[i64;3]> {
    static BUSY:tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard=BUSY.try_lock().ok()?;
    let mut mix=vec![0.;N];
    let mut levels=vec![];
    let mut previous=Vec::new();
    for _ in 0..65 {
        tokio::time::sleep(Duration::from_millis(130)).await;
        if engine.mic.is_muted() || engine.talking() || !engine.music_playing() || engine.timers.is_ringing() { return None; }
        let m = capture(&mut mix, false)?;
        let mic=engine.raw_mic.recent(N);
        if mic.len()!=N || mic==previous {continue;}
        let pcm:Vec<_>=mic.iter().map(|&v|f32::from(v)/32768.).collect();
        previous=mic;
        let source=room_bands(&mix,m.rate);
        let heard=room_bands(&pcm,16000.);
        if source.iter().chain(&heard).all(|&x| x>1e-10) {
            levels.push(std::array::from_fn(|b|db(heard[b])-db(source[b])));
        }
    }
    correction(levels)
}

#[test]
fn room_measurement_rejects_spikes_and_caps_cuts() {
    assert_eq!(correction(vec![]),None);
    let mut data=vec![[12.,1.,0.];40];
    data.extend([[0.,30.,0.];5]);
    assert_eq!(correction(data),Some([-4,0,0]));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orion_timing_reads_next_period_across_wrap() {
        let end = visual_cursor(15_000, "station3").unwrap();
        let mut window = [0.; N];
        mix_window(&mut window, end, ORION, |i| if i / 6 == 100 { 16000 } else { 0 }).unwrap();
        assert_eq!(window.iter().filter(|v| **v > 0.).count(), 1);
        assert_eq!(end, 16_920);
        assert_eq!(visual_cursor(15_000, "midi"), Some(15_000));
        assert_eq!(visual_cursor(u64::MAX, "station3"), None);
    }

    #[test]
    fn orion_timing_delivers_once_and_discards_stale_frames() {
        let t = Instant::now();
        let mut delay = OrionDelay::default();
        let at = |ms| t + Duration::from_millis(ms);
        let pulse = Some([1.; BANDS]);
        assert_eq!(delay.push(t, pulse), None);
        assert_eq!(delay.push(at(79), None), None);
        assert_eq!(delay.push(at(80), None), pulse);
        assert_eq!(delay.push(at(96), None), None);
        delay.push(at(112), pulse);
        assert_eq!(delay.push(at(600), None), None);
        delay.push(at(616), pulse);
        delay.clear();
        assert_eq!(delay.push(at(696), None), None);
    }

    #[test]
    fn orion_playback_layout() {
        assert_eq!(playback_source("station3").0, 1029);
        assert!(playback_source("station3").1.contains("pcm1p"));
        for model in ["midi", "mini3pro", "lite2", "station2", "unknown"] {
            assert_eq!(playback_source(model).0, 1025);
            assert!(playback_source(model).1.contains("pcm0p"));
        }
        let m = mixer_for("station3").expect("Orion dmix");
        assert_eq!((m.rate, m.frames, m.channels, m.bytes()), (48000., 15360, 6, 368640));
    }

    #[test]
    fn pickle_mixer_uses_stereo_and_48khz_bins() {
        assert_eq!(PICKLE.frames * PICKLE.channels * size_of::<i32>(), 61_440);
        let bins = build_tables(PICKLE.rate).bins;
        let bin = (8000.0 * N as f64 / PICKLE.rate).round() as usize;
        assert!(bins.iter().any(|&(lo, hi)| lo <= bin && bin < hi));
        assert_eq!(bins[BANDS - 1].1, 683);
    }

    #[test]
    fn lite2_verified_mixer_wrap_and_fft() {
        let m = mixer_for("lite2").unwrap();
        assert_eq!((m.rate, m.frames, m.channels), (48_000.0, 7_680, 2));
        assert_eq!(m.frames * m.channels * size_of::<i32>(), 61_440);
        let mut buffer = vec![0i32; m.frames * m.channels];
        for (frame, values) in [(7_678,[32767,32767]), (7_679,[-16384,16384]), (0,[-32768,-32768]), (1,[32768,65536])] {
            buffer[frame*2..frame*2+2].copy_from_slice(&values);
        }
        let mut out = [0.;4];
        assert_eq!(mix_window(&mut out,7_682,m,|index|buffer[index]),Some(()));
        assert_eq!(out,[32767./32768.,0.,-1.,32767./32768.]);
        assert_eq!(mix_window(&mut out,2,m,|_|panic!("underflow before read")),None);
        for hz in [70., 1000., 8000.] {
            let wave:Vec<_>=(0..N).map(|i|(0.7*(std::f64::consts::TAU*hz*i as f64/m.rate).sin()) as f32).collect();
            let power=lite2_fixture_power(&wave);
            let loudest=(0..BANDS).max_by(|&a,&b|power[a].total_cmp(&power[b])).unwrap();
            let bins=build_tables(m.rate).bins;
            let bin=(hz*N as f64/m.rate).round() as usize;
            let expected=bins.iter().position(|&(lo,hi)|lo<=bin&&bin<hi).unwrap();
            assert!(loudest.abs_diff(expected)<=1,"frequency {hz}: {loudest} vs {expected}");
        }
        let quiet=lite2_fixture_power(&[0.;N]);
        assert!(quiet.iter().all(|&v|v==0.));
    }

    fn tone(hz: f64, amp: f64) -> Vec<f32> {
        (0..N).map(|i| (amp * (2.0 * PI * hz * i as f64 / MIDI.rate).sin()) as f32).collect()
    }

    #[test]
    fn bands_cover_the_spectrum_in_order_without_gaps() {
        let t = tables();
        assert_eq!(t.bins[0].0, 1);
        for pair in t.bins.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
            assert!(pair[0].1 > pair[0].0);
        }
        assert!(t.bins[BANDS - 1].1 as f64 * MIDI.rate / N as f64 > 14_000.0);
    }

    #[test]
    fn a_tone_lights_its_own_band() {
        for (hz, band) in [(60.0, 0), (1000.0, 6), (9000.0, 10)] {
            let p = band_power(&tone(hz, 0.5));
            let loudest = (0..BANDS).max_by(|&a, &b| p[a].total_cmp(&p[b])).unwrap();
            assert!((loudest as i64 - band as i64).abs() <= 1, "{hz} Hz → band {loudest}, expected ~{band}");
        }
    }

    #[test]
    fn kicks_flash_and_fade_and_silence_goes_dark() {
        let mut m = Meter::default();
        let quiet = band_power(&tone(60.0, 0.02));
        let kick = band_power(&tone(60.0, 0.6));
        let mut beats = 0;
        let mut last = Sound::default();
        for frame in 0..240 {
            let p = if frame % 30 == 0 { kick } else { quiet };
            last = m.step(Some(p), 1.0 / 60.0);
            if last.beat {
                beats += 1;
                assert!(last.kick >= 0.6);
            }
        }
        assert!(beats >= 6, "только {beats} ударов из 8");
        assert!(last.bands[0] > 0.0);
        for _ in 0..120 {
            last = m.step(None, 1.0 / 60.0);
        }
        assert!(last.bands.iter().all(|&b| b < 0.01));
        assert!(last.kick < 0.01 && !last.beat);
    }

    #[test]
    fn staccato_keeps_the_beat_but_a_new_track_starts_softly() {
        for fps in [30, 60] {
            for bpm in [70, 80, 100, 120, 180] {
                let mut m = Meter::default();
                let kick = band_power(&tone(70.0, 0.4));
                let period = (60.0 * fps as f64 / bpm as f64).round() as i32;
                let mut hits = 0;
                for frame in 0..period * 12 {
                    let pulse = frame % period < fps / 10;
                    let s = m.step(pulse.then_some(kick), 1.0 / fps as f64);
                    if s.beat {
                        assert_eq!(frame % period, 0, "удар опоздал");
                        hits += 1;
                    }
                }
                assert!(hits >= 9, "{fps} кадров/с, {bpm} ударов/мин: {hits}");
                for _ in 0..fps { m.step(None, 1.0 / fps as f64); }
                let first = m.step(Some(kick), 1.0 / fps as f64);
                assert!(!first.beat && first.loud < 0.05);
            }
        }
    }

    #[test]
    fn steady_music_sits_in_the_middle_and_quiet_moments_go_dark() {
        let mut m = Meter::default();
        let loud = band_power(&tone(1000.0, 0.4));
        let soft = band_power(&tone(1000.0, 0.1));
        let mut levels = vec![];
        for frame in 0..600 {
            // громко-тихо по очереди, как куплет: 0,25 с громко, 0,25 с тише
            let p = if (frame / 15) % 2 == 0 { loud } else { soft };
            let s = m.step(Some(p), 1.0 / 60.0);
            if frame > 300 {
                levels.push(s.bands[6]);
            }
        }
        let high = levels.iter().cloned().fold(0.0, f64::max);
        let low = levels.iter().cloned().fold(1.0, f64::min);
        let mean = levels.iter().sum::<f64>() / levels.len() as f64;
        assert!(high > 0.6 && high < 1.0, "пик {high}");
        assert!(low < 0.12, "в тихом месте полоса гаснет: {low}");
        assert!((0.25..0.65).contains(&mean), "в среднем — середина: {mean}");
    }

    #[test]
    fn quiet_treble_plays_as_much_as_loud_bass() {
        // как в настоящей музыке: верха на 45 дБ тише баса, но все полосы живут
        let mut m = Meter::default();
        let mut seed = 7u32;
        let mut wobble = [0.0; BANDS];
        let mut sums = [0.0; BANDS];
        let mut zero = [0usize; BANDS];
        for frame in 0..1200 {
            // каждая полоса меняет громкость раз в ~0,2 с, как ноты и удары
            if frame % 12 == 0 {
                for w in &mut wobble {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *w = (seed >> 8) as f64 / (1u32 << 24) as f64 * 14.0;
                }
            }
            let power: [f64; BANDS] = std::array::from_fn(|b| 10f64.powf((-20.0 - 4.0 * b as f64 - wobble[b]) / 10.0));
            let s = m.step(Some(power), 1.0 / 60.0);
            if frame > 300 {
                for b in 0..BANDS {
                    sums[b] += s.bands[b];
                    zero[b] += usize::from(s.bands[b] < 0.05);
                }
            }
        }
        let means = sums.map(|v| v / 900.0);
        for b in 0..BANDS {
            assert!((0.25..0.6).contains(&means[b]), "полоса {b}: в среднем {:.2}", means[b]);
            assert!(zero[b] > 20, "полоса {b} никогда не гаснет");
        }
    }

    #[test]
    fn quiet_night_volume_still_drives_the_lights() {
        // громкость 2 из 10: микс на ~35 дБ тише обычного
        let mut m = Meter::default();
        let loud = band_power(&tone(80.0, 0.012));
        let soft = band_power(&tone(80.0, 0.003));
        let mut lit = 0;
        let mut beats = 0;
        for frame in 0..600 {
            let s = m.step(Some(if frame % 30 < 6 { loud } else { soft }), 1.0 / 60.0);
            lit += usize::from(s.bands[0] > 0.3);
            beats += usize::from(s.beat);
        }
        assert!(lit > 60, "бас почти не горит: {lit}");
        assert!(beats >= 10, "удары не слышны: {beats}");
    }

    #[test]
    fn tone_follows_where_the_music_sounds() {
        let mut m = Meter::default();
        let mut s = Sound::default();
        for _ in 0..120 {
            s = m.step(Some(band_power(&tone(70.0, 0.4))), 1.0 / 60.0);
        }
        let low = s.tone;
        for _ in 0..120 {
            s = m.step(Some(band_power(&tone(7000.0, 0.4))), 1.0 / 60.0);
        }
        assert!(s.tone > low + 0.3, "{low} → {}", s.tone);
    }
}
