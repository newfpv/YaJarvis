//! Слова активации на колонке: встроенные («Джарвис» — openWakeWord/KWS) и обученные.
//! Если разным ассистентам назначены разные слова активации, все OWW-головы работают
//! параллельно поверх одного общего потока признаков `oww.bin`.

use crate::{fastcmd::norm_text, settings::Store, wake_profiles::DEFAULT_PHRASE};
use jarvis_dsp::{NearWake, Wake, WakeTuning, kws::Kws, oww::MultiOww};
use serde::Serialize;
use std::{
    collections::{BTreeSet, VecDeque},
    path::Path,
    sync::{Mutex, atomic::{AtomicBool, AtomicU32, Ordering}},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
pub struct WakeHit {
    pub key: String,
    pub phrase: String,
    pub profile_id: Option<String>,
    pub prob: f32,
    pub is_default: bool,
}

#[derive(Clone, Debug)]
struct WakeSlot {
    key: String,
    phrase: String,
    profile_id: Option<String>,
    is_default: bool,
}

/// Вторая модель «Джарвис» (openWakeWord) лучше слышит имя сквозь шум, но чаще ошибается на чужой
/// речи. Поэтому сама она не будит: нужно, чтобы и основная (KWS) хоть немного расслышала имя.
#[derive(Default)]
struct Backup {
    /// Часы детектора: сколько отсчётов прошло.
    now: u64,
    main_at: Option<u64>,
    /// Когда была уверена вторая модель и насколько.
    second: Option<(u64, f32)>,
    mute_until: u64,
    paused: bool,
}

impl Backup {
    /// Без имени основная модель почти всегда ниже: 4 ч чужой речи не дали ни одного совпадения.
    const MAIN_ENOUGH: f32 = 0.2;
    /// Основная модель узнаёт имя раньше: ей не нужно окно в 1,28 с.
    const MAIN_FOR: u64 = 16 * 640;
    const SECOND_FOR: u64 = 16 * 400;
    const MUTE: u64 = 16 * 1500;
    /// Ниже 0,9: «Проверять имя перед ответом» должно перепроверить такую активацию.
    const MAX_PROB: f32 = 0.89;

    /// Порог второй модели на ступень мягче её собственного: лишнее отсекает основная. Мягче шестой
    /// ступени не опускаем: имя находится почти не чаще, а похожие слова проходят.
    fn threshold(steps: [f32; 10], sensitivity: i64) -> f32 {
        steps[sensitivity.clamp(1, 5) as usize]
    }

    fn hear(&mut self, samples: usize, main: f32, second: f32, threshold: f32) -> Option<f32> {
        self.now += samples as u64;
        if self.now < self.mute_until {
            return None;
        }
        if main >= Self::MAIN_ENOUGH {
            self.main_at = Some(self.now);
        }
        if second >= threshold {
            self.second = Some((self.now, second));
        }
        let main_at = self.main_at.filter(|at| self.now - at <= Self::MAIN_FOR);
        let (_, prob) = self.second.filter(|(at, _)| self.now - at <= Self::SECOND_FOR)?;
        main_at?;
        self.mute();
        Some(prob.min(Self::MAX_PROB))
    }

    /// Слово уже сработало или только что закончился разговор: его хвост второй раз не будит.
    fn mute(&mut self) {
        self.main_at = None;
        self.second = None;
        self.mute_until = self.now + Self::MUTE;
    }
}

/// Сколько процессора берёт подстраховка. Не тянет колонка — выключаем её до перезапуска Джарвиса.
#[derive(Default)]
pub struct BackupLoad {
    since: Option<Instant>,
    last: Option<Instant>,
    spent: Duration,
    high: u8,
    percent: Option<u8>,
    off: bool,
    /// Записи прогоняем быстрее живого звука, там доля ничего не значит: меряем только микрофон.
    live: bool,
}

static BACKUP_LOAD: std::sync::Mutex<BackupLoad> = std::sync::Mutex::new(BackupLoad::new());

impl BackupLoad {
    const WINDOW: Duration = Duration::from_secs(20);
    /// Доля одного ядра. Выше неё три окна подряд — минуту — и выключаем.
    const LIMIT: u8 = 50;
    const WINDOWS: u8 = 3;

    const fn new() -> Self {
        Self { since: None, last: None, spent: Duration::ZERO, high: 0, percent: None, off: false, live: false }
    }

    /// Учесть работу над одним куском звука. Все детекторы считаются вместе: они делят один поток.
    fn add(&mut self, now: Instant, spent: Duration) {
        if !self.live { return; }
        // После паузы (шёл разговор) начинаем окно заново, иначе она занизит долю.
        if self.last.replace(now).is_none_or(|last| now.duration_since(last) > Duration::from_secs(1)) {
            self.since = Some(now);
            self.spent = Duration::ZERO;
            return;
        }
        self.spent += spent;
        let Some(wall) = self.since.map(|since| now.duration_since(since)).filter(|wall| *wall >= Self::WINDOW) else { return };
        let percent = (self.spent.as_secs_f64() / wall.as_secs_f64() * 100.0).round().min(255.0) as u8;
        self.percent = Some(percent);
        self.since = Some(now);
        self.spent = Duration::ZERO;
        self.high = if percent >= Self::LIMIT { self.high + 1 } else { 0 };
        if self.high >= Self::WINDOWS && !self.off {
            self.off = true;
            log::warn!("слово активации: вторая модель занимает {percent}% ядра, выключаю её до перезапуска");
        }
    }
}

/// Детектор слушает живой микрофон: с этого момента следим за нагрузкой.
pub fn watch_backup_load() {
    BACKUP_LOAD.lock().unwrap().live = true;
}

/// Для панели: доля ядра в процентах и выключена ли подстраховка из-за нагрузки.
pub fn backup_load() -> (Option<u8>, bool) {
    let load = BACKUP_LOAD.lock().unwrap();
    (load.percent, load.off)
}

pub struct Detector {
    backup: Option<Backup>,
    multi_oww: Option<(MultiOww, Vec<WakeSlot>)>,
    extra_kws: Vec<(Kws, WakeSlot)>,
    last_prob: f32,
    default_prob: f32,
    // ID of the selected wake model, distinct from the assistant's profile_id.
    training: Option<(String, String)>,
    near_wake: Option<NearWake>,
}

impl Detector {
    pub fn empty() -> Self {
        Self {
            backup: None,
            multi_oww: None,
            extra_kws: Vec::new(),
            last_prob: 0.0,
            default_prob: 0.0,
            training: None,
            near_wake: None,
        }
    }

    pub fn has_slots(&self) -> bool {
        self.multi_oww.as_ref().is_some_and(|(_, slots)| !slots.is_empty())
            || !self.extra_kws.is_empty()
    }

    /// Без второй модели: там, где нужна только уверенность основной.
    pub fn without_backup(mut self) -> Self {
        self.drop_backup();
        self
    }

    fn drop_backup(&mut self) {
        self.backup = None;
        if let Some((oww, slots)) = &mut self.multi_oww {
            oww.drop_backup();
            if slots.is_empty() {
                self.multi_oww = None;
            }
        }
    }

    /// Во время разговора вторая модель молчит: прервать ответ может только уверенно услышанное имя.
    pub fn pause_backup(&mut self, paused: bool) {
        if let Some(backup) = &mut self.backup
            && backup.paused != paused
        {
            backup.paused = paused;
            backup.mute();
            if let Some((oww, slots)) = &mut self.multi_oww
                && slots.is_empty()
            {
                oww.restart();
            }
        }
    }

    pub fn last_prob(&self) -> f32 {
        self.last_prob
    }

    pub fn training_score(&self) -> Option<(&str, &str, f32)> {
        let (id, key) = self.training.as_ref()?;
        if let Some((oww, slots)) = &self.multi_oww
            && let Some(i) = slots.iter().position(|s| s.key == *key)
        {
            return Some((id, key, oww.head_last_prob(i)));
        }
        let (kws, _) = self.extra_kws.iter().find(|(_, s)| s.key == *key)?;
        Some((id, key, kws.last_prob()))
    }

    /// Срабатывание основного слова, которое решили засчитать ниже обычного порога.
    pub fn default_hit(&self, prob: f32) -> Option<WakeHit> {
        let slots = self.multi_oww.iter().flat_map(|(_, slots)| slots).chain(self.extra_kws.iter().map(|(_, slot)| slot));
        slots.into_iter().find(|slot| slot.is_default).map(|slot| WakeHit {
            key: slot.key.clone(),
            phrase: slot.phrase.clone(),
            profile_id: slot.profile_id.clone(),
            prob,
            is_default: true,
        })
    }

    /// Основное слово слушает модель, обученная хозяином. Её уверенность в другой шкале: обычная речь даёт
    /// 0,3–0,7, а у штатной посторонние слова не выше 0,22. Пороги шёпота подобраны под штатную.
    pub fn own_model(&self) -> bool {
        self.multi_oww.iter().flat_map(|(_, slots)| slots).any(|slot| slot.is_default)
    }

    /// Насколько уверенно в последнем куске слышно основное слово.
    pub fn default_prob(&self) -> f32 {
        self.default_prob
    }

    /// Пороги основного слова для чувствительности 1–10 (только для чтения).
    pub fn default_thresholds(&self) -> Option<[f32; 10]> {
        if let Some((oww, slots)) = &self.multi_oww
            && let Some(idx) = slots.iter().position(|slot| slot.is_default)
        {
            return oww.head_thresholds(idx);
        }
        self.extra_kws.iter().find(|(_, slot)| slot.is_default).and_then(|(kws, _)| kws.thresholds())
    }

    pub fn reset(&mut self) {
        if let Some(backup) = &mut self.backup {
            backup.mute();
        }
        if let Some((oww, _)) = &mut self.multi_oww {
            oww.reset();
        }
        for (kws, _) in &mut self.extra_kws {
            kws.reset();
        }
    }

    pub fn feed(&mut self, pcm: &[i16]) -> Option<WakeHit> {
        self.feed_in(pcm, None)
    }

    pub fn feed_secondary(&mut self, pcm: &[i16], tuning: Option<WakeTuning>, raw_alsa: bool) -> Option<WakeHit> {
        for (kws, slot) in &mut self.extra_kws {
            if slot.is_default {
                kws.set_noise_reduction(raw_alsa);
            }
        }
        self.feed_in(pcm, tuning)
    }

    pub fn near_wake(&self) -> Option<NearWake> {
        self.near_wake
    }

    pub fn feed_in(&mut self, pcm: &[i16], tuning: Option<WakeTuning>) -> Option<WakeHit> {
        let mut oww_hit: Option<WakeHit> = None;
        let mut max_p = 0.0f32;
        let mut default_p = 0.0f32;
        self.near_wake = None;

        if self.backup.is_some() && BACKUP_LOAD.lock().unwrap().off {
            self.drop_backup();
        }
        let started = Instant::now();
        // Своих фраз на openWakeWord нет, а подстраховка на паузе — признаки не считаем.
        let idle = self.backup.as_ref().is_some_and(|b| b.paused);
        if let Some((oww, slots)) = self.multi_oww.as_mut().filter(|(_, slots)| !idle || !slots.is_empty()) {
            let default_slot = slots.iter().position(|slot| slot.is_default);
            let hit = match default_slot.zip(tuning) {
                Some(setting) => oww.feed_with_tuning(pcm, Some(setting)),
                None => oww.feed(pcm),
            };
            if let Some((idx, prob)) = hit
                && let Some(slot) = slots.get(idx)
            {
                oww_hit = Some(WakeHit {
                    key: slot.key.clone(),
                    phrase: slot.phrase.clone(),
                    profile_id: slot.profile_id.clone(),
                    prob,
                    is_default: slot.is_default,
                });
            }
            max_p = max_p.max(oww.last_prob());
            if let Some(idx) = default_slot {
                default_p = oww.head_last_prob(idx);
                self.near_wake = oww.head_near_wake(idx);
            }
            if self.backup.is_some() {
                BACKUP_LOAD.lock().unwrap().add(Instant::now(), started.elapsed());
            }
        }

        let mut kws_hit: Option<(usize, WakeHit)> = None;
        for (idx, (kws, slot)) in self.extra_kws.iter_mut().enumerate() {
            let hit = if slot.is_default {
                kws.feed_with_tuning(pcm, tuning)
            } else {
                kws.feed(pcm)
            };
            let lp = kws.last_prob();
            max_p = max_p.max(lp);
            if slot.is_default {
                default_p = default_p.max(lp);
                if let Some(score) = kws.near_wake() {
                    self.near_wake = Some(score);
                }
            }
            if hit {
                let wp = kws.wake_prob();
                if kws_hit.as_ref().is_none_or(|(_, prev)| wp > prev.prob) {
                    kws_hit = Some((
                        idx,
                        WakeHit {
                            key: slot.key.clone(),
                            phrase: slot.phrase.clone(),
                            profile_id: slot.profile_id.clone(),
                            prob: wp,
                            is_default: slot.is_default,
                        },
                    ));
                }
            }
        }

        self.last_prob = max_p;
        self.default_prob = default_p;

        let hit = self.settle(oww_hit, kws_hit);
        let Some(backup) = &mut self.backup else { return hit };
        if hit.is_some() {
            backup.mute();
            return hit;
        }
        let (oww, _) = self.multi_oww.as_ref().filter(|_| !backup.paused)?;
        let sensitivity = tuning.map_or_else(|| oww.sensitivity(), |t| t.sensitivity);
        let threshold = Backup::threshold(oww.backup_thresholds()?, sensitivity);
        let prob = backup.hear(pcm.len(), default_p, oww.backup_peak(), threshold)?;
        log::info!("слово активации: имя подтвердила вторая модель ({:.2}, основная {:.2})", prob, default_p);
        self.default_hit(prob)
    }

    /// Сработали две фразы сразу — остаётся та, что слышна увереннее.
    fn settle(&mut self, oww_hit: Option<WakeHit>, kws_hit: Option<(usize, WakeHit)>) -> Option<WakeHit> {
        match (oww_hit, kws_hit) {
            (Some(oh), Some((win_idx, kh))) => {
                if kh.prob > oh.prob {
                    if let Some((oww, _)) = &mut self.multi_oww {
                        oww.reset();
                    }
                    for (idx, (kws, _)) in self.extra_kws.iter_mut().enumerate() {
                        if idx != win_idx {
                            kws.reset();
                        }
                    }
                    Some(kh)
                } else {
                    for (kws, _) in &mut self.extra_kws {
                        kws.reset();
                    }
                    Some(oh)
                }
            }
            (Some(oh), None) => {
                for (kws, _) in &mut self.extra_kws {
                    kws.reset();
                }
                Some(oh)
            }
            (None, Some((win_idx, kh))) => {
                if let Some((oww, _)) = &mut self.multi_oww {
                    oww.reset();
                }
                for (idx, (kws, _)) in self.extra_kws.iter_mut().enumerate() {
                    if idx != win_idx {
                        kws.reset();
                    }
                }
                Some(kh)
            }
            (None, None) => None,
        }
    }
}

/// Ещё один такой же детектор — для шумоочищенного канала (BNR), который слушает и Алиса.
pub fn load_detector(data: &Path, store: &Store, training: bool) -> Detector {
    load(data, store, training).det
}

pub struct Loaded {
    pub det: Detector,
    pub ready: bool,
    pub phrase: String,
    pub phrases: Vec<String>,
    pub custom: bool,
}

fn load_builtin_jarvis(data: &Path, training: bool) -> (Vec<u8>, bool) {
    if training
        && let Ok(bin) = std::fs::read(data.join(crate::wake_profiles::TUNED_MODEL))
    {
        return (bin, true);
    }
    (crate::wake_profiles::BUILTIN_JARVIS.to_vec(), false)
}

fn is_oww_head(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OWWH") || bytes.starts_with(b"OWH2")
}

fn load(data: &Path, store: &Store, training: bool) -> Loaded {
    use crate::wake_profiles;
    let s = store.get();
    let sens = |store: &Store| {
        let s = store.clone();
        Box::new(move || s.wake_sensitivity()) as Box<dyn Fn() -> i64 + Send>
    };

    let bound_ids: BTreeSet<&str> = s
        .profiles
        .iter()
        .flat_map(|p| p.wake_words.iter())
        .filter_map(|w| w.strip_prefix("profile:"))
        .collect();
    let jarvis_owner = s.profile_for_wake("jarvis").map(|p| p.id);

    let mut entries: Vec<(WakeSlot, Vec<u8>)> = Vec::new();
    let mut primary_phrase = DEFAULT_PHRASE.to_string();
    let mut any_custom = false;
    let mut builtin_jarvis_loaded = false;
    let mut training_key = s.wake_profile.is_empty().then(|| "jarvis".to_string());

    if training && !s.wake_profile.is_empty() {
        match wake_profiles::get(data, &s.wake_profile) {
            Ok((phrase, bytes)) => {
                if norm_text(&phrase) == norm_text(DEFAULT_PHRASE) {
                    if jarvis_owner.is_some() {
                        entries.push((
                            WakeSlot {
                                key: "jarvis".into(),
                                phrase: DEFAULT_PHRASE.into(),
                                profile_id: jarvis_owner.clone(),
                                is_default: true,
                            },
                            bytes,
                        ));
                        any_custom = true;
                        builtin_jarvis_loaded = true;
                        training_key = Some("jarvis".into());
                    }
                } else if bound_ids.contains(s.wake_profile.as_str()) {
                    primary_phrase = phrase;
                    training_key = Some(format!("profile:{}", s.wake_profile));
                }
            }
            Err(error) => log::warn!("Слово активации: {error}. Загружаю штатную модель"),
        }
    }

    if !builtin_jarvis_loaded && jarvis_owner.is_some() {
        let (bytes, custom_tuned) = load_builtin_jarvis(data, training);
        any_custom |= custom_tuned;
        entries.push((
            WakeSlot {
                key: "jarvis".into(),
                phrase: DEFAULT_PHRASE.into(),
                profile_id: jarvis_owner,
                is_default: true,
            },
            bytes,
        ));
    }

    if training {
        for profile in &s.profiles {
            for word in &profile.wake_words {
                let Some(id) = word.strip_prefix("profile:") else {
                    continue;
                };
                match wake_profiles::get(data, id) {
                    Ok((phrase, bytes)) => {
                        any_custom = true;
                        entries.push((
                            WakeSlot {
                                key: word.clone(),
                                phrase,
                                profile_id: Some(profile.id.clone()),
                                is_default: false,
                            },
                            bytes,
                        ));
                    }
                    Err(error) => {
                        log::warn!("Слово активации ассистента «{}»: {error}", profile.name);
                    }
                }
            }
        }
    }

    let mut oww_slots: Vec<WakeSlot> = Vec::new();
    let mut oww_heads: Vec<Vec<u8>> = Vec::new();
    let mut extra_kws: Vec<(Kws, WakeSlot)> = Vec::new();

    for (slot, bytes) in entries {
        if is_oww_head(&bytes) {
            oww_slots.push(slot);
            oww_heads.push(bytes);
        } else {
            match Kws::load(&bytes, sens(store)) {
                Ok(det) => extra_kws.push((det, slot)),
                Err(error) => {
                    log::warn!("слово активации «{}»: {error}", slot.phrase);
                    if slot.is_default
                        && let Ok(det) = Kws::load(wake_profiles::BUILTIN_JARVIS, sens(store))
                    {
                        if training_key.as_ref() == Some(&slot.key) { training_key = None; }
                        extra_kws.push((det, slot));
                    }
                }
            }
        }
    }

    // Файл-выключатель на случай, если колонке не хватает процессора.
    let mut backup = extra_kws.iter().any(|(_, slot)| slot.is_default) && !data.join("no-wake-backup").exists();
    let multi_oww = if !oww_heads.is_empty() || backup {
        match std::fs::read(data.join("oww.bin")) {
            Ok(feat) => {
                let slices: Vec<&[u8]> = oww_heads.iter().map(Vec::as_slice).collect();
                let head = backup.then_some(wake_profiles::BACKUP_JARVIS);
                match MultiOww::load_with_backup(&feat, &slices, head, sens(store)) {
                    Ok(multi) => {
                        let oww_kb = (feat.len() + oww_heads.iter().map(Vec::len).sum::<usize>()) / 1024;
                        let mut labels: Vec<String> = oww_slots
                            .iter()
                            .map(|slot| match &slot.profile_id {
                                Some(pid) => format!("«{}» ({pid})", slot.phrase),
                                None => format!("«{}»", slot.phrase),
                            })
                            .collect();
                        if backup {
                            labels.push(format!("подстраховка для «{DEFAULT_PHRASE}»"));
                        }
                        log::info!(
                            "слово активации: openWakeWord загружен ({oww_kb} КБ): {}",
                            labels.join(", ")
                        );
                        Some((multi, oww_slots))
                    }
                    Err(error) => {
                        log::warn!("слово активации: openWakeWord: {error} — пробую wake.bin");
                        backup = false;
                        if let Some(def) = oww_slots.into_iter().find(|s| s.is_default)
                            && let Ok(det) = Kws::load(wake_profiles::BUILTIN_JARVIS, sens(store))
                        {
                            if training_key.as_ref() == Some(&def.key) { training_key = None; }
                            extra_kws.push((det, def));
                        }
                        None
                    }
                }
            }
            Err(error) => {
                if oww_slots.is_empty() {
                    log::warn!("слово активации: нет oww.bin ({error}) — «{DEFAULT_PHRASE}» без подстраховки");
                } else {
                    log::warn!("слово активации: нет oww.bin ({error}) — пробую wake.bin");
                }
                backup = false;
                if let Some(def) = oww_slots.into_iter().find(|s| s.is_default)
                    && let Ok(det) = Kws::load(wake_profiles::BUILTIN_JARVIS, sens(store))
                {
                    if training_key.as_ref() == Some(&def.key) { training_key = None; }
                    extra_kws.push((det, def));
                }
                None
            }
        }
    } else {
        None
    };

    if !extra_kws.is_empty() {
        let labels: Vec<String> = extra_kws.iter().map(|(_, slot)| format!("«{}»", slot.phrase)).collect();
        let tuned = training && data.join(wake_profiles::TUNED_MODEL).is_file();
        log::info!("слово активации: модель KWS загружена{}: {}", if tuned { " (дообученная)" } else { "" }, labels.join(", "));
    }
    let mut phrases: Vec<String> = Vec::new();
    if let Some((_, slots)) = &multi_oww {
        for slot in slots {
            if !phrases.contains(&slot.phrase) {
                phrases.push(slot.phrase.clone());
            }
        }
    }
    for (_, slot) in &extra_kws {
        if !phrases.contains(&slot.phrase) {
            if slot.is_default {
                phrases.insert(0, slot.phrase.clone());
            } else {
                phrases.push(slot.phrase.clone());
            }
        }
    }

    let det = Detector {
        backup: backup.then(Backup::default),
        multi_oww,
        extra_kws,
        last_prob: 0.0,
        default_prob: 0.0,
        training: training_key.map(|key| (s.wake_profile.clone(), key)),
        near_wake: None,
    };
    let ready = det.has_slots();
    Loaded {
        det,
        ready,
        phrase: primary_phrase,
        phrases,
        custom: any_custom,
    }
}

/// Проверка на колонке без микрофона: прогнать WAV (16 кГц моно) через модель и замерить скорость.
pub fn check_file(data: &Path, wav: &Path, store: &Store) -> Result<(), String> {
    let raw = std::fs::read(wav).map_err(|e| e.to_string())?;
    let pcm: Vec<i16> = if raw.len() > 44 && &raw[..4] == b"RIFF" {
        raw[44..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect()
    } else {
        raw.chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect()
    };
    let mut w = load(data, store, true);
    let t0 = std::time::Instant::now();
    let mut hits = vec![];
    let mut peak = 0f32;
    for (i, chunk) in pcm.chunks(160).enumerate() {
        if let Some(hit) = w.det.feed(chunk) {
            hits.push(format!("{} {:.2} с ({:.2})", hit.phrase, i as f64 * 0.01, hit.prob));
        }
        peak = peak.max(w.det.last_prob());
    }
    let el = t0.elapsed();
    let secs = pcm.len() as f64 / 16000.0;
    println!(
        "{:.1} с звука за {:?} ({:.1}% реального времени), пик {:.3}, срабатываний {}: {}",
        secs,
        el,
        100.0 * el.as_secs_f64() / secs,
        peak,
        hits.len(),
        hits.join(", ")
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeCondition {
    Quiet,
    Music,
    Reply,
}

impl WakeCondition {
    pub fn sensitivity(self, store: &Store) -> Option<i64> {
        let value = match self {
            Self::Quiet => 0,
            Self::Music => store.wake_sensitivity_music(),
            Self::Reply => store.wake_sensitivity_reply(),
        };
        (value != 0).then(|| value.clamp(1, 10))
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct WakePeak {
    pub at_ms: i64,
    pub prob: f32,
    pub threshold: f32,
    pub condition: WakeCondition,
    pub bnr: bool,
}

#[derive(Default)]
pub struct WakeTrace {
    pending: Option<(Instant, WakePeak)>,
    ignore_until: Option<Instant>,
}

impl WakeTrace {
    pub fn observe(
        &mut self,
        now: Instant,
        condition: WakeCondition,
        hit: bool,
        main: Option<NearWake>,
        bnr: Option<NearWake>,
    ) -> Option<WakePeak> {
        if hit {
            self.pending = None;
            self.ignore_until = Some(now + Duration::from_millis(650));
            return None;
        }
        if self.ignore_until.is_some_and(|until| now < until) {
            return None;
        }
        let best = main.into_iter().map(|score| (score, false))
            .chain(bnr.map(|score| (score, true)))
            .max_by(|a, b| a.0.prob.total_cmp(&b.0.prob));
        if let Some((score, bnr)) = best
            && self.pending.is_none_or(|(_, peak)| score.prob > peak.prob)
        {
            let peak = WakePeak {
                at_ms: jiff::Timestamp::now().as_millisecond(),
                prob: score.prob,
                threshold: score.threshold,
                condition,
                bnr,
            };
            let started = self.pending.map_or(now, |(started, _)| started);
            self.pending = Some((started, peak));
        }
        // Даём слову закончиться и второму каналу сработать.
        if self.pending.is_some_and(|(started, _)| now.duration_since(started) >= Duration::from_millis(400)) {
            self.ignore_until = Some(now + Duration::from_secs(2));
            return self.pending.take().map(|(_, peak)| peak);
        }
        None
    }
}

/// Имя почти узнали, но ни один канал до порога не дотянул: наибольшая уверенность за попытку по каналам
/// (основной, с подавлением фона, усиленный).
#[derive(Default)]
pub struct Misses {
    armed: Option<(String, usize)>,
    best: Option<(Instant, [f32; 3])>,
    ignore_until: Option<Instant>,
}

impl Misses {
    /// Ниже этого похожи и посторонние слова. В усиленном канале уверенность выше у всех слов.
    const WORTH: [f32; 3] = [0.25, 0.25, 0.5];

    /// Не отправляем трёхсекундный буфер, накопленный до согласия или для другого профиля.
    pub fn ready(&mut self, profile: &str, samples: usize) -> bool {
        if self.armed.as_ref().is_none_or(|(id, _)| id != profile) {
            *self = Self { armed: Some((profile.to_owned(), 0)), ..Default::default() };
        }
        let (_, recorded) = self.armed.as_mut().unwrap();
        *recorded = recorded.saturating_add(samples);
        *recorded >= 3 * 16_000
    }

    /// Отдаёт попытку, когда слово кончилось и другим каналам хватило времени сработать.
    pub fn observe(&mut self, now: Instant, probs: [f32; 3], woke: bool) -> Option<[f32; 3]> {
        if woke {
            self.best = None;
            self.ignore_until = Some(now + Duration::from_secs(1));
        }
        if self.ignore_until.is_some_and(|until| now < until) {
            return None;
        }
        let worth = probs.iter().zip(Self::WORTH).any(|(prob, worth)| *prob >= worth);
        if worth || self.best.is_some() {
            let (_, best) = self.best.get_or_insert((now, [0.0; 3]));
            best.iter_mut().zip(probs).for_each(|(best, prob)| *best = best.max(prob));
        }
        let (_, best) = self.best.filter(|(since, _)| !worth && now.duration_since(*since) >= Duration::from_millis(600))?;
        self.best = None;
        self.ignore_until = Some(now + Duration::from_secs(2));
        Some(best)
    }
}

/// Сомнительное имя проверяет Gemini (`wake_cloud_check`, выключено). Каждая проверка — сессия и звук
/// из комнаты, поэтому после пустой следующая нескоро.
#[derive(Default)]
pub struct Doubt {
    until: Option<Instant>,
    /// Сколько проверок подряд оказались зря.
    strikes: u32,
}

impl Doubt {
    /// Настоящий зов издалека на двух колонках давал 0,56–0,64. Чужой разговор обычно до 0,22, но бывало и 0,73:
    /// поэтому порог только открывает проверку, а решает расшифровка.
    const ENOUGH: [f32; 3] = [0.45, 0.45, 0.8];

    /// Стоит ли спросить. До ответа считаем, что зря: следующая проверка через 30 с, дальше реже, до раза в 10 минут.
    pub fn ask(&mut self, now: Instant, best: [f32; 3]) -> bool {
        if !best.iter().zip(Self::ENOUGH).any(|(prob, enough)| *prob >= enough) || self.until.is_some_and(|until| now < until) {
            return false;
        }
        self.until = Some(now + Duration::from_secs((30 << self.strikes.min(5)).min(600)));
        self.strikes += 1;
        true
    }

    /// Звали действительно нас.
    pub fn confirmed(&mut self) {
        *self = Self::default();
    }
}

/// Состояние слова для панели; сам детектор крутится в цикле движка разговора.
pub struct Listener {
    pub ready: AtomicBool,
    pub last_prob: AtomicU32,
    pub secondary_prob: AtomicU32,
    reload: AtomicBool,
    training: AtomicBool,
    loaded_custom: AtomicBool,
    phrase: std::sync::RwLock<String>,
    phrases: std::sync::RwLock<Vec<String>>,
    peaks: Mutex<VecDeque<WakePeak>>,
}

impl Listener {
    pub fn new(data: &Path, store: &Store, training: bool) -> (std::sync::Arc<Listener>, Detector) {
        let w = load(data, store, training);
        let me = std::sync::Arc::new(Listener {
            ready: w.ready.into(),
            last_prob: 0.into(),
            secondary_prob: 0.into(),
            reload: false.into(),
            training: training.into(),
            loaded_custom: w.custom.into(),
            phrase: w.phrase.into(),
            phrases: w.phrases.into(),
            peaks: Mutex::new(VecDeque::new()),
        });
        (me, w.det)
    }
    pub fn phrase(&self) -> String {
        self.phrase.read().unwrap().clone()
    }
    pub fn phrases(&self) -> Vec<String> {
        self.phrases.read().unwrap().clone()
    }
    pub fn record_peak(&self, peak: WakePeak) {
        log::info!(
            "Джарвис: пик ниже порога ({:.3}/{:.3}, {:?}, {})",
            peak.prob, peak.threshold, peak.condition, if peak.bnr { "BNR" } else { "основной" },
        );
        let mut peaks = self.peaks.lock().unwrap();
        if peaks.len() == 32 {
            peaks.pop_back();
        }
        peaks.push_front(peak);
    }
    pub fn peaks(&self) -> Vec<WakePeak> {
        self.peaks.lock().unwrap().iter().copied().collect()
    }
    pub fn request_reload(&self) {
        self.reload.store(true, Ordering::Release);
    }
    pub fn take_reload(&self, data: &Path, store: &Store, training: bool) -> Option<Detector> {
        let forced = self.reload.swap(false, Ordering::AcqRel);
        let changed = self.training.swap(training, Ordering::Relaxed) != training;
        if !forced && !changed {
            return None;
        }
        if !forced {
            let had_custom = self.loaded_custom.load(Ordering::Acquire);
            let wants_custom = training
                && (store.with(|s| {
                    !s.wake_profile.is_empty()
                        || s.profiles
                            .iter()
                            .any(|p| p.wake_words.iter().any(|w| w.starts_with("profile:")))
                }) || data.join(crate::wake_profiles::TUNED_MODEL).is_file());
            if !had_custom && !wants_custom {
                return None;
            }
        }
        let loaded = load(data, store, training);
        *self.phrase.write().unwrap() = loaded.phrase;
        *self.phrases.write().unwrap() = loaded.phrases;
        self.loaded_custom.store(loaded.custom, Ordering::Release);
        self.ready.store(loaded.ready, Ordering::Release);
        self.last_prob.store(0, Ordering::Relaxed);
        Some(loaded.det)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_doubtful_name_is_checked_less_often_after_false_ones() {
        let now = Instant::now();
        let at = |s| now + Duration::from_secs(s);
        let mut d = Doubt::default();
        assert!(!d.ask(at(0), [0.3, 0.44, 0.79]), "ни один канал не дотянул");
        assert!(d.ask(at(0), [0.5, 0.1, 0.0]));
        assert!(!d.ask(at(20), [0.6; 3]));
        assert!(d.ask(at(31), [0.1, 0.1, 0.85]));
        assert!(!d.ask(at(80), [0.6; 3]), "две зря подряд: пауза минута");
        assert!(d.ask(at(92), [0.6; 3]));
        d.confirmed();
        assert!(d.ask(at(93), [0.6; 3]), "нас звали: снова слушаем внимательно");
        for _ in 0..40 { d.until = None; assert!(d.ask(at(100), [0.6; 3])); }
        assert_eq!(d.until, Some(at(700)), "реже раза в 10 минут не бывает");
    }

    #[test]
    fn consent_requires_a_fresh_ring_and_a_continuous_profile() {
        let t = Instant::now();
        let mut m = Misses::default();
        assert!(!m.ready("a", 47_999));
        assert!(m.ready("a", 1));
        m.observe(t + Duration::from_secs(3), [0.7; 3], false);
        assert!(!m.ready("b", 47_999));
        assert!(m.ready("b", 1));
        assert!(m.observe(t + Duration::from_secs(7), [0.; 3], false).is_none());
    }

    #[test]
    fn a_missed_name_is_reported_once_with_every_channel() {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut m = Misses::default();
        assert_eq!(m.observe(at(0), [0.1, 0.1, 0.4], false), None, "посторонний звук");
        assert_eq!(m.observe(at(100), [0.3, 0.1, 0.2], false), None);
        assert_eq!(m.observe(at(300), [0.2, 0.4, 0.7], false), None, "слово ещё звучит");
        assert_eq!(m.observe(at(800), [0.0; 3], false), Some([0.3, 0.4, 0.7]));
        assert_eq!(m.observe(at(900), [0.4; 3], false), None, "сразу второй раз о том же не сообщаем");
        // Имя сработало: проверять нечего.
        let mut m = Misses::default();
        m.observe(at(0), [0.4; 3], false);
        assert_eq!(m.observe(at(200), [0.9; 3], true), None);
        assert_eq!(m.observe(at(1000), [0.0; 3], false), None);
    }

    #[test]
    fn near_wake_waits_for_both_channels_and_reports_one_peak() {
        let mut trace = WakeTrace::default();
        let now = Instant::now();
        let mode = WakeCondition::Music;
        let main = Some(NearWake { prob: 0.73, threshold: 0.80 });
        let bnr = Some(NearWake { prob: 0.77, threshold: 0.80 });
        let at = |ms| now + Duration::from_millis(ms);

        assert!(trace.observe(at(0), mode, false, main, None).is_none());
        assert!(trace.observe(at(80), mode, true, None, bnr).is_none());
        assert!(trace.observe(at(500), mode, false, None, None).is_none());

        assert!(trace.observe(at(1000), mode, false, main, None).is_none());
        assert!(trace.observe(at(1080), mode, false, main, bnr).is_none());
        let peak = trace.observe(at(1400), mode, false, None, None).unwrap();
        assert!(peak.bnr);
        assert_eq!((peak.prob, peak.threshold), (0.77, 0.80));
        assert!(trace.observe(at(1450), mode, false, main, None).is_none());
        assert!(trace.observe(at(2000), mode, false, None, None).is_none());
    }

    #[test]
    fn backup_wakes_only_when_both_models_hear_the_name() {
        const MS: usize = 16;
        const LIMIT: f32 = 0.766;
        let quiet = |b: &mut Backup, ms: usize| assert_eq!(b.hear(ms * MS, 0.0, 0.0, LIMIT), None);

        let mut b = Backup::default();
        assert_eq!(b.hear(80 * MS, 0.0, 0.99, LIMIT), None, "вторая модель одна не будит");
        quiet(&mut b, 700);
        assert_eq!(b.hear(80 * MS, 0.25, 0.0, LIMIT), None);
        quiet(&mut b, 300);
        assert_eq!(b.hear(80 * MS, 0.0, 0.99, LIMIT), Some(Backup::MAX_PROB));
        assert_eq!(b.hear(80 * MS, 0.3, 0.99, LIMIT), None, "то же слово второй раз не будит");
        quiet(&mut b, 1500);
        assert_eq!(b.hear(80 * MS, 0.3, 0.8, LIMIT), Some(0.8));

        let mut b = Backup::default();
        assert_eq!(b.hear(80 * MS, 0.3, 0.0, LIMIT), None);
        quiet(&mut b, 700);
        assert_eq!(b.hear(80 * MS, 0.0, 0.99, LIMIT), None, "основная слышала похожее слишком давно");
        assert_eq!(Backup::default().hear(80 * MS, 0.3, 0.7, LIMIT), None);
    }

    #[test]
    fn backup_threshold_follows_sensitivity_and_stops_at_the_sixth_step() {
        let steps = std::array::from_fn(|i| 1.0 - i as f32 * 0.1);
        assert_eq!(Backup::threshold(steps, 1), steps[1]);
        assert_eq!(Backup::threshold(steps, 5), steps[5]);
        assert_eq!(Backup::threshold(steps, 10), steps[5]);
    }

    #[test]
    fn backup_switches_itself_off_after_a_minute_of_heavy_load() {
        let t0 = Instant::now();
        let run = |load: &mut BackupLoad, from: u64, seconds: u64, spent_ms: u64| {
            for i in 0..seconds * 10 {
                load.add(t0 + Duration::from_millis(from * 1000 + i * 100), Duration::from_millis(spent_ms));
            }
        };
        let mut recorded = BackupLoad::new();
        run(&mut recorded, 0, 120, 100);
        assert!(!recorded.off && recorded.percent.is_none(), "запись быстрее живого звука не считаем");

        let live = || BackupLoad { live: true, ..BackupLoad::new() };
        let mut light = live();
        run(&mut light, 0, 300, 20);
        assert_eq!((light.percent, light.off), (Some(20), false));

        let mut short = live();
        run(&mut short, 0, 45, 80);
        run(&mut short, 45, 60, 10);
        run(&mut short, 105, 45, 80);
        assert!(!short.off, "всплеск короче минуты");

        let mut heavy = live();
        run(&mut heavy, 0, 50, 70);
        assert!(!heavy.off);
        run(&mut heavy, 50, 20, 70);
        assert!(heavy.off);

        let mut paused = live();
        run(&mut paused, 0, 10, 40);
        run(&mut paused, 300, 25, 40);
        assert_eq!(paused.percent, Some(40), "пауза не занижает долю");
    }

    #[test]
    fn backup_is_paused_dropped_and_switched_off() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = std::env::temp_dir().join(format!("jarvis-wake-backup-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        assert!(load_detector(&dir, &store, false).backup.is_none(), "нет oww.bin — работает одна основная");

        std::fs::copy(root.join("models/oww.bin"), dir.join("oww.bin")).unwrap();
        let mut det = load_detector(&dir, &store, false);
        assert!(det.has_slots() && det.default_thresholds().is_some());
        assert!((0..30).all(|_| det.feed(&[0; 1280]).is_none()));
        assert!(det.multi_oww.as_ref().unwrap().0.backup_peak() > 0.0);
        det.pause_backup(true);
        det.feed(&[0; 1280]);
        assert_eq!(det.multi_oww.as_ref().unwrap().0.backup_peak(), 0.0);

        let det = det.without_backup();
        assert!(det.backup.is_none() && det.multi_oww.is_none() && det.has_slots());

        std::fs::write(dir.join("no-wake-backup"), b"").unwrap();
        let det = load_detector(&dir, &store, false);
        assert!(det.backup.is_none() && det.multi_oww.is_none() && det.has_slots());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_thresholds_come_from_the_main_word_model() {
        assert!(Detector::empty().default_thresholds().is_none());
        let dir = std::env::temp_dir().join(format!("jarvis-wake-thresholds-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let det = load_detector(&dir, &store, false);
        let builtin = Kws::load(crate::wake_profiles::BUILTIN_JARVIS, Box::new(|| 5)).unwrap();
        assert_eq!(det.default_thresholds(), builtin.thresholds());
        assert!(det.default_thresholds().is_some());
        store
            .update(|s| {
                s.profiles[0].wake_words = vec!["alice".into()];
                Ok::<(), std::io::Error>(())
            })
            .unwrap();
        assert!(load_detector(&dir, &store, false).default_thresholds().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn training_toggle_without_custom_model_does_not_reload_default_detector() {
        let dir = std::env::temp_dir().join(format!("jarvis-wake-noreload-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        let (listener, _) = Listener::new(&dir, &store, false);
        assert!(listener.take_reload(&dir, &store, true).is_none());
        assert!(listener.take_reload(&dir, &store, false).is_none());
        listener.request_reload();
        assert!(listener.take_reload(&dir, &store, true).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn core_update_uses_embedded_jarvis_and_preserves_user_files() {
        use crate::wake_profiles::{BUILTIN_JARVIS, TUNED_MODEL, sync_builtin};
        use std::fs;
        let dir = std::env::temp_dir().join(format!("jarvis-wake-core-{}", crate::settings::rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("settings.json")).unwrap();
        sync_builtin(&dir).unwrap();
        assert_eq!(fs::read(dir.join("wake.bin")).unwrap(), BUILTIN_JARVIS);
        fs::write(dir.join("wake.bin"), b"local copy").unwrap();
        sync_builtin(&dir).unwrap();
        assert_eq!(fs::read(dir.join("wake.bin")).unwrap(), b"local copy");
        let tuned = dir.join(TUNED_MODEL);
        fs::create_dir_all(tuned.parent().unwrap()).unwrap();
        fs::write(&tuned, b"broken").unwrap();
        assert_eq!(load_builtin_jarvis(&dir, false), (BUILTIN_JARVIS.to_vec(), false));
        assert_eq!(load(&dir, &store, true).det.extra_kws.len(), 1);
        let mut custom = BUILTIN_JARVIS.to_vec();
        *custom.last_mut().unwrap() ^= 1;
        fs::write(&tuned, &custom).unwrap();
        assert_eq!(load_builtin_jarvis(&dir, true), (custom, true));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn multi_profile_oww_loads_default_and_bound_custom_heads_together() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();

        let dir = std::env::temp_dir().join(format!("jarvis-wake-multi-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("oww.bin"), &feat).unwrap();
        std::fs::write(dir.join("wake_oww.bin"), &head).unwrap();

        let store = Store::open(dir.join("settings.json")).unwrap();
        let saved = crate::wake_profiles::save(&dir, "Орион", &head, &store).unwrap();
        store
            .update(|s| {
                s.profiles[0].wake_words = vec!["jarvis".into()];
                s.profiles.push(crate::settings::Profile {
                    id: "p2".into(),
                    name: "Орион AI".into(),
                    wake_words: vec![format!("profile:{}", saved.id)],
                    ..Default::default()
                });
                Ok::<(), std::io::Error>(())
            })
            .unwrap();

        // An older bundle still has both OWW files. Its stock head must not take over.
        let (listener, mixed) = Listener::new(&dir, &store, true);
        assert_eq!(mixed.extra_kws.len(), 1);
        assert_eq!(mixed.extra_kws[0].1.profile_id.as_deref(), Some("p1"));
        // Своя модель здесь только у второго ассистента, «Джарвиса» слушает штатная.
        assert!(!mixed.own_model());
        let (_, slots) = mixed.multi_oww.unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].profile_id.as_deref(), Some("p2"));
        assert_eq!(listener.phrases(), vec![DEFAULT_PHRASE.to_string(), "Орион".to_string()]);
        // A bound word and Jarvis are both listening, but only one supplies training audio.
        crate::wake_profiles::select(&dir, &saved.id, &store).unwrap();
        let (_, mut selected) = Listener::new(&dir, &store, true);
        for _ in 0..30 {
            selected.feed(&[0; 1280]);
        }
        let (id, key, score) = selected.training_score().unwrap();
        assert_eq!(id, saved.id);
        assert_eq!(key, format!("profile:{}", saved.id));
        assert_eq!(score, selected.multi_oww.as_ref().unwrap().0.head_last_prob(0));
        // Explicitly selected OWW heads still work together.
        let chosen = crate::wake_profiles::save(&dir, DEFAULT_PHRASE, &head, &store).unwrap();
        crate::wake_profiles::select(&dir, &chosen.id, &store).unwrap();
        let (listener, mut det) = Listener::new(&dir, &store, true);
        assert!(listener.ready.load(Ordering::Relaxed));
        assert_eq!(listener.phrase(), DEFAULT_PHRASE);
        assert_eq!(listener.phrases(), vec![DEFAULT_PHRASE.to_string(), "Орион".to_string()]);
        let (_, slots) = det.multi_oww.as_ref().unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].profile_id.as_deref(), Some("p1"));
        assert!(slots[0].is_default);
        assert!(det.own_model());
        assert_eq!(det.training_score().unwrap().0, chosen.id);
        assert_eq!(det.training_score().unwrap().1, "jarvis");
        assert_eq!(slots[1].profile_id.as_deref(), Some("p2"));
        assert!(!slots[1].is_default);
        assert!(det.feed(&vec![0i16; 1280]).is_none());

        // When training plugin turns off, custom profile head unloads and default remains
        let stock = listener.take_reload(&dir, &store, false).unwrap();
        assert_eq!(stock.extra_kws.len(), 1);
        assert!(stock.multi_oww.as_ref().unwrap().1.is_empty(), "осталась только подстраховка");
        assert!(stock.backup.is_some());
        assert!(!stock.own_model());
        assert_eq!(listener.phrases(), vec![DEFAULT_PHRASE.to_string()]);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oww_without_jarvis_owner_skips_builtin_jarvis() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();

        let dir = std::env::temp_dir().join(format!("jarvis-wake-nojarvis-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("oww.bin"), &feat).unwrap();
        std::fs::write(dir.join("wake_oww.bin"), &head).unwrap();

        let store = Store::open(dir.join("settings.json")).unwrap();
        let saved = crate::wake_profiles::save(&dir, "Орион", &head, &store).unwrap();
        store
            .update(|s| {
                s.profiles[0].wake_words = vec!["alice".into()];
                s.profiles.push(crate::settings::Profile {
                    id: "p2".into(),
                    name: "Орион AI".into(),
                    wake_words: vec![format!("profile:{}", saved.id)],
                    ..Default::default()
                });
                Ok::<(), std::io::Error>(())
            })
            .unwrap();

        let (listener, det) = Listener::new(&dir, &store, true);
        assert!(listener.ready.load(Ordering::Relaxed));
        assert_eq!(listener.phrases(), vec!["Орион".to_string()]);
        let (_, slots) = det.multi_oww.as_ref().unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].profile_id.as_deref(), Some("p2"));

        store
            .update(|s| {
                s.profiles[1].wake_words = vec!["yandex".into()];
                Ok::<(), std::io::Error>(())
            })
            .unwrap();
        listener.request_reload();
        let _ = listener.take_reload(&dir, &store, true).unwrap();
        assert!(!listener.ready.load(Ordering::Relaxed));
        assert!(listener.phrases().is_empty());

        std::fs::remove_dir_all(dir).unwrap();
    }
}
