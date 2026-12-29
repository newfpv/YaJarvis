//! Ночное обслуживание. Раз за ночь, пока колонка молчит и ничего не играет: копия настроек на самой
//! колонке, самопроверка и подъём упавших плагинов. Ничего не говорит и не издаёт звуков.
//! По умолчанию выключено (настройка `maintenance`, Настройки → Система). Итог: `maintenance.json` и раздел отчёта диагностики.
//! В копии есть ключи и токены, поэтому она лежит только на колонке (права 600) и никуда не отправляется.

use crate::{
    settings::{self, NightSettings},
    web::App,
};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

const KEEP: usize = 5;
const KEEP_BYTES: u64 = 16 << 20;
/// Столько свободного места остаётся на колонке после копии.
const MIN_FREE_MB: u64 = 10;
const LOW_FREE_MB: u64 = 50;

#[derive(Serialize, Deserialize, Default)]
struct Report {
    night: String,
    at: String,
    backup: String,
    problems: Vec<String>,
    revived: Vec<String>,
}

struct Health {
    mic_online: bool,
    mic_muted: bool,
    free_mb: u64,
    dead: Vec<String>,
    vpn_error: String,
    update_failed: bool,
}

fn problems(h: &Health) -> Vec<String> {
    let mut out = vec![];
    if !h.mic_online && !h.mic_muted {
        out.push("микрофон не отдаёт звук".to_string());
    }
    if h.free_mb < LOW_FREE_MB {
        out.push(format!("мало места: {} МБ", h.free_mb));
    }
    if !h.dead.is_empty() {
        out.push(format!("не запускаются плагины: {}", h.dead.join(", ")));
    }
    if !h.vpn_error.is_empty() {
        out.push(format!("VPN: {}", h.vpn_error.chars().take(120).collect::<String>()));
    }
    if h.update_failed {
        out.push("последнее обновление не установилось".into());
    }
    out
}

/// Интервал обслуживания в минутах от полуночи: расписание ночного режима, а без него — 03:00–05:00.
fn window(night: &NightSettings) -> (i64, i64) {
    if night.enabled
        && let (Some(from), Some(to)) = (settings::hhmm(&night.from), settings::hhmm(&night.to))
        && from != to
    {
        return (from, to);
    }
    (3 * 60, 5 * 60)
}

/// Дата начала идущей сейчас ночи (если интервал переходит через полночь, утро относится ко вчерашней дате).
fn night_of(now: jiff::civil::DateTime, (from, to): (i64, i64)) -> Option<jiff::civil::Date> {
    let m = now.hour() as i64 * 60 + now.minute() as i64;
    if from < to {
        (m >= from && m < to).then(|| now.date())
    } else if m >= from {
        Some(now.date())
    } else if m < to {
        now.date().yesterday().ok()
    } else {
        None
    }
}

/// Оставляет свежие копии: не больше `keep` штук и `max_bytes` вместе; самую новую — всегда.
fn rotate(dir: &Path, keep: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(String, u64)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            (name.starts_with("nightly-") && name.ends_with(".zip"))
                .then(|| (name, e.metadata().map(|m| m.len()).unwrap_or(0)))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut total = 0;
    for (i, (name, len)) in files.iter().enumerate() {
        total += len;
        if i > 0 && (i >= keep || total > max_bytes) {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
}

fn save_backup(dir: &Path, bytes: &[u8], date: jiff::civil::Date, free_mb: u64) -> Result<String, String> {
    if free_mb < MIN_FREE_MB + (bytes.len() as u64 >> 20) {
        return Err(format!("не сделана: мало места ({free_mb} МБ)"));
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let name = format!("nightly-{date}.zip");
    settings::write_atomic(&dir.join(&name), bytes, 0o600).map_err(|e| e.to_string())?;
    rotate(dir, KEEP, KEEP_BYTES);
    Ok(name)
}

fn last(data_dir: &Path) -> Report {
    std::fs::read(data_dir.join("maintenance.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Раздел отчёта диагностики.
pub fn report_section(data_dir: &Path) -> String {
    let r = last(data_dir);
    if r.night.is_empty() {
        return "(ещё не проводилось)".into();
    }
    let list = |v: &[String]| if v.is_empty() { "нет".to_string() } else { v.join("; ") };
    format!(
        "ночь={} выполнено={}\nкопия настроек: {}\nподняты плагины: {}\nзамечания: {}",
        r.night,
        r.at,
        r.backup,
        list(&r.revived),
        list(&r.problems)
    )
}

pub fn spawn(app: &App) {
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            // Сразу после загрузки часы бывают неверными, а плагины ещё стартуют.
            tokio::time::sleep(Duration::from_secs(600)).await;
            tick(&app).await;
        }
    });
}

async fn tick(app: &App) {
    let (enabled, night) = app.store.with(|s| (s.maintenance, s.night.clone()));
    if !enabled {
        return;
    }
    let Some(date) = night_of(app.store.now().datetime(), window(&night)) else { return };
    if last(&app.data_dir).night == date.to_string() {
        return;
    }
    if app.engine.talking() || app.engine.music.playing() || app.timers.is_ringing() {
        return;
    }
    run(app, date).await;
}

async fn run(app: &App, date: jiff::civil::Date) {
    let (revived, dead) = app.plugins.night_care().await;
    let data_dir = app.data_dir.clone();
    let plugins = app.plugins.backup_plugins();
    let created_at = jiff::Timestamp::now().to_string();
    let (backup, free_mb) = tokio::task::spawn_blocking(move || {
        let free = crate::plugins::install::free_mb(&data_dir);
        let saved = crate::web::backup::build_backup_archive(
            &data_dir,
            plugins,
            crate::version(),
            crate::hardware::station_model().id,
            jarvis_station::arch(),
            &created_at,
            false,
        )
        .and_then(|bytes| save_backup(&data_dir.join("backups"), &bytes, date, free));
        (saved, free)
    })
    .await
    .unwrap_or_else(|e| (Err(e.to_string()), 0));
    let health = Health {
        mic_online: app.engine.mic.online(),
        mic_muted: app.engine.mic.is_muted(),
        free_mb,
        dead,
        vpn_error: app.proxy.status().1,
        update_failed: app.data_dir.join("update-rust.error").exists(),
    };
    let report = Report {
        night: date.to_string(),
        at: app.store.now().strftime("%d.%m %H:%M").to_string(),
        backup: backup.unwrap_or_else(|e| e),
        problems: problems(&health),
        revived,
    };
    log::info!(
        "ночное обслуживание: копия настроек {}; замечания: {}",
        report.backup,
        if report.problems.is_empty() { "нет".to_string() } else { report.problems.join("; ") }
    );
    let json = serde_json::to_vec_pretty(&report).unwrap_or_default();
    if let Err(e) = settings::write_atomic(&app.data_dir.join("maintenance.json"), &json, 0o600) {
        log::info!("ночное обслуживание: итог не записан: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn night(enabled: bool, from: &str, to: &str) -> NightSettings {
        NightSettings { enabled, from: from.into(), to: to.into(), ..NightSettings::default() }
    }

    #[test]
    fn follows_the_night_schedule_or_falls_back_to_small_hours() {
        assert_eq!(window(&night(true, "23:00", "08:00")), (23 * 60, 8 * 60));
        assert_eq!(window(&night(false, "23:00", "08:00")), (3 * 60, 5 * 60));
        assert_eq!(window(&night(true, "07:00", "07:00")), (3 * 60, 5 * 60));
    }

    #[test]
    fn one_night_has_one_date_across_midnight() {
        let w = (23 * 60, 8 * 60);
        let day = date(2026, 12, 22);
        assert_eq!(night_of(day.at(23, 10, 0, 0), w), Some(day));
        assert_eq!(night_of(date(2026, 12, 23).at(4, 0, 0, 0), w), Some(day));
        assert_eq!(night_of(day.at(12, 0, 0, 0), w), None);
        assert_eq!(night_of(day.at(4, 0, 0, 0), (180, 300)), Some(day));
        assert_eq!(night_of(day.at(5, 0, 0, 0), (180, 300)), None);
    }

    #[test]
    fn keeps_only_fresh_private_backups() {
        let root = std::env::temp_dir().join(format!("jarvis-maint-{}", std::process::id()));
        let dir = root.join("backups");
        let _ = std::fs::remove_dir_all(&root);
        for day in 1..=7 {
            save_backup(&dir, b"zip", date(2026, 12, day), 500).unwrap();
        }
        std::fs::write(dir.join("by-hand.zip"), b"mine").unwrap();
        let mut names: Vec<String> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names.len(), KEEP + 1);
        assert_eq!(names[1], "nightly-2026-12-03.zip");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join("nightly-2026-12-07.zip")), 0o600);
        }
        // размер тоже ограничен, но самая новая копия остаётся всегда
        rotate(&dir, KEEP, 1);
        assert!(dir.join("nightly-2026-12-07.zip").exists());
        assert!(!dir.join("nightly-2026-12-06.zip").exists());
        assert!(save_backup(&dir, b"zip", date(2026, 12, 8), MIN_FREE_MB - 1).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn healthy_station_has_no_remarks() {
        let mut h = Health {
            mic_online: true,
            mic_muted: false,
            free_mb: 500,
            dead: vec![],
            vpn_error: String::new(),
            update_failed: false,
        };
        assert!(problems(&h).is_empty());
        h.mic_online = false;
        h.mic_muted = true;
        assert!(problems(&h).is_empty(), "выключенный человеком микрофон — не поломка");
        h.mic_muted = false;
        h.free_mb = 3;
        h.dead = vec!["vpn".into()];
        assert_eq!(problems(&h).len(), 3);
    }
}
