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

pub struct Detector {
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
    /// 0,3–0,7 (Мини 2, 31.12), а у штатной посторонние слова не выше 0,22. Поэтому пороги ниже обычного,
    /// подобранные под штатную (шёпот, «почти услышал», проверка у ИИ), к ней не подходят: хватит её собственного.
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

        if let Some((oww, slots)) = &mut self.multi_oww {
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

    let multi_oww = if !oww_heads.is_empty() {
        match std::fs::read(data.join("oww.bin")) {
            Ok(feat) => {
                let slices: Vec<&[u8]> = oww_heads.iter().map(Vec::as_slice).collect();
                match MultiOww::load(&feat, &slices, sens(store)) {
                    Ok(multi) => {
                        let oww_kb = (feat.len() + oww_heads.iter().map(Vec::len).sum::<usize>()) / 1024;
                        let labels: Vec<String> = oww_slots
                            .iter()
                            .map(|slot| match &slot.profile_id {
                                Some(pid) => format!("«{}» ({pid})", slot.phrase),
                                None => format!("«{}»", slot.phrase),
                            })
                            .collect();
                        log::info!(
                            "слово активации: openWakeWord загружен ({oww_kb} КБ): {}",
                            labels.join(", ")
                        );
                        Some((multi, oww_slots))
                    }
                    Err(error) => {
                        log::warn!("слово активации: openWakeWord: {error} — пробую wake.bin");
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
                log::warn!("слово активации: нет oww.bin ({error}) — пробую wake.bin");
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

/// Имя почти узнали, но ни один канал не дотянул: наибольшая уверенность за попытку по каналам
/// (основной, с подавлением фона, усиленный). Без этого в журнале не видно, что человека не услышали.
#[derive(Default)]
pub struct Misses {
    best: Option<(Instant, [f32; 3])>,
    ignore_until: Option<Instant>,
}

impl Misses {
    /// Ниже этого похожи и посторонние слова. В усиленном канале уверенность выше у всех слов.
    const WORTH: [f32; 3] = [0.25, 0.25, 0.5];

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
        // Слово кончилось, и другим каналам хватило времени сработать.
        let (_, best) = self.best.filter(|(since, _)| !worth && now.duration_since(*since) >= Duration::from_millis(600))?;
        self.best = None;
        self.ignore_until = Some(now + Duration::from_secs(2));
        Some(best)
    }
}

/// Вторая ступень, как у Алисы: она засчитывает имя с 0,44, а сомнительное проверяет на сервере.
/// Наш порог вдвое выше, и далёкий голос до него не дотягивает. Здесь проверяет модель: слышит всю
/// фразу и молча заканчивает разговор, если звали не её.
#[derive(Default)]
pub struct Doubt {
    /// У голоса и у шёпота паузы свои: ложный шёпот не должен глушить настоящий зов издалека.
    until: [Option<Instant>; 2],
    /// Сколько проверок подряд оказались зря.
    strikes: [u32; 2],
    asked: Option<Instant>,
    /// Когда имя после тишины засчитали без проверки.
    trusted: Option<Instant>,
}

impl Doubt {
    /// Имя, до порога не дотянувшее, модель проверяет только с такой чувствительности: кто поставил ниже, просит срабатывать реже.
    pub const FROM_SENSITIVITY: i64 = 5;
    /// Чужой разговор в комнате поднимает уверенность не выше 0,22, другие слова шёпотом — до 0,17.
    const ENOUGH: [f32; 3] = [0.45, 0.45, 0.8];

    /// Стоит ли спросить модель. До ответа считаем, что зря: следующая проверка через 30 с, дальше реже.
    pub fn ask(&mut self, now: Instant, best: [f32; 3]) -> bool {
        best.iter().zip(Self::ENOUGH).any(|(prob, enough)| *prob >= enough) && self.allow(now, 0)
    }

    /// Имя услышал только усиленный микрофон, пусть и с полной уверенностью: усиление поднимает её
    /// у любых слов, поэтому решает модель. Пауза общая с остальными проверками голоса.
    pub fn ask_far(&mut self, now: Instant) -> bool {
        self.allow(now, 0)
    }

    /// То же для шёпота: его уверенность проверили по своему порогу.
    pub fn ask_whispered(&mut self, now: Instant) -> bool {
        self.allow(now, 1)
    }

    fn allow(&mut self, now: Instant, how: usize) -> bool {
        if self.until[how].is_some_and(|until| now < until) {
            return false;
        }
        self.until[how] = Some(now + Duration::from_secs((30 << self.strikes[how].min(5)).min(600)));
        self.strikes[how] += 1;
        self.asked = Some(now);
        true
    }

    /// Начинающийся разговор — проверка? Не начался сразу (звонок, будильник) — вопрос снят.
    pub fn take(&mut self, now: Instant) -> bool {
        self.asked.take().is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(1))
    }

    /// Имя чуть ниже порога после тишины засчитываем без проверки. Но не во время паузы после зряшных
    /// срабатываний: телевизор или разговор о Джарвисе не должны будить колонку раз за разом.
    pub fn trust(&mut self, now: Instant) -> bool {
        if self.until[0].is_some_and(|until| now < until) {
            return false;
        }
        self.trusted = Some(now);
        true
    }

    /// Начинающийся разговор открыт таким именем? Не начался сразу — вопрос снят, как у `take`.
    pub fn take_trusted(&mut self, now: Instant) -> bool {
        self.trusted.take().is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(1))
    }

    /// Разговор, открытый именем без проверки, кончился впустую: считаем как зряшную проверку.
    /// Вернёт, сколько секунд такие имена теперь не засчитываются.
    pub fn wasted(&mut self, now: Instant) -> u64 {
        let pause = (30 << self.strikes[0].min(5)).min(600);
        self.until[0] = Some(now + Duration::from_secs(pause));
        self.strikes[0] += 1;
        pause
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
        assert!(d.take(at(0)) && !d.take(at(0)), "проверка — только этот разговор");
        assert!(!d.ask(at(20), [0.6; 3]));
        assert!(d.ask(at(31), [0.1, 0.1, 0.85]));
        assert!(!d.take(at(40)), "тот разговор так и не начался");
        assert!(!d.ask(at(80), [0.6; 3]), "две зря подряд: пауза минута");
        assert!(d.ask(at(92), [0.6; 3]));
        d.confirmed();
        assert!(d.ask(at(93), [0.6; 3]), "нас звали: снова слушаем внимательно");
        for _ in 0..40 { d.until[0] = None; assert!(d.ask(at(100), [0.6; 3])); }
        assert_eq!(d.until[0], Some(at(700)), "реже раза в 10 минут не бывает");
        assert!(d.ask_whispered(at(101)) && !d.ask_whispered(at(102)), "у шёпота пауза своя");
    }

    #[test]
    fn a_name_trusted_without_check_is_known_only_to_its_own_talk() {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut d = Doubt::default();
        assert!(d.trust(at(0)));
        assert!(!d.take(at(100)), "это не сомнительный разговор");
        assert!(d.take_trusted(at(100)) && !d.take_trusted(at(100)));
        assert!(d.trust(at(0)));
        assert!(!d.take_trusted(at(1500)), "разговор так и не начался");
        assert!(d.ask(at(1600), [0.6; 3]), "пауза проверок не тронута");
    }

    #[test]
    fn a_wasted_trusted_name_is_not_trusted_again_at_once() {
        let now = Instant::now();
        let at = |s| now + Duration::from_secs(s);
        let mut d = Doubt::default();
        // Телевизор: имя после паузы открыло разговор, а спросить никто ничего не спросил.
        assert!(d.trust(at(0)) && d.take_trusted(at(0)));
        assert_eq!(d.wasted(at(5)), 30);
        assert!(!d.trust(at(20)), "полминуты такие имена не засчитываются");
        assert!(!d.ask(at(20), [0.85; 3]), "и модель в это время не спрашиваем");
        assert!(d.trust(at(36)) && d.take_trusted(at(36)));
        assert_eq!(d.wasted(at(40)), 60, "снова зря — пауза вдвое дольше");
        assert!(!d.trust(at(90)) && d.trust(at(101)));
        // Настоящий разговор возвращает всё как было.
        d.confirmed();
        assert!(d.trust(at(102)));
        assert_eq!(d.wasted(at(103)), 30);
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
        assert_eq!(m.observe(at(900), [0.4; 3], false), None, "пауза, чтобы не засорять журнал");
        // Имя сработало: о нём не пишем.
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
        assert!(stock.multi_oww.is_none());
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
