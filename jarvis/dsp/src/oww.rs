//! Слово «Джарвис» на признаках openWakeWord. Звук → мел-спектр (32 полосы, 10 мс) → сеть speech
//! embedding от Google (Apache 2.0, веса из openWakeWord) → «отпечаток» из 96 чисел каждые 80 мс → наша
//! маленькая сеть по 16 отпечаткам подряд → вероятность «Джарвис».
//!
//! Сеть отпечатков считается потоково: свёртки по времени без отступов, шаг по времени ровно 8 кадров,
//! поэтому каждые 80 мс досчитываются только новые строки каждого слоя.

use crate::{Bin, dot, gemm2, gemm4, gemv};

const STEP: usize = 1280; // 80 мс
const CTX: usize = 480;
const NFFT: usize = 512;
const HOP: usize = 160;
const MELS: usize = 32;
const BINS: usize = NFFT / 2 + 1;
const DROP: usize = 4; // окна сети начинаются с кадра 4 (как у openWakeWord при шаге 8)

/// После каких свёрток (1-based) пулинг (время×мелы).
fn pool_after(i: usize) -> Option<(usize, usize)> {
    match i {
        3 | 11 | 19 => Some((2, 2)),
        7 | 15 => Some((1, 2)),
        _ => None,
    }
}

struct Conv {
    co: usize,
    ci: usize,
    kh: usize,
    kw: usize,
    w: Vec<f32>, // [kh][kw][ci][co]
    b: Vec<f32>,
    win: usize,
    wout: usize,
    row_len: usize,
    rows: Vec<f32>, // последние kh строк входа подряд, кольцевой буфер без аллокаций
    filled: usize,
    head: usize,
    out: Vec<f32>,
    act: bool,
}

impl Conv {
    fn reset(&mut self) {
        self.filled = 0;
        self.head = 0;
    }

    fn push_row(&mut self, row: &[f32]) {
        debug_assert_eq!(row.len(), self.row_len);
        let slot = if self.filled < self.kh {
            let slot = self.filled;
            self.filled += 1;
            slot
        } else {
            let slot = self.head;
            self.head = (self.head + 1) % self.kh;
            slot
        };
        let dst = &mut self.rows[slot * self.row_len..(slot + 1) * self.row_len];
        dst.copy_from_slice(row);
    }

    fn forward(&mut self) {
        let (co, ci, kw) = (self.co, self.ci, self.kw);
        let pad = kw / 2;
        let span = kw * ci;
        for x in 0..self.wout {
            self.out[x * co..(x + 1) * co].copy_from_slice(&self.b);
        }
        let mut x = 0usize;
        while x < self.wout {
            if x >= pad && x + 3 + kw <= self.win + pad && x + 4 <= self.wout {
                let start = x - pad;
                let dst = &mut self.out[x * co..];
                for dh in 0..self.kh {
                    let row_idx = (self.head + dh) % self.kh;
                    let off = row_idx * self.row_len + start * ci;
                    let src = &self.rows[off..off + 3 * ci + span];
                    let w = &self.w[dh * span * co..];
                    gemm4(dst, co, src, ci, w, span, co, co);
                }
                x += 4;
            } else if x >= pad && x + 1 + kw <= self.win + pad && x + 2 <= self.wout {
                let start = x - pad;
                let dst = &mut self.out[x * co..];
                for dh in 0..self.kh {
                    let row_idx = (self.head + dh) % self.kh;
                    let off = row_idx * self.row_len + start * ci;
                    let src = &self.rows[off..off + ci + span];
                    let w = &self.w[dh * span * co..];
                    gemm2(dst, co, src, ci, w, span, co, co);
                }
                x += 2;
            } else {
                let lo = x as isize - pad as isize;
                let skip = if lo < 0 { (-lo) as usize } else { 0 };
                let hi = ((lo + kw as isize) as usize).min(self.win);
                let start = (lo + skip as isize) as usize;
                let n = (hi - start) * ci;
                let dst = &mut self.out[x * co..(x + 1) * co];
                for dh in 0..self.kh {
                    let row_idx = (self.head + dh) % self.kh;
                    let off = row_idx * self.row_len + start * ci;
                    let src = &self.rows[off..off + n];
                    let w = &self.w[(dh * span + skip * ci) * co..];
                    gemv(dst, src, w, co);
                }
                x += 1;
            }
        }
        if self.act {
            for v in &mut self.out {
                if *v < 0.0 {
                    *v = (*v * 0.2).max(-0.4);
                }
            }
        }
    }
}

struct Pool {
    ph: usize,
    pw: usize,
    win: usize,
    c: usize,
    has_pending: bool,
    pending: Vec<f32>,
    out: Vec<f32>,
}

impl Pool {
    fn reset(&mut self) {
        self.has_pending = false;
    }

    fn forward(&mut self, row: &[f32]) -> bool {
        if self.ph == 2 && !self.has_pending {
            self.pending.copy_from_slice(row);
            self.has_pending = true;
            return false;
        }
        let wout = self.win / self.pw;
        let has_pending = self.has_pending;
        for x in 0..wout {
            for ch in 0..self.c {
                let mut m = f32::NEG_INFINITY;
                for dw in 0..self.pw {
                    let i = (x * self.pw + dw) * self.c + ch;
                    m = m.max(row[i]);
                    if has_pending {
                        m = m.max(self.pending[i]);
                    }
                }
                self.out[x * self.c + ch] = m;
            }
        }
        self.has_pending = false;
        true
    }
}

/// Классификатор одной фразы поверх общих признаков openWakeWord.
pub struct OwwHead {
    seq: usize,
    emb: usize,
    h: usize,
    w1: Vec<f32>,
    b1: Vec<f32>,
    w2: Vec<f32>,
    b2: Vec<f32>,
    w3: Vec<f32>,
    b3: f32,
    thresholds: [f32; 10],
    cooldown: u32,
    pub last_prob: f32,
    near_wake: Option<crate::NearWake>,
    pending: u32,
    peak: f32,
    pub last_wake_prob: f32,
    h1: Vec<f32>,
}

impl OwwHead {
    pub fn parse(head: &[u8]) -> Result<OwwHead, String> {
        let head_compact = match head.get(..4) {
            Some(b"OWWH") => false,
            Some(b"OWH2") => true,
            _ => return Err("не те файлы модели openWakeWord".into()),
        };
        if head.len() < 16 {
            return Err("не те файлы модели openWakeWord".into());
        }
        let mut hr = Bin::new(&head[4..]);
        let (seq, emb, h) = (hr.u32(), hr.u32(), hr.u32());
        let expected_head_len = if head_compact {
            16 + 4 * (10 + 5 * h + 1) + 2 * (h * seq * emb + h * h)
        } else {
            16 + 4 * (10 + h * seq * emb + h * h + 3 * h + 1)
        };
        if !(1..=40).contains(&seq) || emb != 96 || !(1..=256).contains(&h)
            || head.len() != expected_head_len
        {
            return Err("Неверные размеры классификатора openWakeWord".into());
        }
        let th = hr.f32s(10);
        let w1 = if head_compact { hr.i16s_scaled(h, seq * emb) } else { hr.f32s(h * seq * emb) };
        let b1 = hr.f32s(h);
        let w2 = if head_compact { hr.i16s_scaled(h, h) } else { hr.f32s(h * h) };
        let b2 = hr.f32s(h);
        let w3 = hr.f32s(h);
        let b3 = hr.f32s(1)[0];
        if hr.err || !b3.is_finite() || th.iter().any(|p| !(0.0..=1.0).contains(p))
            || w1.len() != h * seq * emb || w2.len() != h * h
            || w1.iter().chain(&w2).chain(&w3).chain(&b1).chain(&b2).any(|v| !v.is_finite())
        {
            return Err("модель «Джарвис» повреждена".into());
        }
        let mut thresholds = [0f32; 10];
        thresholds.copy_from_slice(&th);
        Ok(OwwHead {
            seq,
            emb,
            h,
            w1,
            b1,
            w2,
            b2,
            w3,
            b3,
            thresholds,
            cooldown: 0,
            last_prob: 0.0,
            near_wake: None,
            pending: 0,
            peak: 0.0,
            last_wake_prob: 0.0,
            h1: vec![0.0; h],
        })
    }

    pub fn seq(&self) -> usize {
        self.seq
    }

    /// Пороги уверенности для чувствительности 1–10, только для чтения.
    pub fn thresholds(&self) -> [f32; 10] {
        self.thresholds
    }

    pub fn eval(&mut self, ring: &[Vec<f32>], sensitivity: i64) -> bool {
        self.eval_with_minimum(ring, sensitivity, 0.0)
    }

    fn eval_with_minimum(&mut self, ring: &[Vec<f32>], sensitivity: i64, min_prob: f32) -> bool {
        let Some(p) = self.score(ring) else { return false };
        let s = sensitivity.clamp(1, 10) as usize;
        self.detect(p, self.thresholds[s - 1].max(min_prob))
    }

    /// Вероятность слова на последних отпечатках. None — их пока мало.
    fn score(&mut self, ring: &[Vec<f32>]) -> Option<f32> {
        if ring.len() < self.seq {
            return None;
        }
        let window = &ring[ring.len() - self.seq..];
        let inp = self.emb * self.seq;
        for (j, out) in self.h1.iter_mut().enumerate() {
            let mut acc = self.b1[j];
            let wj = &self.w1[j * inp..(j + 1) * inp];
            for (t, v) in window.iter().enumerate() {
                acc += dot(v, &wj[t * self.emb..(t + 1) * self.emb]);
            }
            *out = acc.max(0.0);
        }
        let mut acc = self.b3;
        for j in 0..self.h {
            let a = (self.b2[j] + dot(&self.h1, &self.w2[j * self.h..(j + 1) * self.h])).max(0.0);
            acc += a * self.w3[j];
        }
        Some((1.0 / (1.0 + (-(acc as f64)).exp())) as f32)
    }

    fn detect(&mut self, p: f32, threshold: f32) -> bool {
        self.last_prob = p;
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return false;
        }
        if self.pending > 0 {
            self.peak = self.peak.max(p);
            self.pending -= 1;
            if self.pending == 0 {
                self.last_wake_prob = self.peak;
                self.cooldown = 21;
                return true;
            }
            return false;
        }
        if p >= threshold {
            // ждём 1 кадр (80 мс) на хвост/пик слова вместо 240 мс
            self.pending = 1;
            self.peak = p;
        } else {
            crate::NearWake::observe(&mut self.near_wake, p, threshold);
        }
        false
    }

    pub fn reset(&mut self) {
        // сеть потоковая: сброс контекста давал ~2,5 с «глухоты»; подавляем лишь повторный оклик
        self.cooldown = 12;
        self.pending = 0;
    }

    pub fn suppress(&mut self, frames: u32) {
        self.cooldown = self.cooldown.max(frames);
        self.pending = 0;
    }
}

/// Общий экстрактор отпечатков openWakeWord (мел-спектр + 20 свёрток).
pub struct OwwFeatures {
    window: Vec<f32>,
    mel_sparse: Vec<(usize, Vec<f32>)>, // разрежённые полосы мел-фильтра [m] -> (start_bin, weights)
    floor: f64,
    convs: Vec<Conv>,
    pools: Vec<Option<Pool>>, // pools[i] — после свёртки i (0-based)
    buf: Vec<f32>,
    dropped: usize,
    pub ring: Vec<Vec<f32>>,
    max_seq: usize,
    fft: crate::Rfft,
    frame_buf: Vec<f32>,
    power: Vec<f32>,
    mel_buf: Vec<f32>,
}

impl OwwFeatures {
    pub fn load(feat: &[u8], max_seq: usize) -> Result<OwwFeatures, String> {
        let feat_compact = match feat.get(..4) {
            Some(b"OWW1") => false,
            Some(b"OWW2") => true,
            _ => return Err("не те файлы модели openWakeWord".into()),
        };
        if feat.len() < 8 {
            return Err("не те файлы модели openWakeWord".into());
        }
        let mut r = Bin::new(&feat[4..]);
        let floor = r.f32s(1)[0] as f64;
        let window = r.f32s(NFFT);
        let melmat = r.f32s(BINS * MELS);
        let mel_sparse = (0..MELS)
            .map(|m| {
                let mut first = BINS;
                let mut last = 0;
                for b in 0..BINS {
                    if melmat[b * MELS + m] != 0.0 {
                        first = first.min(b);
                        last = b + 1;
                    }
                }
                if first >= last {
                    (0, Vec::new())
                } else {
                    let w: Vec<f32> = (first..last).map(|b| melmat[b * MELS + m]).collect();
                    (first, w)
                }
            })
            .collect();
        let n = r.u32();
        let mut width = MELS;
        let mut convs = vec![];
        let mut pools = vec![];
        for i in 1..=n {
            if r.err {
                break;
            }
            let (co, ci, kh, kw) = (r.u32(), r.u32(), r.u32(), r.u32());
            let Some(nw) = co
                .checked_mul(ci)
                .and_then(|v| v.checked_mul(kh))
                .and_then(|v| v.checked_mul(kw))
            else {
                r.err = true;
                break;
            };
            let raw = if feat_compact {
                r.i16s_scaled(co, ci * kh * kw)
            } else {
                r.f32s(nw) // [co][ci][kh][kw]
            };
            let b = r.f32s(co);
            if r.err || raw.len() != nw || b.len() != co {
                r.err = true;
                break;
            }
            let mut w = vec![0f32; nw];
            for o in 0..co {
                for c in 0..ci {
                    for dh in 0..kh {
                        for dw in 0..kw {
                            w[((dh * kw + dw) * ci + c) * co + o] = raw[((o * ci + c) * kh + dh) * kw + dw];
                        }
                    }
                }
            }
            let row_len = width * ci;
            convs.push(Conv {
                co,
                ci,
                kh,
                kw,
                w,
                b,
                win: width,
                wout: width,
                row_len,
                rows: vec![0.0; kh * row_len],
                filled: 0,
                head: 0,
                out: vec![0.0; width * co],
                act: true,
            });
            match pool_after(i) {
                Some((ph, pw)) => {
                    pools.push(Some(Pool {
                        ph,
                        pw,
                        win: width,
                        c: co,
                        has_pending: false,
                        pending: if ph == 2 { vec![0.0; width * co] } else { Vec::new() },
                        out: vec![0.0; (width / pw) * co],
                    }));
                    width /= pw;
                }
                None => pools.push(None),
            }
        }
        if r.err || (feat_compact && r.rest() != 0) || convs.len() != 20 || width != 1 {
            return Err("модель признаков повреждена".into());
        }
        convs.last_mut().unwrap().act = false;

        let max_seq = max_seq.max(1);
        let frames_per_step = STEP / HOP;
        Ok(OwwFeatures {
            window,
            mel_sparse,
            floor,
            convs,
            pools,
            buf: vec![0.0; CTX],
            dropped: 0,
            ring: Vec::with_capacity(max_seq),
            max_seq,
            fft: crate::Rfft::new(NFFT),
            frame_buf: vec![0.0; NFFT],
            power: vec![0.0; BINS],
            mel_buf: vec![0.0; frames_per_step * MELS],
        })
    }

    fn reset_stream(&mut self) {
        self.buf.resize(CTX, 0.0);
        self.buf.fill(0.0);
        self.dropped = 0;
        for convolution in &mut self.convs {
            convolution.reset();
        }
        for pool in self.pools.iter_mut().flatten() {
            pool.reset();
        }
        self.ring.clear();
    }

    pub fn stream(&mut self, pcm: &[i16], mut emit: impl FnMut(&mut Self, usize)) {
        for (index, &sample) in pcm.iter().enumerate() {
            self.buf.push(sample as f32);
            if self.buf.len() != CTX + STEP {
                continue;
            }
            let n = self.mel();
            for t in 0..n {
                if self.dropped < DROP {
                    self.dropped += 1;
                } else if self.push_mel(t) {
                    self.push_embedding();
                    emit(self, index + 1);
                }
            }
            self.buf.copy_within(STEP.., 0);
            self.buf.truncate(CTX);
        }
    }

    fn push_embedding(&mut self) {
        let e = &self.convs.last().unwrap().out;
        if self.ring.len() < self.max_seq {
            self.ring.push(e.clone());
        } else {
            self.ring.rotate_left(1);
            self.ring.last_mut().unwrap().copy_from_slice(e);
        }
    }

    fn mel(&mut self) -> usize {
        let n = (self.buf.len() - NFFT) / HOP + 1;
        if self.mel_buf.len() < n * MELS {
            self.mel_buf.resize(n * MELS, 0.0);
        }
        let mut top = f64::NEG_INFINITY;
        for t in 0..n {
            let src = &self.buf[t * HOP..t * HOP + NFFT];
            for (dst, (&x, &w)) in self.frame_buf.iter_mut().zip(src.iter().zip(&self.window)) {
                *dst = x * w;
            }
            self.fft.power(&self.frame_buf, &mut self.power);
            let row = &mut self.mel_buf[t * MELS..(t + 1) * MELS];
            for (cell, (start, weights)) in row.iter_mut().zip(&self.mel_sparse) {
                let mut acc = 0f64;
                let p = &self.power[*start..*start + weights.len()];
                for (&pwr, &w) in p.iter().zip(weights) {
                    acc += pwr as f64 * w as f64;
                }
                let db = 10.0 * acc.max(self.floor).log10();
                *cell = db as f32;
                top = top.max(db);
            }
        }
        let norm_floor = top - 80.0;
        for v in &mut self.mel_buf[..n * MELS] {
            *v = ((*v as f64).max(norm_floor) / 10.0 + 2.0) as f32;
        }
        n
    }

    /// Новая строка на вход сети; при возврате true отпечаток (96 чисел) лежит в последнем слое `convs`.
    fn push_mel(&mut self, t: usize) -> bool {
        let row = &self.mel_buf[t * MELS..(t + 1) * MELS];
        self.convs[0].push_row(row);
        let len = self.convs.len();
        for i in 0..len {
            if i + 1 < len {
                let (left, right) = self.convs.split_at_mut(i + 1);
                let c = &mut left[i];
                if c.filled < c.kh {
                    return false;
                }
                c.forward();
                let next_row: &[f32] = if let Some(p) = self.pools[i].as_mut() {
                    if !p.forward(&c.out) {
                        return false;
                    }
                    &p.out
                } else {
                    &c.out
                };
                right[0].push_row(next_row);
            } else {
                let c = &mut self.convs[i];
                if c.filled < c.kh {
                    return false;
                }
                c.forward();
            }
        }
        true
    }
}

pub struct Oww {
    features: OwwFeatures,
    head: OwwHead,
    sensitivity: Box<dyn Fn() -> i64 + Send>,
}

impl Oww {
    /// feat: oww.bin (мел и сеть отпечатков), head: wake_oww.bin (наша сеть «Джарвис»).
    pub fn load(feat: &[u8], head: &[u8], sensitivity: Box<dyn Fn() -> i64 + Send>) -> Result<Oww, String> {
        let head = OwwHead::parse(head)?;
        let features = OwwFeatures::load(feat, head.seq())?;
        Ok(Oww { features, head, sensitivity })
    }

    /// Feature extraction for enrollment. Each recording starts with independent DSP state.
    pub fn embeddings(&mut self, pcm: &[i16]) -> Vec<(usize, Vec<f32>)> {
        self.features.reset_stream();
        self.head.cooldown = 0;
        self.head.pending = 0;
        let mut features = Vec::with_capacity(pcm.len() / STEP);
        self.features.stream(pcm, |feats, end| {
            features.push((end, feats.convs.last().unwrap().out.clone()));
        });
        features
    }
}

impl crate::Wake for Oww {
    fn feed(&mut self, pcm: &[i16]) -> bool {
        let mut hit = false;
        let head = &mut self.head;
        let sens_fn = &self.sensitivity;
        self.features.stream(pcm, |feats, _| {
            let sens = sens_fn();
            hit |= head.eval(&feats.ring, sens);
        });
        hit
    }

    fn reset(&mut self) {
        self.head.reset();
    }

    fn last_prob(&self) -> f32 {
        self.head.last_prob
    }

    fn wake_prob(&self) -> f32 {
        self.head.last_wake_prob
    }
}

/// Один общий поток признаков openWakeWord для нескольких фраз одновременно.
pub struct MultiOww {
    features: OwwFeatures,
    heads: Vec<OwwHead>,
    /// Только считает уверенность: сама не срабатывает и другим фразам не мешает.
    backup: Option<OwwHead>,
    backup_peak: f32,
    sensitivity: Box<dyn Fn() -> i64 + Send>,
    last_prob: f32,
    last_wake_prob: f32,
}

impl MultiOww {
    pub fn load(
        feat: &[u8],
        heads: &[&[u8]],
        sensitivity: Box<dyn Fn() -> i64 + Send>,
    ) -> Result<MultiOww, String> {
        Self::load_with_backup(feat, heads, None, sensitivity)
    }

    /// То же, но с подстраховочной моделью на тех же признаках: её уверенность отдаёт `backup_peak`.
    pub fn load_with_backup(
        feat: &[u8],
        heads: &[&[u8]],
        backup: Option<&[u8]>,
        sensitivity: Box<dyn Fn() -> i64 + Send>,
    ) -> Result<MultiOww, String> {
        if heads.is_empty() && backup.is_none() {
            return Err("Нужна хотя бы одна модель фразы openWakeWord".into());
        }
        let mut parsed = Vec::with_capacity(heads.len());
        let mut max_seq = 1usize;
        for raw in heads {
            let head = OwwHead::parse(raw)?;
            max_seq = max_seq.max(head.seq());
            parsed.push(head);
        }
        let backup = backup.map(OwwHead::parse).transpose()?;
        max_seq = max_seq.max(backup.as_ref().map_or(1, OwwHead::seq));
        let features = OwwFeatures::load(feat, max_seq)?;
        Ok(MultiOww {
            features,
            heads: parsed,
            backup,
            backup_peak: 0.0,
            sensitivity,
            last_prob: 0.0,
            last_wake_prob: 0.0,
        })
    }

    pub fn feed(&mut self, pcm: &[i16]) -> Option<(usize, f32)> {
        self.feed_with_tuning(pcm, None)
    }

    /// Переопределяет чувствительность одной фразы поверх общих признаков.
    pub fn feed_with_tuning(
        &mut self,
        pcm: &[i16],
        tuning: Option<(usize, crate::WakeTuning)>,
    ) -> Option<(usize, f32)> {
        let mut best_hit: Option<(usize, f32)> = None;
        let heads = &mut self.heads;
        for head in heads.iter_mut() {
            head.near_wake = None;
        }
        self.backup_peak = 0.0;
        let backup = &mut self.backup;
        let backup_peak = &mut self.backup_peak;
        let sens_fn = &self.sensitivity;
        let last_prob = &mut self.last_prob;
        let last_wake_prob = &mut self.last_wake_prob;
        self.features.stream(pcm, |feats, _| {
            if let Some(p) = backup.as_mut().and_then(|head| head.score(&feats.ring)) {
                *backup_peak = backup_peak.max(p);
            }
            let sens = sens_fn();
            let mut max_p = 0.0f32;
            let mut step_best: Option<(usize, f32)> = None;
            for (idx, head) in heads.iter_mut().enumerate() {
                let hit = match tuning {
                    Some((slot, value)) if slot == idx => {
                        head.eval_with_minimum(&feats.ring, value.sensitivity, value.min_prob)
                    }
                    _ => head.eval(&feats.ring, sens),
                };
                max_p = max_p.max(head.last_prob);
                if hit {
                    let wp = head.last_wake_prob;
                    if step_best.is_none_or(|(_, prev)| wp > prev) {
                        step_best = Some((idx, wp));
                    }
                }
            }
            *last_prob = max_p;
            if let Some((win_idx, win_prob)) = step_best {
                for (idx, head) in heads.iter_mut().enumerate() {
                    if idx != win_idx {
                        head.suppress(21);
                    }
                }
                *last_wake_prob = win_prob;
                if best_hit.is_none_or(|(_, prev)| win_prob > prev) {
                    best_hit = Some((win_idx, win_prob));
                }
            }
        });
        best_hit
    }

    pub fn reset(&mut self) {
        for head in &mut self.heads {
            head.reset();
        }
    }

    pub fn last_prob(&self) -> f32 {
        self.last_prob
    }

    pub fn last_wake_prob(&self) -> f32 {
        self.last_wake_prob
    }

    pub fn head_last_prob(&self, idx: usize) -> f32 {
        self.heads.get(idx).map_or(0.0, |h| h.last_prob)
    }

    pub fn head_near_wake(&self, idx: usize) -> Option<crate::NearWake> {
        self.heads.get(idx)?.near_wake
    }

    /// Наибольшая уверенность подстраховочной модели в последнем куске звука.
    pub fn backup_peak(&self) -> f32 {
        self.backup_peak
    }

    pub fn backup_thresholds(&self) -> Option<[f32; 10]> {
        self.backup.as_ref().map(OwwHead::thresholds)
    }

    pub fn drop_backup(&mut self) {
        self.backup = None;
        self.backup_peak = 0.0;
    }

    /// Начать слушать заново: звук до паузы с новым не склеиваем.
    pub fn restart(&mut self) {
        self.features.reset_stream();
        self.backup_peak = 0.0;
    }

    /// Чувствительность из настроек.
    pub fn sensitivity(&self) -> i64 {
        (self.sensitivity)()
    }

    /// Пороги одной фразы для чувствительности 1–10.
    pub fn head_thresholds(&self, idx: usize) -> Option<[f32; 10]> {
        self.heads.get(idx).map(OwwHead::thresholds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Wake;

    /// Те же входы и «золотые» отпечатки, что у Go (jarvisd/testdata/oww-stream.bin).
    #[test]
    fn stream_matches_go_golden() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let (Ok(feat), Ok(head)) = (std::fs::read(root.join("models/oww.bin")), std::fs::read(root.join("models/wake_oww.bin"))) else {
            eprintln!("нет моделей — пропускаю");
            return;
        };
        let gold = std::env::var("JARVIS_OWW_GOLDEN").map(std::path::PathBuf::from).unwrap_or_else(|_| root.join("jarvisd/testdata/oww-stream.bin"));
        let Ok(gold) = std::fs::read(gold) else {
            eprintln!("нет oww-stream.bin — пропускаю");
            return;
        };
        let want: Vec<f32> = gold.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        let mut o = Oww::load(&feat, &head, Box::new(|| 5)).unwrap();
        let mut values = vec![];
        let mut seed: u32 = 17;
        let mut pcm = vec![0i16; STEP];
        let t0 = std::time::Instant::now();
        for _ in 0..80 {
            for s in pcm.iter_mut() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *s = (seed >> 16) as u16 as i16;
            }
            o.feed(&pcm);
            if let Some(last) = o.features.ring.last() {
                values.extend_from_slice(last);
                values.push(o.last_prob());
            }
        }
        eprintln!("80 шагов (6,4 с звука) за {:?}", t0.elapsed());
        assert_eq!(values.len(), want.len());
        let compact = &feat[..4] == b"OWW2" || &head[..4] == b"OWH2";
        for (i, (a, b)) in values.iter().zip(&want).enumerate() {
            let tol = if !compact {
                0.001
            } else if (i + 1) % 97 == 0 {
                0.005
            } else {
                0.05
            };
            assert!(!a.is_nan() && (a - b).abs() <= tol, "отпечаток/вероятность {i}: {a} против {b}");
        }
    }

    #[test]
    fn compact_i16_format_loads_and_rejects_bad_lengths() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();
        assert_eq!(&feat[..4], b"OWW2");
        assert_eq!(&head[..4], b"OWH2");
        let mut oww = Oww::load(&feat, &head, Box::new(|| 5)).unwrap();
        let embs = oww.embeddings(&vec![0i16; STEP * 10]);
        assert!(!embs.is_empty());
        assert_eq!(embs[0].1.len(), 96);

        let mut extra_feat = feat.clone();
        extra_feat.push(0);
        assert!(Oww::load(&feat[..feat.len() - 1], &head, Box::new(|| 5)).is_err());
        assert!(Oww::load(&extra_feat, &head, Box::new(|| 5)).is_err());

        let mut extra_head = head.clone();
        extra_head.push(0);
        assert!(Oww::load(&feat, &head[..head.len() - 1], Box::new(|| 5)).is_err());
        assert!(Oww::load(&feat, &extra_head, Box::new(|| 5)).is_err());
    }

    #[test]
    fn detect_fires_after_one_tail_frame_and_respects_cooldown() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();
        let mut oww = Oww::load(&feat, &head, Box::new(|| 5)).unwrap();
        let thr = oww.head.thresholds[4];
        assert!(!oww.head.detect(0.01, thr));
        assert!(!oww.head.detect((thr - 0.01).max(0.0), thr));
        assert!(!oww.head.detect(thr, thr));
        assert!(oww.head.detect(0.99, thr));
        assert_eq!(oww.wake_prob(), 0.99);
        for _ in 0..21 {
            assert!(!oww.head.detect(0.99, thr));
        }
        assert!(!oww.head.detect(0.99, thr));
        assert!(oww.head.detect(0.99, thr));
    }

    #[test]
    fn multi_oww_matches_single_head_and_suppresses_competing_heads() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();
        assert!(MultiOww::load(&feat, &[], Box::new(|| 5)).is_err());

        let mut single = Oww::load(&feat, &head, Box::new(|| 5)).unwrap();
        let mut multi = MultiOww::load(&feat, &[&head, &head], Box::new(|| 5)).unwrap();
        let mut seed: u32 = 42;
        let mut pcm = vec![0i16; STEP];
        for _ in 0..30 {
            for s in pcm.iter_mut() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *s = (seed >> 16) as u16 as i16;
            }
            single.feed(&pcm);
            multi.feed(&pcm);
            assert!((single.last_prob() - multi.head_last_prob(0)).abs() < 1e-6);
            assert!((single.last_prob() - multi.head_last_prob(1)).abs() < 1e-6);
            assert!((multi.last_prob() - single.last_prob()).abs() < 1e-6);
        }

        // Different sensitivities/thresholds: winning head suppresses sibling cooldown
        multi.heads[0].thresholds[4] = 0.2;
        multi.heads[1].thresholds[4] = 0.5;
        assert!(!multi.heads[0].detect(0.6, 0.2));
        assert!(!multi.heads[1].detect(0.4, 0.5));
        // Next frame: head 0 fires at 0.7; manually emulate suppression check
        assert!(multi.heads[0].detect(0.7, 0.2));
        multi.heads[1].suppress(21);
        assert!(!multi.heads[1].detect(0.9, 0.5));
    }

    #[test]
    fn backup_head_only_reports_its_confidence() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();
        let mut multi = MultiOww::load_with_backup(&feat, &[], Some(&head), Box::new(|| 10)).unwrap();
        let backup = multi.backup.as_mut().unwrap();
        backup.w3.fill(0.0);
        backup.b3 = 4.0; // уверенность 0,98 на каждом кадре
        for _ in 0..50 {
            assert!(multi.feed(&[0; STEP]).is_none());
        }
        assert!(multi.backup_peak() > 0.95);
        assert_eq!(multi.last_prob(), 0.0);
        multi.feed(&[0; 16]);
        assert_eq!(multi.backup_peak(), 0.0, "в этом куске новых отпечатков не было");
        multi.restart();
        multi.feed(&[0; STEP]);
        assert_eq!(multi.backup_peak(), 0.0, "после паузы окно набирается заново");
    }

    #[test]
    fn tuning_one_head_respects_its_floor_and_leaves_other_heads_at_base() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();
        let mut multi = MultiOww::load(&feat, &[&head, &head], Box::new(|| 5)).unwrap();
        for head in &mut multi.heads {
            head.w3.fill(0.0);
            head.b3 = 4.0_f32.ln(); // 0,80 на каждом кадре.
            head.thresholds[4] = 0.9;
            head.thresholds[9] = 0.7;
        }
        let warmup = vec![0; STEP * 50];
        let tuning = crate::WakeTuning { sensitivity: 10, min_prob: 0.88 };
        assert!(multi.feed_with_tuning(&warmup, Some((1, tuning))).is_none());
        assert_eq!(multi.head_near_wake(0).unwrap().threshold, 0.9);
        assert_eq!(multi.head_near_wake(1).unwrap().threshold, 0.88);

        let frame = [0; STEP];
        let tuning = crate::WakeTuning { min_prob: 0.0, ..tuning };
        assert!(multi.feed_with_tuning(&frame, Some((1, tuning))).is_none());
        assert_eq!(multi.feed_with_tuning(&frame, Some((1, tuning))).unwrap().0, 1);
        assert!(multi.head_near_wake(1).is_none());
    }

    #[test]
    fn thresholds_are_the_ones_detection_uses() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let feat = std::fs::read(root.join("models/oww.bin")).unwrap();
        let head = std::fs::read(root.join("models/wake_oww.bin")).unwrap();
        let mut multi = MultiOww::load(&feat, &[&head], Box::new(|| 5)).unwrap();
        let read = multi.head_thresholds(0).unwrap();
        assert_eq!(read, multi.heads[0].thresholds);
        assert!(read.iter().all(|t| (0.0..=1.0).contains(t)));
        assert!(multi.head_thresholds(1).is_none());
        multi.heads[0].thresholds[6] = 0.42;
        assert_eq!(multi.head_thresholds(0).unwrap()[6], 0.42);
    }
}
