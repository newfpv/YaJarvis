use super::{Scratch, token};
use std::{
    collections::HashSet,
    env, fs,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    time::Duration,
};

const ADB: &str = if cfg!(windows) { "adb.exe" } else { "adb" };
const MIN_ADB_VERSION: (u32, u32, u32) = (1, 0, 40);
const MAX_ARCHIVE: usize = 48 << 20;
#[cfg(windows)]
const BINARIES: &[&str] = &["adb.exe", "AdbWinApi.dll", "AdbWinUsbApi.dll"];
#[cfg(not(windows))]
const BINARIES: &[&str] = &["adb"];

pub async fn prepare() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("JARVIS_ADB").filter(|value| !value.is_empty()) {
        return resolve_override(path.into());
    }
    for path in installed_candidates() {
        if is_supported_adb(&path).await {
            return Ok(path);
        }
    }
    let cache =
        cache_dir().ok_or("Не удалось найти папку пользователя для Android Platform Tools")?;
    if complete(&cache) {
        let cached = cache.join(ADB);
        if is_supported_adb(&cached).await {
            return Ok(cached);
        }
        let _ = fs::remove_dir_all(&cache);
    }
    download(&cache).await
}

fn resolve_override(path: PathBuf) -> Result<PathBuf, String> {
    file(&path).then(|| path.clone()).ok_or_else(|| {
        format!(
            "JARVIS_ADB указывает на отсутствующий файл ({})",
            path.display()
        )
    })
}

/// Запускает adb с аргументами и возвращает stdout. Понятные причины сбоя подключения превращает в сообщение.
pub async fn run(adb: &Path, args: &[&str], seconds: u64) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(adb);
    let result = tokio::time::timeout(
        Duration::from_secs(seconds),
        cmd.args(args).kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| "ADB не ответил вовремя")?
    .map_err(|error| format!("Не удалось запустить ADB: {error}"))?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    let connect = args.first() == Some(&"connect");
    if !result.status.success() || connect {
        if let Some(detail) = connection_error(&stderr)
            .or_else(|| if connect { connection_error(&stdout) } else { None })
        {
            return Err(detail.into());
        }
    }
    if !result.status.success() {
        let step = if connect { "подключение" } else { "команда на колонке" };
        return match error_detail(&stderr, &stdout) {
            Some(detail) => Err(format!("ADB не выполнил шаг «{step}» ({}): {detail}", result.status)),
            None => Err(format!("ADB не выполнил шаг «{step}» ({})", result.status)),
        };
    }
    Ok(stdout.trim().to_owned())
}

fn connection_error(text: &str) -> Option<&'static str> {
    let text = text.to_ascii_lowercase();
    if text.contains("unauthorized") || text.contains("failed to authenticate") {
        Some("Колонка ответила по ADB, но не разрешила подключение.")
    } else if text.contains("device offline") {
        Some("ADB видит колонку, но она ещё не готова. Повторите подключение.")
    } else if text.contains("connection refused") || text.contains("10061") {
        Some("Колонка отклонила подключение к порту ADB. Проверьте ADB в разделе «Безопасность» её панели.")
    } else if text.contains("timed out") || text.contains("10060") {
        Some("Порт ADB не ответил вовремя. Проверьте IP колонки и доступ к ней с этого компьютера.")
    } else if text.contains("unreachable") || text.contains("no route to host") {
        Some("Компьютер не видит колонку по сети. Проверьте её IP и локальное подключение.")
    } else if text.contains("failed to connect") || text.contains("cannot connect")
        || text.contains("can't connect") || text.contains("device") && text.contains("not found")
    {
        Some("ADB не подключился. Проверьте адрес колонки и доступ к её порту ADB.")
    } else if text.contains("service name too long") {
        Some("Используется слишком старая версия ADB. Обновите Android Platform Tools или уберите старый adb из PATH.")
    } else if text.contains("error: closed") || text.contains("protocol fault") {
        Some("Соединение ADB с колонкой оборвалось. Закройте другие ADB-клиенты (например, AliceBridge) и повторите.")
    } else {
        None
    }
}

fn error_detail(stderr: &str, stdout: &str) -> Option<String> {
    let line = stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("* daemon")
                && !line.starts_with("adb server version")
        })?;
    Some(match line.char_indices().nth(180) {
        Some((idx, _)) => format!("{}…", &line[..idx]),
        None => line.to_owned(),
    })
}

fn parse_adb_version(output: &str) -> Option<(u32, u32, u32)> {
    for line in output.lines() {
        let Some(rest) = line.trim().strip_prefix("Android Debug Bridge version ") else {
            continue;
        };
        let token = rest.split_whitespace().next()?;
        let mut parts = token.split('.');
        let major: u32 = parts.next()?.parse().ok()?;
        let minor: u32 = parts.next()?.parse().ok()?;
        let patch_part = parts.next()?;
        let patch: u32 = patch_part
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()?;
        return Some((major, minor, patch));
    }
    None
}

fn version_supported(output: &str) -> bool {
    parse_adb_version(output).is_some_and(|version| version >= MIN_ADB_VERSION)
}

async fn is_supported_adb(path: &Path) -> bool {
    let Ok(Ok(output)) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(path)
            .arg("version")
            .kill_on_drop(true)
            .output(),
    )
    .await
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    version_supported(&stdout) || version_supported(&stderr)
}

fn collect_candidates(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(ADB))
        .filter(|path| file(path) && seen.insert(path.clone()))
        .collect()
}

fn installed_candidates() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.extend([dir.to_path_buf(), dir.join("platform-tools")]);
    }
    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path));
    }
    for name in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(dir) = env::var_os(name) {
            dirs.push(PathBuf::from(dir).join("platform-tools"));
        }
    }
    #[cfg(windows)]
    {
        if let Some(dir) = env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(dir).join("Android/Sdk/platform-tools"));
        }
        let drive = env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        dirs.push(PathBuf::from(format!("{drive}\\lite-kit\\tools")));
    }
    #[cfg(not(windows))]
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        dirs.extend([
            home.join("Android/Sdk/platform-tools"),
            home.join("Library/Android/sdk/platform-tools"),
        ]);
    }
    collect_candidates(dirs)
}

fn cache_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = env::var_os("XDG_CACHE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    base.filter(|path| path.is_absolute())
        .map(|path| path.join("YaJarvis/platform-tools"))
}

fn file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|entry| entry.is_file() && entry.len() > 0)
}

fn complete(dir: &Path) -> bool {
    BINARIES.iter().all(|name| file(&dir.join(name)))
}

async fn download(cache: &Path) -> Result<PathBuf, String> {
    let platform = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux"
    } else {
        return Err("Установите ADB версии 1.0.40 или новее для вашей системы и добавьте его в PATH".into());
    };
    let url =
        format!("https://dl.google.com/android/repository/platform-tools-latest-{platform}.zip");
    let mut response = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())?
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| format!("Не удалось скачать ADB с сайта Google: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Не удалось скачать ADB. Google ответил {}",
            response.status()
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        if bytes.len() + chunk.len() > MAX_ARCHIVE {
            return Err("Архив Android Platform Tools слишком большой".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let cache = cache.to_path_buf();
    tokio::task::spawn_blocking(move || install(&cache, &bytes))
        .await
        .map_err(|error| error.to_string())?
}

fn install(cache: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let parent = cache
        .parent()
        .ok_or("Некорректный путь до Android Platform Tools")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let staged = parent.join(format!("platform-tools-{}", token()?));
    fs::create_dir(&staged).map_err(|error| error.to_string())?;
    let scratch = Scratch(staged);
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    for name in BINARIES.iter().copied().chain(["NOTICE.txt"]) {
        let mut entry = match zip.by_name(&format!("platform-tools/{name}")) {
            Ok(entry) => entry,
            Err(zip::result::ZipError::FileNotFound) if name == "NOTICE.txt" => continue,
            Err(error) => {
                return Err(format!(
                    "В архиве Android Platform Tools нет {name}: {error}"
                ));
            }
        };
        if !entry.is_file()
            || entry.is_symlink()
            || entry.size() == 0
            || entry.size() > MAX_ARCHIVE as u64
        {
            return Err(format!("Некорректный файл Android Platform Tools ({name})"));
        }
        let path = scratch.0.join(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if name == ADB { 0o700 } else { 0o600 });
        }
        let mut output = options.open(path).map_err(|error| error.to_string())?;
        let size = entry.size();
        let written = io::copy(
            &mut entry.by_ref().take(MAX_ARCHIVE as u64 + 1),
            &mut output,
        )
        .map_err(|error| error.to_string())?;
        if written != size {
            return Err(format!("Файл Android Platform Tools повреждён ({name})"));
        }
    }
    if let Err(error) = fs::rename(&scratch.0, cache)
        && !complete(cache)
    {
        return Err(format!(
            "Не удалось сохранить Android Platform Tools: {error}"
        ));
    }
    Ok(cache.join(ADB))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_check_adb_versions() {
        assert_eq!(
            parse_adb_version("Android Debug Bridge version 1.0.31\n"),
            Some((1, 0, 31))
        );
        assert!(!version_supported("Android Debug Bridge version 1.0.31\n"));
        assert!(!version_supported(
            "Android Debug Bridge version 1.0.32\nRevision eac51f2bb6a8-android\n"
        ));
        assert!(!version_supported("Android Debug Bridge version 1.0.39"));

        assert!(version_supported("Android Debug Bridge version 1.0.40"));
        assert!(version_supported(
            "\r\nAndroid Debug Bridge version 1.0.41\r\nVersion 35.0.2-12147458\r\n"
        ));
        assert!(version_supported("Android Debug Bridge version 1.0.41-debian"));
        assert!(version_supported("Android Debug Bridge version 2.0.0"));

        assert_eq!(parse_adb_version(""), None);
        assert_eq!(parse_adb_version("not adb output"), None);
        assert!(!version_supported(""));
        assert!(!version_supported("Android Debug Bridge version unknown"));
    }

    #[test]
    fn collect_candidates_filters_and_deduplicates() {
        let scratch = Scratch::new().unwrap();
        let dir_valid = scratch.0.join("valid");
        let dir_empty = scratch.0.join("empty");
        fs::create_dir_all(&dir_valid).unwrap();
        fs::create_dir_all(&dir_empty).unwrap();
        fs::write(dir_valid.join(ADB), b"fake-adb").unwrap();
        fs::write(dir_empty.join(ADB), b"").unwrap();

        let second_valid = scratch.0.join("valid2");
        fs::create_dir_all(&second_valid).unwrap();
        fs::write(second_valid.join(ADB), b"fake-adb-2").unwrap();

        let candidates = collect_candidates([
            PathBuf::from("relative/path"),
            dir_empty,
            dir_valid.clone(),
            dir_valid.clone(),
            second_valid.clone(),
        ]);
        assert_eq!(
            candidates,
            vec![dir_valid.join(ADB), second_valid.join(ADB)]
        );
    }

    #[test]
    fn connection_errors_distinguish_transport_and_authorization() {
        assert!(connection_error("cannot connect: Connection refused").unwrap().contains("отклонила"));
        assert!(connection_error("cannot connect: 10060").unwrap().contains("не ответил"));
        assert!(connection_error("error: device unauthorized.").unwrap().contains("не разрешила"));
        assert!(connection_error("error: device offline").unwrap().contains("не готова"));
        assert!(connection_error("error: service name too long").unwrap().contains("старая версия ADB"));
        assert!(connection_error("adb.exe: error: closed").unwrap().contains("оборвалось"));
        assert!(connection_error("error: protocol fault (couldn't read status)").unwrap().contains("AliceBridge"));
        assert!(connection_error("already connected to 192.168.1.2:5555").is_none());
        assert!(connection_error("exit code: 1").is_none());
    }

    #[test]
    fn error_detail_skips_daemon_noise_and_clips_long_lines() {
        assert_eq!(
            error_detail(
                "* daemon not running; starting now at tcp:5037\n* daemon started successfully\nadb server version (41) doesn't match\nadb.exe: failed to check server version\nsecond line\n",
                "ignored stdout"
            ).as_deref(),
            Some("adb.exe: failed to check server version")
        );
        assert_eq!(
            error_detail("* daemon started successfully\n", "  fallback detail  ").as_deref(),
            Some("fallback detail")
        );
        assert_eq!(error_detail("", "   \n* daemon not running\n"), None);

        let long_line = "а".repeat(185);
        let clipped = error_detail(&long_line, "").unwrap();
        assert_eq!(clipped.chars().count(), 181);
        assert!(clipped.ends_with('…'));
        assert_eq!(
            error_detail(&"b".repeat(180), "").as_deref(),
            Some("b".repeat(180).as_str())
        );
    }

    #[tokio::test]
    async fn is_supported_adb_rejects_missing_binary() {
        let scratch = Scratch::new().unwrap();
        assert!(!is_supported_adb(&scratch.0.join(ADB)).await);
    }

    #[tokio::test]
    #[ignore = "проверяет актуальный архив Android Platform Tools с сайта Google"]
    async fn downloads_official_platform_tools() {
        let scratch = Scratch::new().unwrap();
        let cache = scratch.0.join("platform-tools");
        let adb = download(&cache).await.unwrap();
        assert_eq!(adb, cache.join(ADB));
        assert!(complete(&cache));
        let version = tokio::process::Command::new(adb)
            .arg("version")
            .output()
            .await
            .unwrap();
        assert!(version.status.success());
        assert!(String::from_utf8_lossy(&version.stdout).contains("Android Debug Bridge"));
    }
}
