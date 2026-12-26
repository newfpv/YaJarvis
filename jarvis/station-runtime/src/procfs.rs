//! Общий обход `/proc`: ядру (процессы Алисы, диагностика) и супервизору.

use std::path::PathBuf;

/// Все процессы: pid и каталог `/proc/<pid>`.
pub fn processes() -> impl Iterator<Item = (u32, PathBuf)> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|entry| {
        let pid = entry.file_name().to_str()?.parse().ok()?;
        Some((pid, entry.path()))
    })
}

/// Первое слово значения поля из `/proc/<pid>/status`: `VmRSS:\t 9624 kB` → `9624`.
pub fn status_field<'a>(status: &'a str, key: &str) -> Option<&'a str> {
    status.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_fields() {
        let status = "Name:\tjarvisd\nVmRSS:\t    9624 kB\nThreads:\t18\nVmRSSx:\t1 kB\n";
        assert_eq!(status_field(status, "VmRSS"), Some("9624"));
        assert_eq!(status_field(status, "Threads"), Some("18"));
        assert_eq!(status_field(status, "VmHWM"), None);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn lists_own_process() {
        let me = std::process::id();
        assert!(processes().any(|(pid, dir)| pid == me && dir.ends_with(me.to_string())));
    }
}
