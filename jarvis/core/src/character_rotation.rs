//! Ночная смена характера активного ассистента: раз в сутки в заданное время ему назначается
//! случайный сохранённый характер, кроме текущего. Выключена по умолчанию, включается в панели
//! («Характеры»): тумблер и время смены. Пропущенное время догоняется при запуске: колонка была
//! выключена в назначенный час — смена случится при первом же тике после него.

use crate::settings::{hhmm, Prompt, Store};
use std::{io, path::Path, time::Duration};

/// Отметка о смене в каталоге данных: дата последней ротации «ГГГГ-ММ-ДД». Нет или устарела —
/// сегодняшняя смена ещё не сделана.
const STAMP: &str = "character-rotation";

/// Раз в минуту проверять пора ли менять характер (как ночной режим — своим циклом).
pub async fn run(store: Store, data: std::path::PathBuf) {
    loop {
        tick(&store, &data);
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

fn tick(store: &Store, data: &Path) {
    let (enabled, at_min, tz_name) = store.with(|s| {
        (
            s.character_rotation,
            hhmm(&s.character_rotation_time).unwrap_or(4 * 60),
            s.timezone.clone(),
        )
    });
    if !enabled {
        return;
    }
    let tz = jiff::tz::TimeZone::get(&tz_name).unwrap_or(jiff::tz::TimeZone::UTC);
    let now = jiff::Timestamp::now().to_zoned(tz);
    let today = now.date().to_string();
    let last = last_done(data);
    if !due(enabled, now.hour() as i64 * 60 + now.minute() as i64, at_min, last.as_deref(), &today) {
        return;
    }
    let Some((id, name)) = store.with(|s| pick(&s.prompts, &s.active_profile().prompt)) else {
        // характеров нет или назначать нечего: день отмечен, чтобы не выбирать каждый тик
        mark_done(data, &today);
        return;
    };
    let assistant = store.with(|s| s.active_profile().name);
    if let Err(e) = store.update(|s| {
        let active = s.active.clone();
        let profile = s
            .profiles
            .iter_mut()
            .find(|p| p.id == active)
            .ok_or_else(|| io::Error::other("активный ассистент не найден"))?;
        profile.prompt = id.clone();
        Ok::<(), io::Error>(())
    }) {
        log::warn!("характер: {e}");
        return;
    }
    mark_done(data, &today);
    log::info!("характер: ассистенту «{assistant}» на день назначен «{name}»");
}

/// Случайный сохранённый характер, кроме текущего у активного ассистента. Пустой характер
/// ассистента выбор не запускает: функция меняет существующий характер, а не назначает первый.
fn pick(prompts: &[Prompt], current: &str) -> Option<(String, String)> {
    if current.is_empty() {
        return None;
    }
    let candidates: Vec<&Prompt> = prompts.iter().filter(|p| p.id != current).collect();
    let prompt = candidates.get(random_index(candidates.len()))?;
    Some((prompt.id.clone(), prompt.name.clone()))
}

fn random_index(len: usize) -> usize {
    if len == 0 {
        return usize::MAX;
    }
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("случайные числа");
    (u64::from_le_bytes(b) % len as u64) as usize
}

fn last_done(data: &Path) -> Option<String> {
    std::fs::read_to_string(data.join(STAMP)).ok().map(|s| s.trim().to_owned())
}

fn mark_done(data: &Path, today: &str) {
    let path = data.join(STAMP);
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, today).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Пора ли менять: включено, время наступило (с учётом догоняния) и сегодня ещё не меняли.
fn due(enabled: bool, now_min: i64, at_min: i64, last: Option<&str>, today: &str) -> bool {
    enabled && last != Some(today) && now_min >= at_min
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(id: &str, name: &str) -> Prompt {
        Prompt { id: id.into(), name: name.into(), text: "текст".into() }
    }

    #[test]
    fn due_respects_enabled_time_and_day() {
        // до назначенного времени — рано, после — пора, уже меняли сегодня — нет, выключено — нет
        assert!(!due(true, 3 * 60 + 59, 4 * 60, Some("2026-12-29"), "2026-12-30"));
        assert!(due(true, 4 * 60, 4 * 60, Some("2026-12-29"), "2026-12-30"));
        assert!(!due(true, 23 * 60 + 30, 4 * 60, Some("2026-12-30"), "2026-12-30"));
        assert!(!due(false, 23 * 60 + 30, 4 * 60, Some("2026-12-29"), "2026-12-30"));
        // колонка была выключена в назначенное время: первый тик после него догоняет
        assert!(due(true, 21 * 60, 4 * 60, None, "2026-12-30"));
    }

    #[test]
    fn pick_excludes_current_and_needs_one_to_start_from() {
        let prompts = [prompt("c1", "Дворецкий"), prompt("c2", "Кореш"), prompt("c3", "Учёный")];
        // у ассистента характера нет — первый не назначаем
        assert!(pick(&prompts, "").is_none());
        // выбор всегда из сохранённых и никогда не совпадает с текущим
        for current in ["c1", "c2", "c3"] {
            for _ in 0..50 {
                let (id, name) = pick(&prompts, current).expect("кандидаты есть");
                assert_ne!(id, current);
                assert!(prompts.iter().any(|p| p.id == id && p.name == name));
            }
        }
        // характер всего один — менять не на что
        let single = [prompt("c1", "Дворецкий")];
        assert!(pick(&single, "c1").is_none());
        // характеры не заданы вовсе
        assert!(pick(&[], "c1").is_none());
    }

    #[test]
    fn stamp_tracks_the_day_of_the_last_rotation() {
        let dir = std::env::temp_dir().join(format!("jarvis-rot-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(last_done(&dir), None);
        mark_done(&dir, "2026-12-30");
        assert_eq!(last_done(&dir), Some("2026-12-30".into()));
        mark_done(&dir, "2026-12-31");
        assert_eq!(last_done(&dir), Some("2026-12-31".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
