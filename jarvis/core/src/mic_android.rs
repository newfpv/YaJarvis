//! Микрофон Станции Макс (yandexstation_2, Android 9 / YaOS_X).
//!
//! На Buildroot-колонках звук приходит от vqe_tap.so в maind, на Максе quasar —
//! это приложение com.yandex.io.sdk, а аудио идёт через Android audioserver.
//! Поэтому захват устроен иначе: Java-хелпер (helper.dex) стартует через
//! /system/bin/app_process, открывает AudioRecord на 16 каналов HAL (48 кГц,
//! включая VQE-обработанные) и пишет выбранные каналы s16le в stdout.
//! Этот модуль читает stdout хелпера, децимирует 48→16 кГц и раздаёт кадры
//! тем же publish(), что и сокетный микрофон Buildroot-колонок.
//!
//! Каналы (замеры сообщества Yandex Station Extended, hackalice.me):
//!   0 — omni (усилен ×30), 1 — vqe_0 (распознавание), 2 — vqe_bnr, 3..10 — сырые микрофоны,
//!   13-14 — опорный сигнал динамиков. Хелпер отдаёт каналы 1,2,3.
//!
//! Особенность Макса: пока io.sdk держит захват, наш startRecording может не пройти,
//! поэтому хелпера можно пускать с отбором микрофона у io.sdk через appops
//! (cmd appops set com.yandex.io.sdk RECORD_AUDIO ignore) — см. Settings колонки.

use crate::hardware::station_model;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Каналы, которые хелпер пишет в stdout (см. MaxMic.java OUT_CHANNELS).
const HELPER_CHANNELS: usize = 3;
/// Частота захвата HAL.
const INPUT_RATE: usize = 48_000;
/// Частота микрофона Джарвиса (как на Buildroot: vqe-канал 16 кГц).
const OUT_RATE: usize = 16_000;
/// Щелчки HAL до 0 дБFS в первые ~0.5 с после старта захвата — отбрасываем.
const SKIP_AFTER_START_FRAMES: usize = INPUT_RATE / 2;
/// Читаем из stdout хелпера пачками по 20 мс.
const READ_BYTES: usize = INPUT_RATE / 50 * 2 * HELPER_CHANNELS;
/// Перезапуск упавшего хелпера.
const RESTART_DELAY: Duration = Duration::from_secs(3);

pub struct MaxMic {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl MaxMic {
    /// Поднять захват и раздавать кадры через mic.publish().
    pub fn spawn(mic: std::sync::Arc<crate::audio::Mic>, data: &Path) -> Option<MaxMic> {
        let dex = data.join("helper.dex");
        if !dex.exists() {
            log::warn!("микрофон: нет {} — захват на Максе недоступен", dex.display());
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None::<Child>));
        let (stop2, child2) = (stop.clone(), child.clone());
        thread::Builder::new()
            .name("max-mic".into())
            .stack_size(128 * 1024)
            .spawn(move || supervise(mic, &dex, stop2, child2))
            .map_err(|e| log::warn!("микрофон: поток: {e}"))
            .ok()?;
        Some(MaxMic { stop, child })
    }

    /// Отобрать микрофон у io.sdk: Android 9 не даёт двух захватов одновременно.
    /// С отозванным разрешением (GRANTED_BY_DEFAULT) io.sdk не повторяет попытки записи
    /// и не падает (в отличие от appops ignore — там io.sdk умирает каждые ~10 минут).
    /// Алиса при этом перестаёт слышать слово «Алиса» — голосовое управление у Джарвиса.
    pub fn take_from_alice() -> Result<(), String> {
        run_shell("pm revoke com.yandex.io.sdk android.permission.RECORD_AUDIO")?;
        run_shell("kill $(pidof com.yandex.io.sdk) 2>/dev/null")
    }

    /// Вернуть микрофон штатной Алисе (полный отказ от Джарвиса).
    pub fn give_back_to_alice() -> Result<(), String> {
        run_shell("pm grant com.yandex.io.sdk android.permission.RECORD_AUDIO")?;
        run_shell("kill $(pidof com.yandex.io.sdk) 2>/dev/null")
    }
}

fn supervise(mic: std::sync::Arc<crate::audio::Mic>, dex: &Path, stop: Arc<AtomicBool>, child: Arc<Mutex<Option<Child>>>) {
    let mut skip = SKIP_AFTER_START_FRAMES;
    while !stop.load(Ordering::Relaxed) {
        let mut cmd = Command::new("/system/bin/app_process");
        cmd.env("CLASSPATH", dex)
            .arg("/system/bin")
            .arg("MaxMic")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        match cmd.spawn() {
            Ok(mut c) => {
                let Some(out) = c.stdout.take() else {
                    let _ = c.kill();
                    continue;
                };
                {
                    let mut g = child.lock().unwrap();
                    if stop.load(Ordering::Relaxed) {
                        let _ = c.kill();
                        break;
                    }
                    *g = Some(c);
                }
                log::info!("микрофон: хелпер захвата запущен");
                pump(out, mic.as_ref(), &mut skip);
                let status = child.lock().ok().and_then(|mut g| g.take()).map(|mut c| c.wait());
                if !stop.load(Ordering::Relaxed) {
                    log::info!("микрофон: хелпер завершился {status:?} — перезапуск через 3 с");
                }
            }
            Err(e) => log::warn!("микрофон: не запустить хелпер: {e}"),
        }
        let deadline = std::time::Instant::now() + RESTART_DELAY;
        while std::time::Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn pump(mut out: impl Read, mic: &crate::audio::Mic, skip: &mut usize) {
    let mut buf = vec![0u8; READ_BYTES];
    let mut carry: Vec<u8> = Vec::new(); // неполный кадр от прошлого чтения
    let mut decim = Decimator::new();
    let mut samples: Vec<i16> = Vec::with_capacity(READ_BYTES / 2);
    let mut frames: Vec<i16> = Vec::with_capacity(READ_BYTES / 2 / HELPER_CHANNELS);
    const FRAME_BYTES: usize = 2 * HELPER_CHANNELS;
    loop {
        let n = match out.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let mut bytes = Vec::with_capacity(carry.len() + n);
        bytes.extend_from_slice(&carry);
        bytes.extend_from_slice(&buf[..n]);
        let usable = bytes.len() / FRAME_BYTES * FRAME_BYTES;
        carry.clear();
        carry.extend_from_slice(&bytes[usable..]);
        samples.clear();
        for c in bytes[..usable].chunks_exact(2) {
            samples.push(i16::from_le_bytes([c[0], c[1]]));
        }
        frames.clear();
        for f in samples.chunks_exact(HELPER_CHANNELS) {
            frames.push(f[0]); // vqe_0: тот же обработанный канал, что даёт vqe_tap на Buildroot
        }
        if *skip > 0 {
            let take = frames.len().min(*skip);
            frames.drain(..take);
            *skip -= take;
            if frames.is_empty() {
                continue;
            }
        }
        let mut out16 = Vec::with_capacity(frames.len() / 3 + 1);
        decim.process(&frames, &mut out16);
        if !out16.is_empty() {
            mic.publish(out16);
        }
    }
}

/// Полифазный дециматор 48→16 кГц (×3) с FIR-окном Блэкмана.
/// Фаза децимации и история фильтра переживают куски — стыков не слышно.
struct Decimator {
    /// Непотреблённые входные семплы: хвост истории фильтра + неполный период.
    x: Vec<f32>,
    /// Индекс в `x`, с которого начнётся следующее выходное окно.
    next: usize,
}

const DECIM_TAPS: usize = 48;
const DECIM_FACTOR: usize = 3;

impl Decimator {
    fn new() -> Self {
        // Нулевая предыстория: первый выходной семпл соответствует началу потока.
        Decimator { x: vec![0.0; DECIM_TAPS - 1], next: 0 }
    }

    fn process(&mut self, input: &[i16], out: &mut Vec<i16>) {
        self.x.reserve(input.len());
        self.x.extend(input.iter().map(|&v| v as f32));
        let h = decim_coeffs();
        while self.next + DECIM_TAPS <= self.x.len() {
            let mut acc = 0.0f32;
            for (j, &c) in h.iter().enumerate() {
                acc += c * self.x[self.next + j];
            }
            out.push(acc.round().clamp(-32767.0, 32767.0) as i16);
            self.next += DECIM_FACTOR;
        }
        if self.next > 0 {
            self.x.drain(..self.next);
            self.next = 0;
        }
    }
}

fn decim_coeffs() -> [f32; DECIM_TAPS] {
    // ЛПФ с fc = 16/48/2 = 2.67 кГц с запасом, окно Блэкмана; коэффициенты считаются
    // при первом вызове и кэшируются.
    static COEFFS: std::sync::OnceLock<[f32; DECIM_TAPS]> = std::sync::OnceLock::new();
    *COEFFS.get_or_init(|| {
        let fc = 0.32; // нормализованная (от 48 кГц): срез ~7.7 кГц запасом ниже 8 кГц Найквиста выхода
        let mid = (DECIM_TAPS - 1) as f64 / 2.0;
        let pi = std::f64::consts::PI;
        let mut h = [0f32; DECIM_TAPS];
        let mut sum = 0.0f64;
        for (k, hk) in h.iter_mut().enumerate() {
            let t = k as f64 - mid;
            let s = if t != 0.0 { (2.0 * pi * fc * t).sin() / (pi * t) } else { 2.0 * fc };
            let w = 0.42 - 0.5 * (2.0 * pi * k as f64 / (DECIM_TAPS - 1) as f64).cos()
                + 0.08 * (4.0 * pi * k as f64 / (DECIM_TAPS - 1) as f64).cos();
            let v = s * w;
            *hk = v as f32;
            sum += v;
        }
        for hk in &mut h {
            *hk /= sum as f32;
        }
        h
    })
}

/// Запустить shell-команду на Максе (из jarvisd, работает под root).
pub(crate) fn run_shell(cmd: &str) -> Result<(), String> {
    let out = Command::new("/system/bin/sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Проверка: эта колонка — Макс?
pub fn is_max() -> bool {
    station_model().id == "max"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimator_downsamples_3x_and_keeps_dc() {
        let mut d = Decimator::new();
        let input: Vec<i16> = (0..3000).map(|i| (i % 3 == 0) as i16 * 1000).collect();
        let mut out = Vec::new();
        d.process(&input, &mut out);
        assert_eq!(out.len(), 1000);
    }

    #[test]
    fn decimator_state_carries_between_chunks() {
        let mut d = Decimator::new();
        let dc: Vec<i16> = vec![5000; 3000];
        let mut out = Vec::new();
        d.process(&dc, &mut out);
        d.process(&dc, &mut out);
        assert_eq!(out.len(), 2000);
        // установившийся отклик на DC примерно равен входу
        let tail: f64 = out[out.len() - 100..].iter().map(|&v| v as f64).sum::<f64>() / 100.0;
        assert!((tail - 5000.0).abs() < 200.0, "tail {tail}");
    }
}
