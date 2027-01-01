//! Журнал, который переживает перезагрузку: строки журнала ядра копятся в памяти и редко дописываются
//! в `journal/jarvis.log` в папке данных. Бережёт флеш: запись не чаще раза в 5 минут (после
//! предупреждения — раза в минуту), не больше 256 КБ в час, два файла по 256 КБ. Ключи, адреса и
//! длинные реплики вырезаются ещё до записи. Забрать: `jarvisd logs-export`.

use crate::web::diagnostics::{collect_secrets, private_words, redact_secrets, scrub_personal};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const PENDING_MAX: usize = 64 << 10;
const FILE_MAX: u64 = 256 << 10;
const HOUR_MAX: usize = 256 << 10;
const EVERY: u64 = 300;
const EVERY_URGENT: u64 = 60;
pub(crate) const TRANSCRIPT: &str = "STT [transcript]";

/// Форматы текущего ядра и старых журналов, где команда ещё не помечалась как STT.
pub(crate) fn contains_transcript(line: &str) -> bool {
    line.contains(TRANSCRIPT) || [
        "Джарвис: «", "Джарвис: быстрая команда «", "распознаватель услышал «",
        "инструмент: «", "пользователь сказал «", "реплике пользователя: «",
        "реплика пользователя «", "set_alarm (фраза: «", "end_conversation отклонён (turn=",
    ].iter().any(|marker| line.contains(marker))
}

/// Скрываем и старые записи из ротированных журналов. В тексте фразы
/// переводы строк экранированы при записи, одна фраза занимает одну строку.
pub(crate) fn without_transcripts(text: &str) -> std::borrow::Cow<'_, str> {
    if !contains_transcript(text) {
        return text.into();
    }
    text.split_inclusive('\n').filter(|line| !contains_transcript(line)).collect::<String>().into()
}

const DIR: &str = "journal";
const FILE: &str = "jarvis.log";

#[derive(Default)]
struct Keeper {
    pending: VecDeque<String>,
    bytes: usize,
    dropped: usize,
    urgent: bool,
    flushed_at: u64,
    hour_at: u64,
    hour_bytes: usize,
}

impl Keeper {
    fn push(&mut self, urgent: bool, line: String) {
        self.urgent |= urgent;
        self.bytes += line.len();
        self.pending.push_back(line);
        while self.bytes > PENDING_MAX {
            let Some(old) = self.pending.pop_front() else { break };
            self.bytes -= old.len();
            self.dropped += 1;
        }
    }

    /// Пора ли писать на флеш; `now` — секунды работы ядра.
    fn due(&self, now: u64) -> bool {
        let pause = if self.urgent { EVERY_URGENT } else { EVERY };
        !self.pending.is_empty() && now.saturating_sub(self.flushed_at) >= pause
    }

    /// Накопленное одним куском. Сверх часовой нормы строки пропадают, их число пишется следующим.
    fn take(&mut self, now: u64) -> Option<String> {
        if now.saturating_sub(self.hour_at) >= 3600 {
            (self.hour_at, self.hour_bytes) = (now, 0);
        }
        (self.flushed_at, self.urgent) = (now, false);
        if self.pending.is_empty() {
            return None;
        }
        if self.hour_bytes + self.bytes > HOUR_MAX {
            self.dropped += self.pending.len();
            self.pending.clear();
            self.bytes = 0;
            return None;
        }
        let mut text = String::with_capacity(self.bytes + 64);
        if self.dropped > 0 {
            text.push_str(&format!("… пропущено строк: {}\n", self.dropped));
            self.dropped = 0;
        }
        text.extend(self.pending.drain(..));
        self.hour_bytes += text.len();
        self.bytes = 0;
        Some(text)
    }
}

struct Journal {
    dir: PathBuf,
    keeper: Mutex<Keeper>,
    /// Порядок записи в файл.
    writing: Mutex<()>,
    started: Instant,
}

static JOURNAL: OnceLock<Journal> = OnceLock::new();

/// Дописать в файл, сменив его, когда он заполнился. Права — только для владельца.
fn append(dir: &Path, text: &str, max: u64) -> std::io::Result<()> {
    let path = dir.join(FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() + text.len() as u64 > max) {
        std::fs::rename(&path, dir.join(format!("{FILE}.1")))?;
    }
    std::fs::create_dir_all(dir)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(0o600);
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    opts.open(&path)?.write_all(text.as_bytes())
}

fn clean(text: &str, secrets: &[String], words: &[String]) -> String {
    scrub_personal(&redact_secrets(&without_transcripts(text), secrets), words)
}

/// Строка журнала ядра (уже со временем и переводом строки).
pub fn push(level: log::Level, line: &str) {
    if line.contains(TRANSCRIPT) {
        return;
    }
    if let Some(journal) = JOURNAL.get()
        && let Ok(mut keeper) = journal.keeper.try_lock()
    {
        keeper.push(level <= log::Level::Warn, line.to_owned());
    }
}

/// Записать накопленное сейчас (перед выходом и из сторожевого потока).
pub fn flush() {
    let Some(journal) = JOURNAL.get() else { return };
    let Ok(_order) = journal.writing.try_lock() else { return };
    let now = journal.started.elapsed().as_secs();
    let Some(text) = journal.keeper.try_lock().ok().and_then(|mut k| k.take(now)) else { return };
    // Ошибку записи не пишем в журнал: это зациклило бы его самого.
    let _ = append(&journal.dir, &clean(&text, &[], &[]), FILE_MAX);
}

#[cfg(unix)]
extern "C" fn flush_at_exit() {
    flush();
}

pub fn start(data_dir: &Path) {
    let journal = Journal {
        dir: data_dir.join(DIR),
        keeper: Mutex::default(),
        writing: Mutex::default(),
        started: Instant::now(),
    };
    if JOURNAL.set(journal).is_err() {
        return;
    }
    // Любой выход через exit(): остановка, перезапуск из панели, сторож.
    #[cfg(unix)]
    unsafe {
        libc::atexit(flush_at_exit);
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        push(log::Level::Error, &format!("паника: {info}\n"));
        flush();
        previous(info);
    }));
    let _ = std::thread::Builder::new().name("logkeep".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(20));
            #[cfg(unix)]
            trim_live_log(Path::new("/tmp/jarvisd/jarvisd.log"), 2 << 20);
            let due = JOURNAL.get().is_some_and(|j| {
                j.keeper.lock().is_ok_and(|k| k.due(j.started.elapsed().as_secs()))
            });
            if due {
                flush();
            }
        }
    });
}

/// Живой журнал лежит в оперативной памяти, а прежде начинался заново только с перезапуском ядра.
/// Пишут в него в режиме дополнения, поэтому обрезать можно на месте: остаётся последняя половина.
#[cfg_attr(not(unix), allow(dead_code))]
fn trim_live_log(path: &Path, limit: u64) {
    use std::io::{Read, Seek, SeekFrom, Write};
    if !std::fs::metadata(path).is_ok_and(|m| m.len() > limit) {
        return;
    }
    let trimmed = (|| {
        let mut file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        file.seek(SeekFrom::End(-((limit / 2) as i64)))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        let start = tail.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        file.set_len(0)?;
        std::fs::OpenOptions::new().append(true).open(path)?.write_all(&tail[start..])
    })();
    if let Err(error) = trimmed {
        log::warn!("журнал: не удалось обрезать ({error})");
    }
}

/// Значения настроек плагинов, которые нельзя выносить с колонки.
fn private_values(value: &Value, secret: bool, out: &mut Vec<String>) {
    const WORDS: &[&str] = &["token", "key", "password", "secret", "cookie", "link", "url", "auth", "session", "email"];
    match value {
        Value::String(s) if secret && s.len() >= 6 => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| private_values(v, secret, out)),
        Value::Object(map) => {
            for (key, v) in map {
                let key = key.to_ascii_lowercase();
                private_values(v, secret || WORDS.iter().any(|w| key.contains(w)), out);
            }
        }
        _ => {}
    }
}

/// Секреты и личные слова из настроек. Настройки только читаются.
pub(crate) fn known_secrets(data_dir: &Path) -> (Vec<String>, Vec<String>) {
    let settings: crate::settings::Settings =
        crate::secrets::read_decrypted(data_dir, &data_dir.join("settings.json"))
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
    let mut secrets = collect_secrets(&settings);
    if let Some(state) = crate::secrets::read_decrypted(data_dir, &data_dir.join("plugins.json")) {
        private_values(&state, false, &mut secrets);
    }
    for entry in std::fs::read_dir(data_dir.join("plugins")).into_iter().flatten().flatten() {
        if let Some(data) = crate::secrets::read_decrypted(data_dir, &entry.path().join("data.json")) {
            private_values(&data, false, &mut secrets);
        }
    }
    for entry in std::fs::read_dir(data_dir.join("plugins-data")).into_iter().flatten().flatten() {
        if let Some(data) = crate::secrets::read_decrypted(data_dir, &entry.path()) {
            private_values(&data, false, &mut secrets);
        }
    }
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    (secrets, private_words(&settings))
}

fn saved(data_dir: &Path) -> String {
    let dir = data_dir.join(DIR);
    let read = |name: String| std::fs::read(dir.join(name)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    read(format!("{FILE}.1")) + &read(FILE.into())
}

/// Последние строки сохранённого журнала для отчёта диагностики.
pub fn tail(data_dir: &Path, lines: usize) -> String {
    let text = saved(data_dir);
    let all: Vec<&str> = text.lines().collect();
    if all.is_empty() {
        return "(пусто)".into();
    }
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Строки jarvisd.sh о запусках колонки: по ним видно, сработал ли автозапуск после перезагрузки (#369).
pub fn boot_log(data_dir: &Path) -> String {
    let text = std::fs::read(data_dir.join("boot.log")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    if text.trim().is_empty() { "(пусто)".into() } else { text.trim_end().to_string() }
}

/// Всё для разбора поломки одним текстом: сохранённый журнал и журнал текущего запуска, без секретов.
pub fn export(data_dir: &Path, runtime_log: &Path) -> String {
    let (secrets, words) = known_secrets(data_dir);
    let read = |path: &Path| std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    // супервизор сменяет файл по достижении мегабайта
    let mut rotated = runtime_log.as_os_str().to_owned();
    rotated.push(".1");
    let current = read(Path::new(&rotated)) + &read(runtime_log);
    let previous = read(&data_dir.join("jarvisd.prev.log"));
    let mut out = format!(
        "==== журнал jarvisd, формат jarvis-logs-export-v1 ====\n==== сохранённый журнал ====\n{}\n==== перед последней остановкой ====\n{previous}\n==== запуски колонки (boot.log) ====\n{}\n==== текущий запуск ====\n{current}",
        saved(data_dir),
        boot_log(data_dir)
    );
    out = clean(&out, &secrets, &words);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_plugin_commands_are_filtered_without_losing_timings() {
        let lines = "STT elapsed_ms=98\nДжарвис: «контрольная фраза» — голосовая команда плагина (перехват до модели)\nинструмент: «проверка» → Алисе\nвремя ответа 200 мс\n";
        assert_eq!(without_transcripts(lines), "STT elapsed_ms=98\nвремя ответа 200 мс\n");
    }

    #[test]
    fn transcript_is_absent_from_export_including_rotated_and_previous_logs() {
        let dir = folder("transcript");
        let text = "info STT [transcript] turn=1 test-phrase-73\nSTT elapsed_ms=240\n";
        for name in ["jarvisd.log", "jarvisd.log.1", "jarvisd.prev.log"] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        assert_eq!(clean(text, &[], &[]), "STT elapsed_ms=240\n");
        let report = export(&dir, &dir.join("jarvisd.log"));
        assert!(!report.contains("test-phrase-73"));
        assert_eq!(report.matches("elapsed_ms=240").count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_log_keeps_only_its_tail() {
        let dir = std::env::temp_dir().join(format!("jarvis-trim-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("jarvisd.log");
        // Пишет чужой процесс и о нашей обрезке не знает.
        let mut writer = std::fs::OpenOptions::new().create(true).append(true).open(&log).unwrap();
        for i in 0..100 { writeln!(writer, "строка {i}").unwrap(); }
        trim_live_log(&log, 1 << 20);
        assert!(std::fs::metadata(&log).unwrap().len() > 1000, "ещё маленький");
        trim_live_log(&log, 1000);
        writeln!(writer, "дальше").unwrap();
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.starts_with("строка ") && text.ends_with("строка 99\nдальше\n") && text.len() <= 520, "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-logkeep-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_rarely_and_sooner_after_a_warning() {
        let mut k = Keeper::default();
        assert!(!k.due(1000), "писать нечего");
        k.push(false, "a\n".into());
        assert!(!k.due(EVERY - 1));
        assert!(k.due(EVERY));
        k.push(true, "b\n".into());
        assert!(k.due(EVERY_URGENT));
        assert_eq!(k.take(EVERY_URGENT).unwrap(), "a\nb\n");
        assert!(!k.due(EVERY_URGENT + EVERY));
    }

    #[test]
    fn memory_and_hourly_flash_budget_are_bounded() {
        let mut k = Keeper::default();
        let line = "x".repeat(1023) + "\n";
        for _ in 0..PENDING_MAX / 1024 + 10 {
            k.push(false, line.clone());
        }
        assert!(k.bytes <= PENDING_MAX);
        assert!(k.take(10).unwrap().starts_with("… пропущено строк: 10\n"));
        let mut written = PENDING_MAX;
        for minute in 1..20 {
            for _ in 0..PENDING_MAX / 1024 {
                k.push(true, line.clone());
            }
            written += k.take(10 + minute * 60).map_or(0, |t| t.len());
        }
        assert!(written <= HOUR_MAX + 1024, "{written}");
        k.push(false, "после паузы\n".into());
        assert!(k.take(3700).unwrap().contains("после паузы"));
    }

    #[test]
    fn file_rotates_and_stays_private() {
        let dir = folder("rotate").join(DIR);
        append(&dir, "one\n", 8).unwrap();
        append(&dir, "two\n", 8).unwrap();
        append(&dir, "three\n", 8).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("jarvis.log.1")).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "three\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn export_hides_secrets_from_settings_and_plugins() {
        let data = folder("export");
        std::fs::write(data.join("settings.json"), r#"{"ha_bridge_token":"bridge-secret-value"}"#).unwrap();
        std::fs::write(
            data.join("plugins.json"),
            r#"{"yandex-music":{"enabled":true,"settings":{"token":"music-secret-value","note":"обычный текст"}}}"#,
        )
        .unwrap();
        let log = data.join("run.log");
        std::fs::write(&log, "a bridge-secret-value b music-secret-value c yandex-music обычный текст\n").unwrap();
        append(&data.join(DIR), "старое: token=abcdef123456\n", FILE_MAX).unwrap();
        assert_eq!(boot_log(&data), "(пусто)");
        std::fs::write(data.join("boot.log"), "2026-12-29 10:00:00 uptime=12.3 boot: maind=нет\n").unwrap();
        let out = export(&data, &log);
        assert!(out.contains("(boot.log) ====\n2026-12-29 10:00:00 uptime=12.3 boot: maind=нет"), "{out}");
        assert!(!out.contains("bridge-secret-value") && !out.contains("music-secret-value"), "{out}");
        assert!(!out.contains("abcdef123456"), "{out}");
        assert!(out.contains("yandex-music обычный текст"));
        assert!(out.contains("jarvis-logs-export-v1"), "метка формата для скриптов выгрузки");
        assert!(tail(&data, 10).contains("старое"));
    }
}
