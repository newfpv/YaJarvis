//! Потоковые примитивы для «Своего пайплайна»:
//! - `PcmStreamer`: побайтный приём PCM16/WAV с бесшовным ресемплингом в 24 кГц без щелчков на границах чанков;
//! - `SentenceChunker`: адаптивная нарезка потока токенов LLM — короткое 1-е предложение для мгновенного старта речи
//!   и укрупнение последующих предложений для цельной интонации.

/// Формат аудиопотока от TTS-провайдера или плагина.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmFormat {
    /// Сырой моно PCM16 little-endian.
    RawPcm,
    /// Потоковый WAV (RIFF/WAVE + PCM16 моно/стерео): заголовок разбирается и пропускается автоматически.
    Wav,
}

impl PcmFormat {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.unwrap_or("pcm").trim().to_ascii_lowercase().as_str() {
            "" | "pcm" | "s16le" => Ok(Self::RawPcm),
            "wav" => Ok(Self::Wav),
            other => Err(format!("Неподдерживаемый формат потока TTS: {other}")),
        }
    }
}

/// Первый кадр отдаём пораньше (20 мс @ 24 кГц), чтобы динамик заговорил сразу; дальше по 50 мс.
const FIRST_FRAME_SAMPLES: usize = 480;
const STEADY_FRAME_SAMPLES: usize = 1200;
const MAX_WAV_HEADER: usize = 4096;

/// Потоковый декодер/ресемплер PCM16 → 24 кГц моно.
pub struct PcmStreamer {
    from_rate: usize,
    to_rate: usize,
    channels: usize,
    format: PcmFormat,
    wav_ready: bool,
    wav_buf: Vec<u8>,
    carry_byte: Option<u8>,
    stereo_left: Option<i16>,
    prev: Option<i16>,
    pos_num: u64,
    out_buf: Vec<i16>,
    emitted_first: bool,
    total_samples_in: usize,
}

impl PcmStreamer {
    pub fn new(from_rate: usize, format: PcmFormat) -> Result<Self, String> {
        if !matches!(from_rate, 16000 | 24000 | 48000) {
            return Err("Неверная частота TTS".into());
        }
        Ok(Self {
            from_rate,
            to_rate: 24000,
            channels: 1,
            format,
            wav_ready: format == PcmFormat::RawPcm,
            wav_buf: Vec::new(),
            carry_byte: None,
            stereo_left: None,
            prev: None,
            pos_num: 0,
            out_buf: Vec::with_capacity(STEADY_FRAME_SAMPLES * 2),
            emitted_first: false,
            total_samples_in: 0,
        })
    }

    pub fn received_audio(&self) -> bool {
        self.total_samples_in > 0
    }

    /// Подаёт очередной сетевой чанк байт и возвращает готовые 24 кГц кадры для плеера.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<Vec<Vec<i16>>, String> {
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        if !self.wav_ready {
            self.wav_buf.extend_from_slice(bytes);
            match try_parse_wav_header(&self.wav_buf)? {
                WavHeaderState::NeedMore => {
                    if self.wav_buf.len() > MAX_WAV_HEADER {
                        return Err("Слишком большой заголовок WAV TTS".into());
                    }
                    return Ok(Vec::new());
                }
                WavHeaderState::Ready {
                    data_offset,
                    sample_rate,
                    channels,
                } => {
                    if !matches!(sample_rate, 16000 | 24000 | 48000) {
                        return Err(format!("Неподдерживаемая частота WAV TTS: {sample_rate}"));
                    }
                    self.from_rate = sample_rate;
                    self.channels = channels;
                    self.wav_ready = true;
                    let rest = self.wav_buf.split_off(data_offset);
                    self.wav_buf.clear();
                    return self.push_pcm_bytes(&rest);
                }
            }
        }
        self.push_pcm_bytes(bytes)
    }

    fn push_pcm_bytes(&mut self, bytes: &[u8]) -> Result<Vec<Vec<i16>>, String> {
        let mut idx = 0usize;
        if let Some(prev_b) = self.carry_byte.take() {
            if let Some(&b1) = bytes.first() {
                self.push_raw_sample(i16::from_le_bytes([prev_b, b1]));
                idx = 1;
            } else {
                self.carry_byte = Some(prev_b);
                return Ok(Vec::new());
            }
        }
        let slice = &bytes[idx..];
        let pairs = slice.len() / 2;
        for i in 0..pairs {
            let s = i16::from_le_bytes([slice[i * 2], slice[i * 2 + 1]]);
            self.push_raw_sample(s);
        }
        if slice.len() % 2 == 1 {
            self.carry_byte = Some(*slice.last().unwrap());
        }
        Ok(self.drain_ready_frames())
    }

    fn push_raw_sample(&mut self, sample: i16) {
        let mono = if self.channels == 2 {
            match self.stereo_left.take() {
                Some(left) => ((i32::from(left) + i32::from(sample)) / 2) as i16,
                None => {
                    self.stereo_left = Some(sample);
                    return;
                }
            }
        } else {
            sample
        };
        self.total_samples_in += 1;
        if self.from_rate == self.to_rate {
            self.out_buf.push(mono);
            return;
        }
        let Some(prev) = self.prev else {
            self.prev = Some(mono);
            self.pos_num = 0;
            return;
        };
        let to = self.to_rate as u64;
        let from = self.from_rate as u64;
        while self.pos_num < to {
            let frac = self.pos_num as f32 / to as f32;
            let a = f32::from(prev);
            let b = f32::from(mono);
            self.out_buf
                .push((a + (b - a) * frac).round().clamp(-32768.0, 32767.0) as i16);
            self.pos_num += from;
        }
        self.pos_num -= to;
        self.prev = Some(mono);
    }

    fn drain_ready_frames(&mut self) -> Vec<Vec<i16>> {
        let mut frames = Vec::new();
        while !self.out_buf.is_empty() {
            let target = if self.emitted_first {
                STEADY_FRAME_SAMPLES
            } else {
                FIRST_FRAME_SAMPLES
            };
            if self.out_buf.len() < target {
                break;
            }
            let tail = self.out_buf.split_off(target);
            let frame = std::mem::replace(&mut self.out_buf, tail);
            self.emitted_first = true;
            frames.push(frame);
        }
        frames
    }

    /// Завершает поток и отдаёт остаток буфера.
    pub fn finish(&mut self) -> Result<Vec<Vec<i16>>, String> {
        if self.format == PcmFormat::Wav && !self.wav_ready {
            if self.wav_buf.is_empty() {
                return Err("Пустой WAV-поток TTS".into());
            }
            return Err("Неполный заголовок WAV TTS".into());
        }
        if self.from_rate != self.to_rate
            && let Some(last) = self.prev.take()
        {
            let to = self.to_rate as u64;
            let from = self.from_rate as u64;
            while self.pos_num < to {
                self.out_buf.push(last);
                self.pos_num += from;
            }
        }
        let mut frames = self.drain_ready_frames();
        if !self.out_buf.is_empty() {
            frames.push(std::mem::take(&mut self.out_buf));
        }
        Ok(frames)
    }
}

enum WavHeaderState {
    NeedMore,
    Ready {
        data_offset: usize,
        sample_rate: usize,
        channels: usize,
    },
}

fn try_parse_wav_header(buf: &[u8]) -> Result<WavHeaderState, String> {
    if buf.len() < 12 {
        return Ok(WavHeaderState::NeedMore);
    }
    if &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return Err("Неверный заголовок WAV TTS".into());
    }
    let mut pos = 12usize;
    let mut audio_fmt = 0u16;
    let mut channels = 0usize;
    let mut sample_rate = 0usize;
    let mut bits = 0u16;
    while pos + 8 <= buf.len() {
        let id = &buf[pos..pos + 4];
        let size = u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize;
        let data_start = pos + 8;
        if id == b"data" {
            if audio_fmt != 1 || bits != 16 || !(1..=2).contains(&channels) {
                return Err("WAV TTS должен быть PCM16 моно или стерео".into());
            }
            return Ok(WavHeaderState::Ready {
                data_offset: data_start,
                sample_rate,
                channels,
            });
        }
        let next = data_start.saturating_add(size).saturating_add(size & 1);
        if next > buf.len() {
            return Ok(WavHeaderState::NeedMore);
        }
        if id == b"fmt " && size >= 16 {
            audio_fmt = u16::from_le_bytes([buf[data_start], buf[data_start + 1]]);
            channels = u16::from_le_bytes([buf[data_start + 2], buf[data_start + 3]]) as usize;
            sample_rate = u32::from_le_bytes([
                buf[data_start + 4],
                buf[data_start + 5],
                buf[data_start + 6],
                buf[data_start + 7],
            ]) as usize;
            bits = u16::from_le_bytes([buf[data_start + 14], buf[data_start + 15]]);
            if audio_fmt == 0xFFFE && size >= 26 {
                audio_fmt = u16::from_le_bytes([buf[data_start + 24], buf[data_start + 25]]);
            }
        }
        pos = next;
    }
    Ok(WavHeaderState::NeedMore)
}

/// Адаптивная разбивка потока текста от LLM для потокового TTS:
/// - 1-й фрагмент: по предложению, паузе или границе слова через 250 мс,
///   чтобы колонка заговорила без ожидания всей генерации LLM;
/// - 2-й и далее: забирает ВСЕ полные предложения, успевшие накопиться, пока играл предыдущий фрагмент,
///   чтобы сохранить цельную интонацию и не дробить речь на лишние запросы.
pub struct SentenceChunker {
    buf: String,
    emitted: usize,
    max_segment_chars: usize,
}

const FIRST_MIN_CHARS: usize = 10;
const FIRST_CLAUSE_MIN_CHARS: usize = 30;
const FIRST_WAIT: std::time::Duration = std::time::Duration::from_millis(250);
const NEXT_MIN_CHARS: usize = 120;
const DEFAULT_MAX_SEGMENT_CHARS: usize = 1200;

const ABBREVS: &[&str] = &[
    "т.д", "т.е", "т.п", "и.о", "г", "гг", "ул", "д", "кв", "стр", "корп", "руб", "коп", "тыс",
    "млн", "млрд", "ст", "с", "мин", "сек", "ч", "км", "м", "см", "мм", "кг", "гм", "проф",
    "акад", "др", "пр", "см", "рис", "табл", "гл", "п", "пп", "т", "вып", "dr", "mr", "mrs",
    "ms", "vs", "etc", "e.g", "i.e", "st", "no",
];

impl Default for SentenceChunker {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_SEGMENT_CHARS)
    }
}

impl SentenceChunker {
    pub fn new(max_segment_chars: usize) -> Self {
        Self {
            buf: String::new(),
            emitted: 0,
            max_segment_chars: max_segment_chars.max(200),
        }
    }

    // Only speak complete sentences early. A trailing period may be a decimal point.
    pub fn take_sentence(&mut self) -> Option<String> {
        let cut = first_sentence_break(&self.buf, 1, self.max_segment_chars)?;
        if self.buf[cut..].trim().is_empty() { return None; }
        self.take_prefix(cut)
    }

    pub fn push(&mut self, delta: &str) {
        self.buf.push_str(delta);
    }

    #[cfg(test)]
    pub async fn next_batch(&mut self, rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Vec<String> {
        self.next_batch_traced(rx, false, || {}).await
    }

    pub async fn next_batch_traced(&mut self, rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>, sentences: bool, first_token: impl Fn()) -> Vec<String> {
        use tokio::time::{Instant, timeout_at};

        let mut deadline = None;
        loop {
            while let Ok(next) = rx.try_recv() {
                self.push(&next);
            }
            if self.emitted == 0 && deadline.is_none() && !self.buf.trim().is_empty() {
                first_token();
                crate::lat::mark("LLM: первый токен");
                deadline = Some(Instant::now() + FIRST_WAIT);
            }
            if rx.is_closed() && rx.is_empty() {
                return self.finish();
            }
            let expired = deadline.is_some_and(|at| Instant::now() >= at);
            if let Some(seg) = if sentences { self.take_sentence() } else { self.take_ready(expired) } {
                return vec![seg];
            }
            // После дедлайна без целого слова ждём следующий токен, не перезапуская таймер.
            let delta = if let Some(at) = deadline.filter(|_| !expired) {
                match timeout_at(at, rx.recv()).await {
                    Ok(d) => d,
                    Err(_) => continue,
                }
            } else {
                rx.recv().await
            };
            let Some(delta) = delta else { return self.finish() };
            self.push(&delta);
        }
    }

    fn take_ready(&mut self, expired: bool) -> Option<String> {
        let trimmed_start = self.buf.len() - self.buf.trim_start().len();
        if trimmed_start > 0 {
            self.buf.drain(..trimmed_start);
        }
        if self.buf.is_empty() {
            return None;
        }
        let total_chars = self.buf.chars().count();
        let cut = if self.emitted == 0 {
            first_sentence_break(&self.buf, FIRST_MIN_CHARS, self.max_segment_chars)
                .or_else(|| {
                    if total_chars >= self.max_segment_chars {
                        clause_break(&self.buf, FIRST_MIN_CHARS, self.max_segment_chars)
                    } else {
                        let cut = first_pause(&self.buf, expired);
                        if cut.is_some() && expired {
                            crate::lat::mark("TTS: первая часть по таймеру");
                        }
                        cut
                    }
                })
        } else {
            // 2+ фрагменты: забираем максимально крупный блок завершённых предложений (адаптивное склеивание).
            last_sentence_break(&self.buf, NEXT_MIN_CHARS, self.max_segment_chars).or_else(|| {
                if total_chars >= self.max_segment_chars {
                    clause_break(&self.buf, NEXT_MIN_CHARS, self.max_segment_chars)
                } else {
                    None
                }
            })
        }?;
        self.take_prefix(cut)
    }

    /// Финальный сброс хвоста после завершения потока LLM (одним куском, если влезает в `max_segment_chars`).
    pub fn finish(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let trimmed_start = self.buf.len() - self.buf.trim_start().len();
            if trimmed_start > 0 {
                self.buf.drain(..trimmed_start);
            }
            if self.buf.is_empty() {
                break;
            }
            if self.buf.chars().count() <= self.max_segment_chars {
                let tail = std::mem::take(&mut self.buf);
                let clean = tail.trim().to_owned();
                if speakable(&clean) {
                    self.emitted += 1;
                    out.push(clean);
                }
                break;
            }
            let cut = last_sentence_break(&self.buf, 40, self.max_segment_chars)
                .or_else(|| clause_break(&self.buf, 40, self.max_segment_chars))
                .unwrap_or_else(|| char_byte_index(&self.buf, self.max_segment_chars));
            if let Some(seg) = self.take_prefix(cut) {
                out.push(seg);
            } else {
                break;
            }
        }
        out
    }

    fn take_prefix(&mut self, byte_end: usize) -> Option<String> {
        if byte_end == 0 || byte_end > self.buf.len() {
            return None;
        }
        let rest = self.buf.split_off(byte_end);
        let seg = std::mem::replace(&mut self.buf, rest);
        let clean = seg.trim().to_owned();
        if speakable(&clean) {
            self.emitted += 1;
            Some(clean)
        } else {
            None
        }
    }
}

fn speakable(s: &str) -> bool {
    s.chars().any(|c| c.is_alphanumeric())
}

fn char_byte_index(s: &str, max_chars: usize) -> usize {
    s.char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(s.len())
}

fn sentence_breaks(s: &str, max_chars: usize, first: bool) -> Vec<(usize, usize)> {
    let mut breaks = Vec::new();
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let limit = chars.len().min(max_chars);
    let mut i = 0usize;
    while i < limit {
        let (byte_idx, ch) = chars[i];
        if ch == '\n' {
            let cut = byte_idx + ch.len_utf8();
            if speakable(&s[..cut]) {
                breaks.push((i + 1, cut));
            }
            i += 1;
            continue;
        }
        if matches!(ch, '.' | '!' | '?' | '…') {
            // Собираем подряд идущую пунктуацию (например «...», «?!») и закрывающие кавычки/скобки.
            let mut end = i + 1;
            while end < limit && matches!(chars[end].1, '.' | '!' | '?' | '…') {
                end += 1;
            }
            let punct_end = end;
            while end < limit && matches!(chars[end].1, '»' | '"' | '\'' | ')' | ']' | '”' | '’') {
                end += 1;
            }
            // Точка после цифры на краю фрагмента может быть началом дроби.
            let ends_text = first && end == chars.len()
                && (ch != '.' || !s[..byte_idx].ends_with(|c: char| c.is_ascii_digit()));
            if ends_text || (end < chars.len() && chars[end].1.is_whitespace()) {
                let is_dot = ch == '.' && punct_end == i + 1;
                if !is_dot || !is_non_sentence_dot(s, byte_idx) {
                    let cut = chars.get(end).map_or(s.len(), |&(byte, _)| byte);
                    if speakable(&s[..cut]) {
                        breaks.push((end, cut));
                    }
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    breaks
}

fn is_non_sentence_dot(s: &str, dot_byte: usize) -> bool {
    let before = &s[..dot_byte];
    let after = &s[dot_byte + 1..];
    // Десятичная дробь / время / версия: «3.14», «14.30» (после точки цифра).
    if before.chars().next_back().is_some_and(|c| c.is_ascii_digit())
        && after.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return true;
    }
    // Пункт списка вида «1. » в начале строки или после переноса.
    let line_start = before.rfind('\n').map(|p| p + 1).unwrap_or(0);
    let prefix_on_line = before[line_start..].trim_start();
    if !prefix_on_line.is_empty()
        && prefix_on_line.len() <= 3
        && prefix_on_line.chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    // Известное сокращение («т.д.», «г.», «ул.», «руб.», «мин.» и т.п.).
    let token = before
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '«' | '"' | ',' | ';'))
        .next()
        .unwrap_or("")
        .to_lowercase();
    if ABBREVS.contains(&token.as_str()) {
        return true;
    }
    // Одиночная буква перед точкой (инициалы «А. С. Пушкин», «г. Москва»).
    if token.chars().count() == 1 && token.chars().all(|c| c.is_alphabetic()) {
        return true;
    }
    false
}

fn first_sentence_break(s: &str, min_chars: usize, max_chars: usize) -> Option<usize> {
    sentence_breaks(s, max_chars, true)
        .into_iter()
        .find(|&(c_count, _)| c_count >= min_chars)
        .map(|(_, byte_cut)| byte_cut)
}

fn last_sentence_break(s: &str, min_chars: usize, max_chars: usize) -> Option<usize> {
    sentence_breaks(s, max_chars, false)
        .into_iter()
        .rev()
        .find(|&(c_count, _)| c_count >= min_chars)
        .map(|(_, byte_cut)| byte_cut)
}

fn first_pause(s: &str, expired: bool) -> Option<usize> {
    let mut word = None;
    for (n, (i, ch)) in s.char_indices().enumerate() {
        if n < FIRST_MIN_CHARS || !ch.is_whitespace() {
            continue;
        }
        let prefix = s[..i].trim_end();
        let Some(last) = prefix.chars().next_back() else { continue };
        if matches!(last, ';' | ':' | '—' | ',') && (expired || n >= FIRST_CLAUSE_MIN_CHARS) {
            return Some(prefix.len());
        }
        if expired && last.is_alphabetic() {
            word = Some(prefix.len());
        }
    }
    word
}

fn clause_break(s: &str, min_chars: usize, max_chars: usize) -> Option<usize> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let limit = chars.len().min(max_chars);
    // Сначала ищем выраженную паузу: «;», «:», «—», «,» перед пробелом.
    let mut best_clause = None;
    let mut best_space = None;
    for i in min_chars..limit {
        let (byte_idx, ch) = chars[i];
        if matches!(ch, ';' | ':' | '—' | ',') && i + 1 < chars.len() && chars[i + 1].1.is_whitespace() {
            best_clause = Some(byte_idx + ch.len_utf8());
        } else if ch.is_whitespace() {
            best_space = Some(byte_idx);
        }
    }
    best_clause.or(best_space)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_streamer_resamples_16k_24k_48k_across_odd_byte_chunks() {
        for (rate, in_samples, expected_out) in [
            (16000usize, 1600usize, 2400usize),
            (24000usize, 2400usize, 2400usize),
            (48000usize, 4800usize, 2400usize),
        ] {
            let pcm_bytes: Vec<u8> = (0..in_samples)
                .flat_map(|i| ((i as i32 * 7) as i16).to_le_bytes())
                .collect();
            let mut streamer = PcmStreamer::new(rate, PcmFormat::RawPcm).unwrap();
            let mut out = Vec::new();
            // Режем по нечётным кускам (17 байт), чтобы проверить склейку разорванных сэмплов.
            for chunk in pcm_bytes.chunks(17) {
                for frame in streamer.push_bytes(chunk).unwrap() {
                    out.extend(frame);
                }
            }
            for frame in streamer.finish().unwrap() {
                out.extend(frame);
            }
            assert_eq!(out.len(), expected_out, "rate={rate}");
            assert!(streamer.received_audio());
        }
    }

    #[test]
    fn pcm_streamer_parses_chunked_wav_header_and_emits_first_frame_early() {
        let samples: Vec<i16> = (0..2000).map(|i| (i * 5) as i16).collect();
        let data_size = (samples.len() * 2) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(data_size + 36).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&32000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());
        for s in &samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }

        let mut streamer = PcmStreamer::new(24000, PcmFormat::Wav).unwrap();
        let mut first_len = None;
        let mut total = 0usize;
        for chunk in wav.chunks(23) {
            for frame in streamer.push_bytes(chunk).unwrap() {
                if first_len.is_none() {
                    first_len = Some(frame.len());
                }
                total += frame.len();
            }
        }
        for frame in streamer.finish().unwrap() {
            total += frame.len();
        }
        assert_eq!(first_len, Some(FIRST_FRAME_SAMPLES));
        assert_eq!(total, 3000);
    }

    #[test]
    fn native_sentences_keep_decimals_and_flush_the_tail_once() {
        let mut c = SentenceChunker::default();
        c.push("Цена 3.");
        assert!(c.take_sentence().is_none());
        c.push("14 рубля. Следующий ответ");
        assert_eq!(c.take_sentence().as_deref(), Some("Цена 3.14 рубля."));
        assert_eq!(c.finish(), vec!["Следующий ответ"]);
        assert!(c.finish().is_empty());
    }

    #[test]
    fn sentence_chunker_emits_first_sentence_fast_and_coalesces_rest() {
        let mut c = SentenceChunker::default();
        c.push("Сейчас в Петербурге ");
        assert_eq!(c.take_ready(false), None);
        c.push("около 3.14 градуса. ");
        // Не порвало на 3.14, но сразу отдало первое предложение!
        assert_eq!(
            c.take_ready(false).as_deref(),
            Some("Сейчас в Петербурге около 3.14 градуса.")
        );
        // Пока играет первое предложение, из LLM прилетело сразу три предложения:
        c.push("На ул. Невской без осадков, ветер 5 м. в сек. ");
        c.push("К вечеру похолодает до нуля. ");
        c.push("Лучше надеть тёплую куртку и взять зонт на всякий случай. ");
        c.push("Удачного дня!");
        // Должно склеить все готовые предложения в один крупный фрагмент (до «случай.»), а хвост отдать в finish().
        let next = c.take_ready(false).unwrap();
        assert!(next.starts_with("На ул. Невской"), "{next}");
        assert!(next.ends_with("случай."), "{next}");
        let tail = c.finish();
        assert_eq!(tail, vec!["Удачного дня!"]);
    }

    #[test]
    fn sentence_chunker_does_not_split_numbered_list_marker_or_short_interjection() {
        let mut c = SentenceChunker::default();
        c.push("Да. ");
        // Слишком коротко (< 10 симв.) — ждёт продолжения или finish().
        assert_eq!(c.take_ready(false), None);
        c.push("1. Включаю свет в гостиной. Следующий шаг.");
        let first = c.take_ready(false).unwrap();
        assert_eq!(first, "Да. 1. Включаю свет в гостиной.");
        assert_eq!(c.finish(), vec!["Следующий шаг."]);
    }

    #[tokio::test(start_paused = true)]
    async fn first_tts_deadline_survives_more_tokens_and_preserves_partial_word() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = SentenceChunker::default();
        tx.send("Венера похожа ".into()).unwrap();
        let start = tokio::time::Instant::now();
        let more = async {
            tokio::time::sleep(std::time::Duration::from_millis(170)).await;
            tx.send("на Землю разм".into()).unwrap();
        };
        let (parts, ()) = tokio::join!(c.next_batch(&mut rx), more);
        assert_eq!(start.elapsed(), FIRST_WAIT);
        assert_eq!(parts, ["Венера похожа на Землю"]);
        tx.send("ерами и массой.".into()).unwrap();
        drop(tx);
        assert_eq!(c.next_batch(&mut rx).await, ["размерами и массой."]);
        assert!(c.next_batch(&mut rx).await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn first_tts_waits_for_a_safe_cut_after_deadline() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = SentenceChunker::default();
        tx.send("Земля".into()).unwrap();
        let more = async {
            tokio::time::sleep(FIRST_WAIT * 2).await;
            tx.send(" вращается вокр".into()).unwrap();
        };
        let (parts, ()) = tokio::join!(c.next_batch(&mut rx), more);
        assert_eq!(parts, ["Земля вращается"]);
        tx.send("уг Солнца.".into()).unwrap();
        drop(tx);
        assert_eq!(c.next_batch(&mut rx).await, ["вокруг Солнца."]);
    }

    #[test]
    fn first_tts_accepts_final_punctuation_but_not_abbreviations_or_decimals() {
        let mut c = SentenceChunker::default();
        c.push("Марс красный.");
        assert_eq!(c.take_ready(false).as_deref(), Some("Марс красный."));
        for text in ["Расстояние 3.", "Адрес дома ул.", "Учёный Иван А.", "Площадь 12,"] {
            let mut c = SentenceChunker::default();
            c.push(text);
            assert_eq!(c.take_ready(false), None, "{text}");
        }
        let mut c = SentenceChunker::default();
        c.push("Венера похожа на Землю размерами, но");
        assert_eq!(c.take_ready(false).as_deref(), Some("Венера похожа на Землю размерами,"));
        assert_eq!(c.finish(), ["но"]);
    }

    #[test]
    fn sentence_chunker_splits_long_run_on_first_sentence_at_clause() {
        let mut c = SentenceChunker::default();
        c.push("Это очень длинное первое предложение без единой точки в самом начале текста, которое продолжает объяснять детали погоды и ветра по районам города, чтобы колонка не молчала слишком долго ");
        let first = c.take_ready(false).unwrap();
        assert!(first.ends_with(','), "{first}");
        assert!(first.chars().count() >= FIRST_CLAUSE_MIN_CHARS);
    }
}
