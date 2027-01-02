//! Раз в сутки меняем сохранённый характер активного ассистента.
//! День и характер записываем одной операцией, в том числе при запуске после пропущенного времени.
use crate::settings::{Prompt, Settings, Store, hhmm};
use jiff::Timestamp;
use std::{io, time::Duration};

pub async fn run(store: Store) {
    loop {
        if store.with(|s| s.character_rotation) {
            let copy = store.clone();
            if let Err(e) = tokio::task::spawn_blocking(move || tick(&copy, Timestamp::now())).await {
                log::warn!("смена характера: задача прервана: {e}");
            }
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

fn due(s: &Settings, ts: Timestamp) -> Option<String> {
    if !s.character_rotation || !crate::clock_sync::is_timestamp_set(ts) {
        return None;
    }
    let profile = s.profiles.iter().find(|p| p.id == s.active)?;
    let tz = if profile.timezone.is_empty() {
        &s.timezone
    } else {
        &profile.timezone
    };
    let now = ts.to_zoned(jiff::tz::TimeZone::get(tz).ok()?);
    let minutes = i64::from(now.hour()) * 60 + i64::from(now.minute());
    let day = now.date().to_string();
    if minutes < hhmm(&s.character_rotation_time)? || day <= s.character_rotation_day {
        return None;
    }
    let current = &profile.prompt;
    if current.is_empty()
        || !s.prompts.iter().any(|p| p.id == *current)
        || !s.prompts.iter().any(|p| !p.id.is_empty() && p.id != *current)
    {
        return None;
    }
    Some(day)
}

fn pick(prompts: &[Prompt], current: &str) -> Option<String> {
    let choices: Vec<_> = prompts
        .iter()
        .filter(|p| !p.id.is_empty() && p.id != current)
        .collect();
    if current.is_empty() || choices.is_empty() {
        return None;
    }
    let mut random = [0; 8];
    getrandom::fill(&mut random).ok()?;
    let index = u64::from_le_bytes(random) % choices.len() as u64;
    Some(choices[index as usize].id.clone())
}

fn tick(store: &Store, ts: Timestamp) {
    if store.with(|s| due(s, ts).is_none()) {
        return;
    }
    // Между чтением и захватом блокировки могли выключить смену, удалить
    // характер или переключить профиль. Выбираем по актуальному состоянию.
    let result = store.update(|s| {
        let Some(day) = due(s, ts) else {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        };
        let profile = s
            .profiles
            .iter_mut()
            .find(|p| p.id == s.active)
            .ok_or_else(|| io::Error::other("нет активного профиля"))?;
        profile.prompt = pick(&s.prompts, &profile.prompt)
            .ok_or_else(|| io::Error::other("не удалось выбрать характер"))?;
        s.character_rotation_day = day;
        Ok::<(), io::Error>(())
    });
    match result {
        Ok(()) => log::info!("смена характера: выбран другой сохранённый характер"),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
        Err(e) => log::warn!("смена характера: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scheduled() -> Settings {
        Settings {
            timezone: "UTC".into(),
            character_rotation: true,
            ..Default::default()
        }
    }

    fn timestamp(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn rotation_uses_local_day_and_waits_for_synchronization() {
        let mut s = scheduled();
        s.profiles[0].timezone.clear();
        let now = timestamp("2026-12-30T04:00:00Z");
        assert!(due(&s, timestamp("1970-01-01T22:00:00Z")).is_none());
        assert!(due(&s, timestamp("2026-12-30T03:59:59Z")).is_none());
        assert_eq!(due(&s, now).as_deref(), Some("2026-12-30"));
        s.profiles[0].timezone = "Europe/Minsk".into();
        assert_eq!(
            due(&s, timestamp("2026-12-30T01:00:00Z")).as_deref(),
            Some("2026-12-30")
        );
        s.character_rotation_day = "2026-12-30".into();
        assert!(due(&s, now).is_none());
        assert!(due(&s, timestamp("2026-12-29T22:00:00Z")).is_none());
        assert!(due(&s, timestamp("2026-12-28T15:00:00Z")).is_none());
        assert!(due(&s, timestamp("2026-12-31T21:15:00Z")).is_none());
        assert_eq!(
            due(&s, timestamp("2026-12-31T20:30:00Z")).as_deref(),
            Some("2026-12-31")
        );
        s.character_rotation = false;
        assert!(due(&s, timestamp("2026-12-31T17:00:00Z")).is_none());
    }

    #[test]
    fn rotation_needs_an_active_profile_and_an_alternative() {
        let mut s = scheduled();
        let now = timestamp("2026-12-30T12:00:00Z");
        let current = s.profiles[0].prompt.clone();
        for _ in 0..50 {
            let next = pick(&s.prompts, &current).unwrap();
            assert_ne!(next, current);
            assert!(s.prompts.iter().any(|p| p.id == next));
        }
        s.profiles[0].prompt.clear();
        assert!(due(&s, now).is_none());
        s.profiles[0].prompt = "deleted".into();
        assert!(due(&s, now).is_none());
        s.profiles[0].prompt = current.clone();
        s.prompts.retain(|p| p.id == current);
        assert!(due(&s, now).is_none());
        assert!(pick(&s.prompts, &current).is_none());
        s.profiles.clear();
        assert!(due(&s, now).is_none());
    }

    #[test]
    fn rotation_persists_both_changes_or_neither_and_catches_up_once() {
        let dir = std::env::temp_dir().join(format!("jarvis-rotation-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let store = Store::open(&path).unwrap();
        store
            .update(|s| {
                *s = scheduled();
                s.profiles[0].timezone.clear();
                let mut other = s.profiles[0].clone();
                other.id = "other".into();
                s.profiles.push(other);
                Ok::<(), io::Error>(())
            })
            .unwrap();
        let before = store.get();
        let now = timestamp("2026-12-30T21:00:00Z");
        std::fs::rename(&path, dir.join("initial.json")).unwrap();
        std::fs::create_dir(&path).unwrap();
        tick(&store, now);
        assert_eq!(store.get().profiles[0].prompt, before.profiles[0].prompt);
        assert!(store.get().character_rotation_day.is_empty());
        std::fs::remove_dir(&path).unwrap();
        tick(&store, now);
        let after = store.get();
        assert_ne!(after.profiles[0].prompt, before.profiles[0].prompt);
        assert_eq!(after.profiles[1].prompt, before.profiles[1].prompt);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(reopened.get().character_rotation_day, "2026-12-30");
        tick(&reopened, now);
        assert_eq!(reopened.get().profiles[0].prompt, after.profiles[0].prompt);
        tick(&reopened, timestamp("2026-12-31T04:00:00Z"));
        assert_ne!(reopened.get().profiles[0].prompt, after.profiles[0].prompt);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
