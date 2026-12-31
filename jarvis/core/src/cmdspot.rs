//! Мгновенные команды во время разговора: «стоп», «хватит», «пауза», «громче», «тише». Их слышит
//! штатный распознаватель команд Станции (программа spotcmd рядом с ядром) прямо на колонке,
//! без интернета и без расшифровки. Запущен он только пока Джарвис занят: в остальное время
//! процессор не тратится.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

pub type OnHit = Arc<dyn Fn(String, Option<f32>, Ear) + Send + Sync>;

/// С какими порогами модель команд слушает «стоп» и «пауза».
///
/// Модель сообщает о слове сразу, как уверенность дошла до порога, и начинает счёт заново. Поэтому
/// число в ответе всегда чуть выше порога и не показывает, насколько ясно слово прозвучало: поднять
/// планку потом нельзя, её выбирают при запуске (#409).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ear {
    /// Джарвис говорит или звенит таймер: остановить важнее, чем ослышаться.
    #[default]
    Keen,
    /// Играет музыка: слово из песни не должно её выключать.
    Music,
    /// Тишина: пороги завода.
    Factory,
}

impl Ear {
    pub fn now(talking: bool, ringing: bool, music: impl FnOnce() -> bool) -> Self {
        if talking || ringing { Ear::Keen } else if music() { Ear::Music } else { Ear::Factory }
    }

    fn thresholds(self) -> Option<(&'static str, &'static str)> {
        match self {
            Ear::Keen => Some(("0.30", "0.45")),
            Ear::Music => Some(("0.55", "0.55")),
            Ear::Factory => None,
        }
    }
}

/// Столько тихо, прежде чем модель перезапустится со строгими порогами.
const STRICTER_AFTER: Duration = Duration::from_secs(2);

pub(crate) fn parse_hit_line(line: &str) -> Option<(String, Option<f32>)> {
    let rest = line.strip_prefix("HIT ")?;
    let (raw_phrase, raw_conf) = match rest.split_once('\t') {
        Some((p, c)) => (p, Some(c)),
        None => (rest, None),
    };
    let phrase = raw_phrase.trim();
    if phrase.is_empty() {
        return None;
    }
    let conf = raw_conf
        .and_then(|c| c.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    Some((phrase.to_string(), conf))
}

#[derive(Default)]
struct St {
    child: Option<u32>,
    feed: Option<SyncSender<Vec<i16>>>,
    last_on: Option<Instant>,
    broken: Option<Instant>, // последний неудачный запуск: не перезапускать с нарастающей задержкой
    fail_streak: u32,
    /// С какими порогами запущена (или запустится) программа и с каких пор хватило бы более строгих.
    ear: Ear,
    stricter_since: Option<Instant>,
    /// Запущенный распознаватель ждёт три канала (основной, BNR, сырой), а не один.
    ch3: bool,
    /// Какую из моделей-кандидатов сейчас пробуем.
    model_idx: usize,
    /// Библиотека отвергла все модели: больше не запускаем, пока ядро не перезапустят.
    exhausted: bool,
}

/// spotcmd завершается с кодом 3, если библиотека прошивки не открыла модель.
const EXIT_MODEL_REJECTED: i32 = 3;

const QUASAR_LIBS: &str = "/system/vendor/quasar/libs";
#[cfg(any(target_os = "linux", test))]
const LIB_DIRS: &[&str] = &[
    "/system/vendor/quasar/libs",
    "/system/vendor/quasar/lib",
    "/system/vendor/lib64",
    "/system/vendor/lib",
    "/system/lib64",
    "/system/lib",
    "/usr/lib",
];

pub(crate) fn quasar_ld_library_path(existing: Option<&str>) -> String {
    let Some(existing) = existing.map(str::trim).filter(|s| !s.is_empty()) else {
        return QUASAR_LIBS.into();
    };
    if existing.split(':').any(|p| p == QUASAR_LIBS) {
        existing.into()
    } else {
        format!("{QUASAR_LIBS}:{existing}")
    }
}

pub(crate) fn runtime_ld_library_path(existing: Option<&str>) -> String {
    let base = quasar_ld_library_path(existing);
    let mut parts: Vec<String> = base.split(':').map(str::to_string).collect();
    for dir in ["/system/vendor/quasar/lib", "/system/vendor/lib64", "/system/vendor/lib"] {
        if Path::new(dir).is_dir() && !parts.iter().any(|p| p == dir) {
            parts.push(dir.to_string());
        }
    }
    parts.join(":")
}

fn retry_delay(fail_streak: u32) -> Duration {
    match fail_streak {
        0 | 1 => Duration::from_secs(60),
        2 => Duration::from_secs(300),
        _ => Duration::from_secs(1800),
    }
}

fn format_spotcmd_stderr(raw: &str) -> String {
    let joined = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let mut out: String = joined.chars().take(600).collect();
    if joined.chars().count() > 600 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotter_frames_follow_alice_channel_layout() {
        let pcm = [10i16, 20];
        let multi = [[1i16, 2, 3], [4, 5, 6]];
        assert_eq!(spot_frame(&pcm, Some(&multi), false), vec![10, 20]);
        assert_eq!(spot_frame(&pcm, Some(&multi), true), vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(spot_frame(&pcm, None, true), vec![10, 10, 10, 20, 20, 20]);
        let dir = std::env::temp_dir().join(format!("jarvis-spotcmd-ch3-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old"), b"ELF spotcmd mono").unwrap();
        std::fs::write(dir.join("new"), b"ELF getenv JARVIS_SPOT_CH3 x").unwrap();
        assert!(!spotcmd_knows_ch3(&dir.join("old")));
        assert!(spotcmd_knows_ch3(&dir.join("new")));
        assert!(!spotcmd_knows_ch3(&dir.join("missing")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_elf_abi_instead_of_kernel_architecture() {
        let path = std::env::temp_dir().join(format!("jarvis-spot-elf-{}", crate::settings::rand_hex(6)));
        let mut header = [0; 20];
        header[..6].copy_from_slice(b"\x7fELF\x01\x01");
        header[18] = 40;
        std::fs::write(&path, header).unwrap();
        assert_eq!(elf_arch(&path), Some((1, 40)));
        header[4] = 2;
        header[18] = 183;
        std::fs::write(&path, header).unwrap();
        assert_eq!(elf_arch(&path), Some((2, 183)));
        std::fs::write(&path, b"not ELF").unwrap();
        assert_eq!(elf_arch(&path), None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ld_library_path_backoff_and_stderr_formatting() {
        assert_eq!(quasar_ld_library_path(None), "/system/vendor/quasar/libs");
        assert_eq!(quasar_ld_library_path(Some("")), "/system/vendor/quasar/libs");
        assert_eq!(
            quasar_ld_library_path(Some("/vendor/lib")),
            "/system/vendor/quasar/libs:/vendor/lib"
        );
        assert_eq!(
            quasar_ld_library_path(Some("/system/vendor/quasar/libs:/vendor/lib")),
            "/system/vendor/quasar/libs:/vendor/lib"
        );

        assert_eq!(retry_delay(0), Duration::from_secs(60));
        assert_eq!(retry_delay(1), Duration::from_secs(60));
        assert_eq!(retry_delay(2), Duration::from_secs(300));
        assert_eq!(retry_delay(3), Duration::from_secs(1800));
        assert_eq!(retry_delay(10), Duration::from_secs(1800));

        assert_eq!(format_spotcmd_stderr("\n  spotcmd: err1 \n\n  err2  \n"), "spotcmd: err1 | err2");
        let long = "x".repeat(650);
        let clipped = format_spotcmd_stderr(&long);
        assert_eq!(clipped.chars().count(), 601);
        assert!(clipped.ends_with('…'));

        let sample = serde_json::json!({
            "models": [
                {"type": "activation/alisa", "path": "/data/quasar/spotter_model/alisa"},
                {"type": "command", "path": "/data/quasar/spotter_model/cmd"}
            ]
        });
        assert_eq!(
            model_by_type(&sample, "activation/alisa"),
            Some(Path::new("/data/quasar/spotter_model/alisa"))
        );
        assert_eq!(
            model_by_type(&sample, "command"),
            Some(Path::new("/data/quasar/spotter_model/cmd"))
        );
        assert_eq!(model_by_type(&sample, "unknown"), None);
        let dir = std::env::temp_dir().join(format!("jarvis-spotcmd-act-{}", crate::settings::rand_hex(6)));
        let qdata = dir.join("quasar_data");
        let root_a = dir.join("spotter_a");
        let root_b = dir.join("spotter_b");
        std::fs::create_dir_all(root_a.join("activation/alisa")).unwrap();
        std::fs::write(root_a.join("activation/alisa/flags.txt"), "ok").unwrap();
        std::fs::create_dir_all(root_b.join("ru/yandex")).unwrap();
        std::fs::write(root_b.join("ru/yandex/flags.txt"), "ok").unwrap();
        std::fs::create_dir_all(&qdata).unwrap();
        std::fs::write(
            qdata.join("spotter.json"),
            serde_json::json!({"models":[{"type":"alice","path":root_b.join("ru/yandex")}]}).to_string(),
        )
        .unwrap();

        let cfg_path = qdata.join("spotter.json");
        let found_alice = activation_model_dir_in("alisa", &[&cfg_path], &[&root_b]);
        assert_eq!(found_alice.as_deref(), Some(root_b.join("ru/yandex").as_path()));
        let found_yandex = activation_model_dir_in("yandex", &[], &[&root_b]);
        assert_eq!(found_yandex.as_deref(), Some(root_b.join("ru/yandex").as_path()));
        let found_std = activation_model_dir_in("alisa", &[], &[&root_a]);
        assert_eq!(found_std.as_deref(), Some(root_a.join("activation/alisa").as_path()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn activation_models_accept_numbered_variants_but_not_auxiliary_networks() {
        let root = std::env::temp_dir().join(format!("jarvis-activation-{}", crate::settings::rand_hex(6)));
        let alisa = root.join("activation/alisa");
        let yandex = root.join("activation/yandex");
        let add = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("flags.txt"), "ok").unwrap();
        };
        add(&alisa.join("verifier-model"));
        add(&yandex.join("counteractivation-features"));
        assert!(activation_model_dir_in("alisa", &[], &[&root]).is_none());
        assert!(activation_model_dir_in("yandex", &[], &[&root]).is_none());
        add(&alisa.join("1"));
        add(&alisa.join("0"));
        add(&yandex.join("1"));
        assert_eq!(activation_model_dir_in("alice", &[], &[&root]), Some(alisa.join("0")));
        assert_eq!(activation_model_dir_in("yandex", &[], &[&root]), Some(yandex.join("1")));
        let cfg = root.join("spotter.json");
        std::fs::write(&cfg, serde_json::json!({"type":"activation/alisa","path":alisa.join("1")}).to_string()).unwrap();
        assert_eq!(activation_model_dir_in("alisa", &[&cfg], &[&root]), Some(alisa.join("1")));
        add(&alisa);
        assert_eq!(activation_model_dir_in("alisa", &[], &[&root]), Some(alisa));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn composite_multiflags_model_beats_its_numbered_parts() {
        // Новая Миди (libyandex_spotter.so): alisa/multiflags.txt собирает части 0/ и 1/.
        // Часть 0 сама по себе библиотека не открывает — раньше брали именно её.
        let root = std::env::temp_dir().join(format!("jarvis-multiflags-{}", crate::settings::rand_hex(6)));
        let alisa = root.join("activation/alisa");
        for part in ["0", "1", "10"] {
            std::fs::create_dir_all(alisa.join(part)).unwrap();
            std::fs::write(alisa.join(part).join("flags.txt"), "ok").unwrap();
        }
        std::fs::create_dir_all(alisa.join("verifier-model")).unwrap();
        std::fs::write(alisa.join("verifier-model/flags.txt"), "ok").unwrap();
        // без multiflags — по порядку номеров, вспомогательные сети не берём
        assert_eq!(
            activation_model_dirs_in("alisa", &[], &[&root]),
            vec![alisa.join("0"), alisa.join("1"), alisa.join("10")]
        );
        std::fs::write(alisa.join("multiflags.txt"), "ok").unwrap();
        assert!(model_ready(&alisa));
        assert_eq!(activation_model_dir_in("alisa", &[], &[&root]), Some(alisa.clone()));
        assert_eq!(
            activation_model_dirs_in("alice", &[], &[&root]),
            vec![alisa.clone(), alisa.join("0"), alisa.join("1"), alisa.join("10")]
        );
        // spotter.json Яндекса указывает на папку — тоже берём её целиком первой, без повторов
        let cfg = root.join("spotter.json");
        std::fs::write(&cfg, serde_json::json!({"models":[{"type":"activation/alisa","path":alisa}]}).to_string()).unwrap();
        assert_eq!(
            activation_model_dirs_in("alisa", &[&cfg], &[&root]),
            vec![alisa.clone(), alisa.join("0"), alisa.join("1"), alisa.join("10")]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn activation_models_skip_vad_submodels_on_midi_layout() {
        // Реальная раскладка Миди: alisa/multiflags.txt (с «human-vad» в version),
        // alisa/0 — модель «алиса», alisa/1 — seam-vad-decoder (<speech_started>/<speech_finished>).
        let root = std::env::temp_dir().join(format!("jarvis-midi-vad-{}", crate::settings::rand_hex(6)));
        let alisa = root.join("activation/alisa");
        std::fs::create_dir_all(alisa.join("0")).unwrap();
        std::fs::create_dir_all(alisa.join("1")).unwrap();
        std::fs::create_dir_all(alisa.join("2")).unwrap();
        std::fs::write(
            alisa.join("multiflags.txt"),
            "n-configs 2\nversion ru-RU-cucumber-alisa-04Apr24-verifier-human-vad-50k\n",
        ).unwrap();
        std::fs::write(
            alisa.join("0/flags.txt"),
            "spotter-type chen14\nuse-vad false\nversion ru-RU-minispeakers-alisa-23May23-attention-fp16\n",
        ).unwrap();
        std::fs::write(alisa.join("0/words.txt"), "filler 0\nалиса 1\n").unwrap();
        // 1/ отсеивается и по spotter-type/version, и по words.txt
        std::fs::write(
            alisa.join("1/flags.txt"),
            "spotter-type seam-vad-decoder\nversion vad-human-detector-20Oct23-50k-rt\n",
        ).unwrap();
        std::fs::write(alisa.join("1/words.txt"), "<speech_finished> 0\n<speech_started> 1\n").unwrap();
        // 2/ отсеивается только по words.txt со служебными тегами
        std::fs::write(alisa.join("2/flags.txt"), "spotter-type chen14\n").unwrap();
        std::fs::write(alisa.join("2/words.txt"), "filler 0\n<speech_started> 1\n").unwrap();

        assert_eq!(
            activation_model_dirs_in("alisa", &[], &[&root]),
            vec![alisa.clone(), alisa.join("0")]
        );
        // Даже если spotter.json прямо укажет на VAD-подмодель, она не попадёт в кандидаты.
        let cfg = root.join("spotter.json");
        std::fs::write(&cfg, serde_json::json!({"models":[{"type":"activation/alisa","path":alisa.join("1")}]}).to_string()).unwrap();
        assert_eq!(
            activation_model_dirs_in("alisa", &[&cfg], &[&root]),
            vec![alisa.clone(), alisa.join("0")]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detects_userland_arch_across_quasar_fallbacks() {
        let dir = std::env::temp_dir().join(format!("jarvis-spot-arch-{}", crate::settings::rand_hex(6)));
        let libs = dir.join("libs");
        let alt = dir.join("lib");
        std::fs::create_dir_all(&libs).unwrap();
        std::fs::create_dir_all(&alt).unwrap();

        let make_elf = |class: u8, machine: u16| -> Vec<u8> {
            let mut header = [0u8; 20];
            header[..6].copy_from_slice(b"\x7fELF\x01\x01");
            header[4] = class;
            header[18..20].copy_from_slice(&machine.to_le_bytes());
            header.to_vec()
        };

        let maind = dir.join("maind");
        let tap = dir.join("vqe_tap.so");

        // 1) Loader fallback when no ELFs exist
        assert_eq!(detect_userland_arch_in(&[&maind, &tap], &[&libs, &alt], true, false), Some((1, 40)));
        assert_eq!(detect_userland_arch_in(&[&maind, &tap], &[&libs, &alt], false, true), Some((2, 183)));
        assert_eq!(detect_userland_arch_in(&[&maind, &tap], &[&libs, &alt], false, false), None);

        // 2) vqe_tap.so fallback
        std::fs::write(&tap, make_elf(2, 183)).unwrap();
        assert_eq!(detect_userland_arch_in(&[&maind, &tap], &[&libs, &alt], true, false), Some((2, 183)));

        // 3) maind overrides vqe_tap.so
        std::fs::write(&maind, make_elf(1, 40)).unwrap();
        assert_eq!(detect_userland_arch_in(&[&maind, &tap], &[&libs, &alt], false, true), Some((1, 40)));

        // 4) Candidate .so in alt dir overrides maind
        std::fs::write(alt.join("libquasar_spotter.so"), make_elf(2, 183)).unwrap();
        assert_eq!(detect_userland_arch_in(&[&maind, &tap], &[&libs, &alt], true, false), Some((2, 183)));

        // 5) libyandex_evil.so in primary dir wins first
        std::fs::write(libs.join("libyandex_evil.so"), make_elf(1, 40)).unwrap();
        assert_eq!(detect_userland_arch_in(&[&maind, &tap], &[&libs, &alt], false, true), Some((1, 40)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn talk_and_alarm_come_before_music() {
        assert_eq!(Ear::now(true, false, || true), Ear::Keen);
        assert_eq!(Ear::now(false, true, || true), Ear::Keen);
        assert_eq!(Ear::now(false, false, || true), Ear::Music);
        assert_eq!(Ear::now(false, false, || false), Ear::Factory);
    }

    /// Программа получает пороги при запуске. Чуткие нужны сразу, строгие подождут: вдруг разговор продолжится.
    #[cfg(unix)]
    #[test]
    fn thresholds_follow_what_is_happening() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("jarvis-ear-spot-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("spotcmd");
        std::fs::write(&path, "#!/bin/sh\nprintf 'HIT %s/%s\\t0.5\\n' \"$JARVIS_SPOT_STOP_THR\" \"$JARVIS_SPOT_PAUSE_THR\"\nexec cat >/dev/null\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let spot = CmdSpotter {
            path, models: Arc::default(), label: "команды", words: None,
            on_hit: Arc::new(move |started, _, ear| { let _ = tx.lock().unwrap().send((started, ear)); }),
            st: Arc::default(), active: Arc::default(), ch3: false, tune_stop: true,
        };
        let started = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        spot.feed(&[0; 320], Ear::Music);
        assert_eq!(started(), ("0.55/0.55".into(), Ear::Music));
        spot.feed(&[0; 320], Ear::Keen);
        assert_eq!(started(), ("0.30/0.45".into(), Ear::Keen));
        for _ in 0..3 { spot.feed(&[0; 320], Ear::Factory); }
        spot.feed(&[0; 320], Ear::Keen);
        // Разговор продолжился: прежняя пауза уже не считается.
        std::thread::sleep(STRICTER_AFTER);
        spot.feed(&[0; 320], Ear::Factory);
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "на короткую паузу модель не перезапускаем");
        std::thread::sleep(STRICTER_AFTER);
        spot.feed(&[0; 320], Ear::Factory);
        assert_eq!(started(), ("/".into(), Ear::Factory));
        drop(spot);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_hit_line_extracts_phrase_and_optional_confidence() {
        assert_eq!(parse_hit_line("HIT стоп"), Some(("стоп".into(), None)));
        assert_eq!(parse_hit_line("HIT стоп\t0.4840"), Some(("стоп".into(), Some(0.484))));
        assert_eq!(
            parse_hit_line("HIT  включи свет \t0.9123 "),
            Some(("включи свет".into(), Some(0.9123)))
        );
        assert_eq!(parse_hit_line("HIT стоп\tbad"), Some(("стоп".into(), None)));
        assert_eq!(parse_hit_line("HIT стоп\t-1.0"), Some(("стоп".into(), None)));
        assert_eq!(parse_hit_line("HIT стоп\tNaN"), Some(("стоп".into(), None)));
        assert_eq!(parse_hit_line("OTHER стоп"), None);
        assert_eq!(parse_hit_line("HIT "), None);
    }
}

const IDLE_STOP: Duration = Duration::from_secs(120);

pub struct CmdSpotter {
    path: PathBuf,
    /// Кандидаты по порядку; пусто — штатная модель команд.
    models: Arc<Vec<PathBuf>>,
    /// Для журнала: «команды», «активация «Алиса»» и т. п.
    label: &'static str,
    words: Option<std::collections::BTreeSet<String>>,
    on_hit: OnHit,
    st: Arc<Mutex<St>>,
    active: Arc<AtomicBool>,
    /// spotcmd умеет три канала (JARVIS_SPOT_CH3): модели слова Яндекса получают их как у Алисы.
    ch3: bool,
    /// Подстраивать пороги «стоп»/«пауза» только для встроенного распознавателя команд.
    tune_stop: bool,
}

/// Новый spotcmd понимает JARVIS_SPOT_CH3; старый (с прежней установки) — только моно.
fn spotcmd_knows_ch3(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|bin| bin.windows(15).any(|w| w == b"JARVIS_SPOT_CH3"))
}

/// Кадр для распознавателя: моно или три чередующихся канала. Нет трёх каналов — основной во все.
fn spot_frame(pcm: &[i16], multi: Option<&[[i16; 3]]>, ch3: bool) -> Vec<i16> {
    match (ch3, multi) {
        (false, _) => pcm.to_vec(),
        (true, Some(m)) => m.iter().flatten().copied().collect(),
        (true, None) => pcm.iter().flat_map(|&v| [v, v, v]).collect(),
    }
}

#[cfg(any(target_os = "linux", test))]
fn elf_arch(path: &Path) -> Option<(u8, u16)> {
    use std::io::Read;
    let mut header = [0; 20];
    std::fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
    (header.starts_with(b"\x7fELF") && header[5] == 1)
        .then(|| (header[4], u16::from_le_bytes([header[18], header[19]])))
}

#[cfg(any(target_os = "linux", test))]
fn detect_userland_arch_in(
    paths: &[&Path],
    dirs: &[&Path],
    has_armhf_ld: bool,
    has_arm64_ld: bool,
) -> Option<(u8, u16)> {
    for dir in dirs {
        if let Some(arch) = elf_arch(&dir.join("libyandex_evil.so")) {
            return Some(arch);
        }
    }
    for dir in dirs.iter().take(2) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                        name.ends_with(".so")
                            && ["spot", "evil", "kws", "vqe", "voice"]
                                .iter()
                                .any(|kw| name.contains(kw))
                    })
                })
                .collect();
            files.sort();
            for file in files {
                if let Some(arch) = elf_arch(&file) {
                    return Some(arch);
                }
            }
        }
    }
    for p in paths {
        if let Some(arch) = elf_arch(p) {
            return Some(arch);
        }
    }
    match (has_arm64_ld, has_armhf_ld) {
        (true, false) => Some((2, 183)),
        (false, true) => Some((1, 40)),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn prepare_spotcmd(path: &Path) -> Result<(), &'static str> {
    let tap = path.with_file_name("vqe_tap.so");
    let dirs: Vec<&Path> = LIB_DIRS.iter().map(Path::new).collect();
    let has_armhf_ld = Path::new("/lib/ld-linux-armhf.so.3").is_file();
    let has_arm64_ld = Path::new("/lib/ld-linux-aarch64.so.1").is_file();
    let arch = detect_userland_arch_in(
        &[Path::new("/system/vendor/quasar/maind"), tap.as_path()],
        &dirs,
        has_armhf_ld,
        has_arm64_ld,
    )
    .ok_or("штатная библиотека команд недоступна")?;
    let loader = match arch {
        (1, 40) => "/lib/ld-linux-armhf.so.3",
        (2, 183) => "/lib/ld-linux-aarch64.so.1",
        _ => return Err("архитектура штатной библиотеки команд не поддерживается"),
    };
    if !Path::new(loader).is_file() {
        return Err("на прошивке нет загрузчика для распознавателя");
    }
    // Both builds ship with the core: an update fixes the helper without a full reinstall
    // (and brings the three-channel input the Station's own wake word models expect).
    #[cfg(bundled_spotcmd_arm64)]
    if arch == (2, 183) {
        let bundled = include_bytes!(env!("JARVIS_SPOTCMD_ARM64_PATH"));
        if std::fs::read(path).as_deref().is_ok_and(|bytes| bytes == bundled) {
            return Ok(());
        }
        crate::settings::write_atomic(path, bundled, 0o755)
            .map_err(|_| "не удалось обновить распознаватель")?;
    }
    #[cfg(bundled_spotcmd_armhf)]
    if arch == (1, 40) {
        let bundled = include_bytes!(env!("JARVIS_SPOTCMD_ARMHF_PATH"));
        if std::fs::read(path).as_deref().is_ok_and(|bytes| bytes == bundled) {
            return Ok(());
        }
        crate::settings::write_atomic(path, bundled, 0o755)
            .map_err(|_| "не удалось обновить распознаватель")?;
    }
    if elf_arch(path) != Some(arch) {
        return Err("архитектура распознавателя не совпадает с библиотекой прошивки");
    }
    Ok(())
}

impl Drop for CmdSpotter {
    fn drop(&mut self) {
        if let Ok(mut st) = self.st.lock() {
            st.child = None;
            st.feed = None;
            self.active.store(false, Ordering::Release);
        }
    }
}

impl CmdSpotter {
    /// None — программы spotcmd рядом нет (не та колонка или старая установка).
    pub fn new(data: &Path, on_hit: OnHit) -> Option<CmdSpotter> {
        let path = data.join("spotcmd");
        #[cfg(target_os = "linux")]
        if let Err(reason) = prepare_spotcmd(&path) {
            log::info!("команды: распознаватель недоступен: {reason}");
            return None;
        }
        path.exists().then(|| CmdSpotter {
            path,
            models: Arc::default(),
            label: "команды",
            words: station_words(),
            on_hit,
            st: Arc::default(),
            active: Arc::new(AtomicBool::new(false)),
            ch3: false,
            tune_stop: true,
        })
    }

    /// `models` — кандидаты по порядку: если библиотека откажется от первой, берём следующую.
    pub fn new_with_model(
        data: &Path,
        models: Vec<PathBuf>,
        label: &'static str,
        on_hit: OnHit,
    ) -> Option<CmdSpotter> {
        let models: Vec<PathBuf> = models.into_iter().filter(|m| model_ready(m)).collect();
        if models.is_empty() {
            return None;
        }
        let path = data.join("spotcmd");
        #[cfg(target_os = "linux")]
        if let Err(reason) = prepare_spotcmd(&path) {
            log::info!("{label}: распознаватель недоступен: {reason}");
            return None;
        }
        log::info!("{label}: модель {}", models[0].display());
        path.exists().then(|| CmdSpotter {
            ch3: spotcmd_knows_ch3(&path),
            path,
            models: Arc::new(models),
            label,
            words: None,
            on_hit,
            st: Arc::default(),
            active: Arc::new(AtomicBool::new(false)),
            tune_stop: false,
        })
    }

    pub fn recognizer(data: &Path, on_hit: OnHit) -> Option<Self> {
        let dir = Path::new("/system/vendor/quasar/spotter_models/spotterRecognizer");
        let words = model_words(dir)?;
        if words != station_words()? { return None; }
        let mut spot = Self::new_with_model(data, vec![dir.to_owned()], "spotterRecognizer", on_hit)?;
        spot.words = Some(words);
        spot.ch3 = false;
        // Propagate Ear through the same callback path as command.
        spot.tune_stop = true;
        Some(spot)
    }

    pub fn stop_now(&self) {
        if !self.active.load(Ordering::Acquire) && self.st.lock().unwrap().child.is_none() {
            return;
        }
        let mut st = self.st.lock().unwrap();
        st.child = None;
        st.feed = None;
        self.active.store(false, Ordering::Release);
    }

    /// false — библиотека прошивки отвергла все модели, распознаватель не работает.
    pub fn usable(&self) -> bool {
        !self.st.lock().unwrap().exhausted
    }

    pub fn command_index(&self, phrase: &str) -> Option<usize> {
        self.words.as_ref()?.iter().position(|word| word == phrase)
    }

    pub fn recognizes(&self, phrase: &str) -> Option<bool> {
        self.words.as_ref().map(|words| words.contains(phrase))
    }

    /// Кадр микрофона, пока Джарвис занят. Запускает распознаватель, если он ещё не работает.
    pub fn feed(&self, pcm: &[i16], ear: Ear) {
        self.listen_as(ear);
        self.feed_multi(pcm, None);
    }

    /// Пороги меняются только с перезапуском. Пока новая модель открывается, звук копится во входе программы.
    fn listen_as(&self, ear: Ear) {
        if !self.tune_stop {
            return;
        }
        let mut st = self.st.lock().unwrap();
        if ear == st.ear {
            st.stricter_since = None;
            return;
        }
        if st.child.is_some() && ear > st.ear
            && st.stricter_since.get_or_insert_with(Instant::now).elapsed() < STRICTER_AFTER {
            return;
        }
        st.ear = ear;
        st.stricter_since = None;
        // Прежняя программа дослушает то, что уже получила, и выйдет: вход закрыт.
        st.child = None;
        st.feed = None;
    }

    /// То же с тремя каналами Яндекса (основной, BNR, сырой), если они есть.
    pub fn feed_multi(&self, pcm: &[i16], multi: Option<&[[i16; 3]]>) {
        let mut st = self.st.lock().unwrap();
        if st.exhausted {
            return;
        }
        st.last_on = Some(Instant::now());
        if st.child.is_none()
            && st.broken.is_none_or(|t| t.elapsed() > retry_delay(st.fail_streak))
        {
            self.start(&mut st);
        }
        if let Some(f) = &st.feed
            && let Err(TrySendError::Disconnected(_)) = f.try_send(spot_frame(pcm, multi, st.ch3))
        {
            st.feed = None; // не успевает — кадр пропускаем, Джарвис не ждёт
        }
    }

    /// Джарвис свободен: через 120 с распознаватель выключается (закрытый вход — он завершится сам).
    pub fn idle(&self) {
        if !self.active.load(Ordering::Relaxed) {
            return;
        }
        let mut st = self.st.lock().unwrap();
        if st.child.is_some() && st.last_on.is_some_and(|t| t.elapsed() > IDLE_STOP) {
            st.child = None;
            st.feed = None;
            self.active.store(false, Ordering::Release);
        }
    }

    fn start(&self, st: &mut St) {
        let label = self.label;
        let mut cmd = Command::new(&self.path);
        if let Some(model) = self.models.get(st.model_idx) {
            cmd.arg(model);
        }
        if self.ch3 {
            cmd.env("JARVIS_SPOT_CH3", "1");
        }
        let ear = st.ear;
        if let Some((stop, pause)) = ear.thresholds().filter(|_| self.tune_stop) {
            cmd.env("JARVIS_SPOT_STOP_THR", stop);
            cmd.env("JARVIS_SPOT_PAUSE_THR", pause);
        }
        cmd.env(
            "LD_LIBRARY_PATH",
            runtime_ld_library_path(std::env::var("LD_LIBRARY_PATH").ok().as_deref()),
        );
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(target_os = "linux")]
        unsafe {
            use std::os::unix::process::CommandExt;
            let parent_pid = std::process::id() as libc::pid_t;
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let mut child: Child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                st.fail_streak = st.fail_streak.saturating_add(1);
                let next_s = retry_delay(st.fail_streak).as_secs();
                log::info!("{label}: распознаватель не запустился: {e} — попробую через {next_s} с");
                st.broken = Some(Instant::now());
                return;
            }
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            st.fail_streak = st.fail_streak.saturating_add(1);
            st.broken = Some(Instant::now());
            return;
        };
        let err_thread = child.stderr.take().map(|stderr| {
            std::thread::Builder::new()
                .name("spotcmd-err".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    let mut lines = std::collections::VecDeque::<String>::new();
                    let mut total_bytes = 0usize;
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let owned = trimmed.to_string();
                        total_bytes += owned.len() + 1;
                        lines.push_back(owned);
                        while total_bytes > 2048 {
                            if let Some(old) = lines.pop_front() {
                                total_bytes = total_bytes.saturating_sub(old.len() + 1);
                            } else {
                                break;
                            }
                        }
                    }
                    lines.into_iter().collect::<Vec<_>>().join("\n")
                })
                .ok()
        }).flatten();
        let (tx, rx) = sync_channel::<Vec<i16>>(64);
        let pid = child.id();
        st.child = Some(pid);
        st.feed = Some(tx);
        st.ch3 = self.ch3;
        self.active.store(true, Ordering::Release);
        let started = Instant::now();
        let _ = std::thread::Builder::new().name("spotcmd-in".into()).stack_size(128 * 1024).spawn(move || {
            let mut stdin: ChildStdin = stdin;
            for pcm in rx {
                let mut buf = Vec::with_capacity(pcm.len() * 2);
                for v in pcm {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                if stdin.write_all(&buf).is_err() {
                    break;
                }
            }
        });
        let (on_hit, shared, active, models) =
            (self.on_hit.clone(), self.st.clone(), self.active.clone(), self.models.clone());
        let _ = std::thread::Builder::new().name("spotcmd-out".into()).stack_size(128 * 1024).spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some((phrase, conf)) = parse_hit_line(&line) {
                    on_hit(phrase, conf, ear);
                }
            }
            let status = child.wait();
            let err_raw = err_thread.and_then(|h| h.join().ok()).unwrap_or_default();
            let detail = format_spotcmd_stderr(&err_raw);
            let mut st = shared.lock().unwrap();
            if st.child == Some(pid) {
                st.child = None;
                st.feed = None;
                active.store(false, Ordering::Release);
                let rejected = matches!(status.as_ref().ok().and_then(|s| s.code()), Some(EXIT_MODEL_REJECTED | 4));
                if started.elapsed() < Duration::from_secs(5) && rejected && !models.is_empty() {
                    let failed_model = models.get(st.model_idx).map(|m| m.display().to_string()).unwrap_or_default();
                    log::info!("{label}: библиотека прошивки не открыла модель {failed_model}: {detail}");
                    st.model_idx += 1;
                    if let Some(next) = models.get(st.model_idx) {
                        // следующую модель пробуем сразу, без паузы
                        log::info!("{label}: пробую модель {}", next.display());
                        st.broken = None;
                    } else {
                        log::warn!(
                            "{label}: ни одна из моделей ({}) не подошла библиотеке прошивки — распознаватель выключен",
                            models.len()
                        );
                        st.exhausted = true;
                        st.broken = Some(Instant::now());
                    }
                } else if started.elapsed() < Duration::from_secs(5) {
                    st.fail_streak = st.fail_streak.saturating_add(1);
                    let next_s = retry_delay(st.fail_streak).as_secs();
                    if detail.is_empty() {
                        log::info!("{label}: распознаватель сразу завершился ({status:?}) — попробую через {next_s} с");
                    } else {
                        log::info!("{label}: распознаватель сразу завершился ({status:?}): {detail} — попробую через {next_s} с");
                    }
                    st.broken = Some(Instant::now());
                } else {
                    st.fail_streak = 0;
                }
            }
        });
    }
}


// Use the same updated model or firmware fallback as station/spotcmd.c.
fn model_by_type<'a>(v: &'a serde_json::Value, kind: &str) -> Option<&'a Path> {
    match v {
        serde_json::Value::Object(o) => {
            if o.get("type").and_then(|v| v.as_str()) == Some(kind) {
                return o.get("path")?.as_str().map(Path::new);
            }
            o.values().find_map(|child| model_by_type(child, kind))
        }
        serde_json::Value::Array(items) => items.iter().find_map(|item| model_by_type(item, kind)),
        _ => None,
    }
}

/// Модель, которую библиотека Яндекса может открыть: обычная (flags.txt) или составная
/// (multiflags.txt — новые прошивки с libyandex_spotter.so собирают «Алису» из частей 0/1/…).
pub(crate) fn model_ready(dir: &Path) -> bool {
    dir.join("multiflags.txt").is_file() || dir.join("flags.txt").is_file()
}

/// Проверяет, что каталог содержит именно модель слова активации, а не вспомогательный
/// детектор речи (например, `activation/alisa/1` на Миди — `seam-vad-decoder` с `<speech_started>`).
fn is_activation_model(dir: &Path) -> bool {
    if dir.join("multiflags.txt").is_file() {
        return true;
    }
    let flags_path = dir.join("flags.txt");
    if !flags_path.is_file() {
        return false;
    }
    if let Ok(flags) = std::fs::read_to_string(&flags_path) {
        for line in flags.lines() {
            let mut parts = line.split_whitespace();
            let (Some(key), Some(val)) = (parts.next(), parts.next()) else { continue };
            let val_lc = val.to_ascii_lowercase();
            if key.eq_ignore_ascii_case("spotter-type")
                && (val_lc.contains("vad") || val_lc.contains("intonation"))
            {
                return false;
            }
            if key.eq_ignore_ascii_case("version") && val_lc.starts_with("vad-") {
                return false;
            }
        }
    }
    if let Ok(words) = std::fs::read_to_string(dir.join("words.txt")) {
        let mut saw_any = false;
        let mut has_real_word = false;
        for line in words.lines() {
            let Some(word) = line.split_whitespace().next() else { continue };
            let lower = word.to_ascii_lowercase();
            if matches!(lower.as_str(), "filler" | "sil" | "<sil>") {
                continue;
            }
            saw_any = true;
            if !(word.starts_with('<') && word.ends_with('>')) {
                has_real_word = true;
                break;
            }
        }
        if saw_any && !has_real_word {
            return false;
        }
    }
    true
}

// Some firmware stores the actual models under activation/{alisa,yandex}/{0,1}.
// Do not accept verifier-model, counteractivation-features, or VAD submodels
// (such as activation/alisa/1 seam-vad-decoder on Midi) as wake detectors.
// The directory itself goes first: with multiflags.txt its numbered parts are not
// standalone models, and the library refuses them.
fn activation_variants(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if is_activation_model(dir) {
        out.push(dir.to_path_buf());
    }
    let mut numbered: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_str()?.parse::<u32>().ok()?;
            let p = e.path();
            is_activation_model(&p).then_some((n, p))
        })
        .collect();
    numbered.sort();
    out.extend(numbered.into_iter().map(|(_, p)| p));
    out
}

fn activation_variant(dir: &Path) -> Option<PathBuf> {
    activation_variants(dir).into_iter().next()
}

fn valid_model_by_type(v: &serde_json::Value, kind: &str) -> Option<PathBuf> {
    match v {
        serde_json::Value::Object(o) => {
            if o.get("type").and_then(|v| v.as_str()) == Some(kind)
                && let Some(path) = o.get("path").and_then(|v| v.as_str()).map(Path::new)
                && let Some(model) = activation_variant(path)
            {
                return Some(model);
            }
            o.values().find_map(|child| valid_model_by_type(child, kind))
        }
        serde_json::Value::Array(items) => items.iter().find_map(|item| valid_model_by_type(item, kind)),
        _ => None,
    }
}

fn kind_aliases(kind: &str) -> &[&str] {
    match kind {
        "alisa" => &["alisa", "alice"],
        "alice" => &["alice", "alisa"],
        "yandex" => &["yandex"],
        _ => &[],
    }
}

fn collect_activation_dirs(root: &Path, aliases: &[&str], depth: u8, out: &mut Vec<PathBuf>) {
    if depth > 4 { return; }
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let mut dirs: Vec<_> = rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path()).collect();
    dirs.sort();
    for path in dirs {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        if name.contains("verifier") || name.contains("command") || name == "vad"
            || name.starts_with("intonation") || name.starts_with("counter") { continue; }
        if aliases.contains(&name.as_str()) {
            for model in activation_variants(&path) {
                if !out.contains(&model) { out.push(model); }
            }
        } else {
            collect_activation_dirs(&path, aliases, depth + 1, out);
        }
    }
}

/// Все подходящие модели слова по порядку: что указал Яндекс в spotter.json, потом штатные
/// папки. Если библиотека откажется от первой, распознаватель перейдёт к следующей.
fn activation_model_dirs_in(kind: &str, configs: &[&Path], roots: &[&Path]) -> Vec<PathBuf> {
    let aliases = kind_aliases(kind);
    let mut out: Vec<PathBuf> = Vec::new();
    fn add(out: &mut Vec<PathBuf>, dirs: Vec<PathBuf>) {
        for d in dirs {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    for cfg in configs {
        let Some(v) = std::fs::read(cfg).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else {
            continue;
        };
        for alias in aliases {
            for model_type in [format!("activation/{alias}"), (*alias).to_string()] {
                if let Some(path) = model_by_type(&v, &model_type) {
                    add(&mut out, activation_variants(path));
                }
                if let Some(dir) = valid_model_by_type(&v, &model_type) {
                    add(&mut out, vec![dir]);
                }
            }
        }
    }
    for root in roots {
        for alias in aliases {
            for cand in [root.join("activation").join(alias), root.join(alias)] {
                add(&mut out, activation_variants(&cand));
            }
        }
    }
    // A rejected path from spotter.json must not hide a second model in
    // a locale/version subfolder (notably on Mini 3 Pro).
    for root in roots {
        collect_activation_dirs(root, aliases, 0, &mut out);
    }
    out
}

fn activation_model_dir_in(kind: &str, configs: &[&Path], roots: &[&Path]) -> Option<PathBuf> {
    activation_model_dirs_in(kind, configs, roots).into_iter().next()
}

const SPOTTER_CONFIGS: [&str; 2] = ["/data/quasar/data/spotter.json", "/data/quasar/spotter.json"];
const SPOTTER_ROOTS: [&str; 5] = [
    "/system/vendor/quasar/spotter_models", "/data/quasar/data/spotter_model",
    "/data/quasar/data/spotter_models", "/system/vendor/quasar/spotter_model",
    "/data/quasar/spotter_models",
];

pub fn activation_model_dirs_for(kind: &str) -> Vec<PathBuf> {
    let configs: Vec<&Path> = SPOTTER_CONFIGS.iter().map(Path::new).collect();
    let roots: Vec<&Path> = SPOTTER_ROOTS.iter().map(Path::new).collect();
    activation_model_dirs_in(kind, &configs, &roots)
}

pub fn activation_model_dir_for(kind: &str) -> Option<PathBuf> {
    activation_model_dirs_for(kind).into_iter().next()
}

pub fn activation_model_dir() -> Option<PathBuf> {
    activation_model_dir_for("alisa")
}

fn station_words() -> Option<std::collections::BTreeSet<String>> {
    let config = std::fs::read("/data/quasar/data/spotter.json").ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let dir = config.as_ref().and_then(|v| model_by_type(v, "command"))
        .filter(|p| model_ready(p))
        .unwrap_or(Path::new("/system/vendor/quasar/spotter_models/command"));
    model_words(dir)
}

fn model_words(dir: &Path) -> Option<std::collections::BTreeSet<String>> {
    let text = std::fs::read_to_string(dir.join("words.txt")).ok()?;
    let words: std::collections::BTreeSet<_> = text.lines().filter_map(|line| {
        let (word, index) = line.trim().rsplit_once(char::is_whitespace)?;
        index.parse::<u32>().ok()?;
        (word != "SIL").then(|| crate::fastcmd::norm_text(word))
    }).collect();
    (!words.is_empty()).then_some(words)
}
