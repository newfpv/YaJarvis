//! Общий буфер ALSA (dmix), брошенный убитым плеером. Библиотека звука Яндекса его не чистит:
//! следующий плеер подключается к мёртвому буферу и ждёт вечно, колонка молчит (#312).

/// Ключи dmix: из asound.conf Станций и обычный ключ ALSA. Рядом (+1) лежит буфер со звуком.
const KEYS: [i32; 2] = [1024, 5678293];

/// Какие буферы брошены, по таблице /proc/sysvipc/shm.
fn abandoned(table: &str, now: i64, alive: impl Fn(i32) -> bool) -> Vec<i32> {
    // key shmid perms size cpid lpid nattch uid gid cuid cgid atime dtime ctime …
    let rows: Vec<Vec<i64>> = table.lines().map(|line| line.split_whitespace().map_while(|word| word.parse().ok()).collect()).collect();
    let free = |key: i32| {
        let row = rows.iter().find(|row| row.len() > 13 && row[0] == i64::from(key))?;
        Some(row[6] == 0 && (!alive(row[4] as i32) || now - row[13] > 5))
    };
    KEYS.into_iter().filter(|&key| free(key).or_else(|| free(key + 1)).unwrap_or(false)).collect()
}

/// Убрать брошенные буферы. Вызывать перед новым звуком и после принудительной остановки плеера.
#[cfg(target_os = "linux")]
pub fn free_abandoned() {
    let Ok(table) = std::fs::read_to_string("/proc/sysvipc/shm") else { return };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs() as i64);
    for key in abandoned(&table, now, |pid| unsafe { libc::kill(pid, 0) } == 0) {
        unsafe {
            for part in [key, key + 1] {
                let id = libc::shmget(part, 0, 0);
                if id >= 0 {
                    libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut());
                }
            }
            let id = libc::semget(key, 0, 0);
            if id >= 0 {
                libc::semctl(id, 0, libc::IPC_RMID);
            }
        }
        log::info!("звук: убран общий буфер, брошенный остановленным плеером");
    }
}

#[cfg(not(target_os = "linux"))]
pub fn free_abandoned() {}

/// Подготавливает низколатентный `/etc/asound.conf` для секций `type dmix`:
/// уменьшает `period_size` (>= 960 -> 480, т.е. 5 мс @ 96 кГц / 10 мс @ 48 кГц)
/// и `buffer_size` (>= 7680 -> 3840, т.е. 40 мс @ 96 кГц / 80 мс @ 48 кГц).
/// Возвращает `None`, если конфиг уже низколатентный или не содержит подходящих `dmix`-блоков.
pub fn low_latency_asound(conf: &str) -> Option<String> {
    let mut out = String::with_capacity(conf.len());
    let mut changed = false;
    let mut depth: i32 = 0;
    let mut dmix_depth: Option<i32> = None;

    for line in conf.split_inclusive('\n') {
        let trimmed = line.trim();
        let mut rewritten = None;

        if trimmed.starts_with("type ") && trimmed.split_whitespace().nth(1) == Some("dmix") && depth > 0 {
            dmix_depth = Some(depth);
        } else if dmix_depth.is_some() {
            let mut parts = trimmed.split_whitespace();
            if let (Some(key), Some(val_str), None) = (parts.next(), parts.next(), parts.next())
                && let Ok(val) = val_str.parse::<u32>()
            {
                let target = match key {
                    "period_size" if val >= 960 => Some(480u32),
                    "buffer_size" if val >= 7680 => Some(3840u32),
                    _ => None,
                };
                if let Some(next_val) = target {
                    let indent_len = line.len() - line.trim_start().len();
                    let ending = if line.ends_with("\r\n") {
                        "\r\n"
                    } else if line.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    rewritten = Some(format!("{}{} {}{}", &line[..indent_len], key, next_val, ending));
                    changed = true;
                }
            }
        }

        out.push_str(rewritten.as_deref().unwrap_or(line));

        for ch in trimmed.chars() {
            match ch {
                '#' => break,
                '{' => depth += 1,
                '}' => {
                    depth = (depth - 1).max(0);
                    if dmix_depth.is_some_and(|d| depth < d) {
                        dmix_depth = None;
                    }
                }
                _ => {}
            }
        }
    }

    changed.then_some(out)
}

/// Синхронизирует bind-mount низколатентного `/etc/asound.conf` на Linux-станциях.
/// При выключении снимает bind-mount и удаляет `<data_dir>/asound.conf.lowlat`.
#[cfg(target_os = "linux")]
pub fn sync_low_latency_asound(data_dir: &std::path::Path, enabled: bool) {
    use std::process::Command;

    const TARGET: &str = "/etc/asound.conf";
    let lowlat_path = data_dir.join("asound.conf.lowlat");
    let is_mounted = || {
        std::fs::read_to_string("/proc/mounts")
            .map(|m| m.contains(" /etc/asound.conf "))
            .unwrap_or(false)
    };

    if !enabled {
        if is_mounted() {
            match Command::new("umount").arg(TARGET).status() {
                Ok(st) if st.success() => {
                    log::info!("звук: снят низколатентный bind-mount {TARGET}");
                    free_abandoned();
                }
                Ok(st) => log::warn!("звук: umount {TARGET} завершился со статусом {st}"),
                Err(e) => log::warn!("звук: не удалось выполнить umount {TARGET}: {e}"),
            }
        }
        let _ = std::fs::remove_file(&lowlat_path);
        return;
    }

    let Ok(current) = std::fs::read_to_string(TARGET) else {
        return;
    };
    if is_mounted() && lowlat_path.exists() {
        return;
    }
    let Some(patched) = low_latency_asound(&current) else {
        return;
    };
    if let Err(e) = std::fs::write(&lowlat_path, patched) {
        log::warn!("звук: не удалось записать {}: {e}", lowlat_path.display());
        return;
    }
    match Command::new("mount")
        .arg("--bind")
        .arg(&lowlat_path)
        .arg(TARGET)
        .status()
    {
        Ok(st) if st.success() => {
            log::info!("звук: включён низколатентный dmix ({} -> {TARGET})", lowlat_path.display());
            free_abandoned();
        }
        Ok(st) => log::warn!("звук: mount --bind {TARGET} завершился со статусом {st}"),
        Err(e) => log::warn!("звук: не удалось выполнить mount --bind {TARGET}: {e}"),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn sync_low_latency_asound(_data_dir: &std::path::Path, _enabled: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "       key      shmid perms                  size  cpid  lpid nattch   uid   gid  cuid  cgid      atime      dtime      ctime                   rss                  swap\n";
    // Снято с Лайта: aplay играет, потом убит.
    const PLAYS: &str = "      1024    6291456   666                   496 23655 23655      1     0     0     0     0 1798377707          0 1798377707                  4096                     0
      1025    6324225   666                 61440 23655 23655      1     0     0     0     0 1798377707          0 1798377707                 61440                     0
";
    const KILLED: &str = "      1024    6291456   666                   496 23655 23655      0     0     0     0     0 1798377707 1798377708 1798377707                  4096                     0
      1025    6324225   666                 61440 23655 23655      0     0     0     0     0 1798377707 1798377708 1798377707                 61440                     0
";
    const NOW: i64 = 1798377709;

    #[test]
    fn a_mixer_left_by_a_killed_player_is_found() {
        assert_eq!(abandoned(&format!("{HEAD}{KILLED}"), NOW, |_| false), [1024]);
        // Номер процесса уже занял кто-то другой: через несколько секунд буфер всё равно брошенный.
        assert_eq!(abandoned(&format!("{HEAD}{KILLED}"), NOW + 60, |_| true), [1024]);
        // Остался только буфер со звуком.
        let half = KILLED.lines().nth(1).unwrap();
        assert_eq!(abandoned(&format!("{HEAD}{half}\n"), NOW, |_| false), [1024]);
    }

    #[test]
    fn a_mixer_in_use_is_left_alone() {
        assert!(abandoned(&format!("{HEAD}{PLAYS}"), NOW + 60, |_| false).is_empty());
        // Плеер только что создал буфер и ещё не подключился к нему.
        assert!(abandoned(&format!("{HEAD}{KILLED}"), NOW, |pid| pid == 23655).is_empty());
        // Чужая память с другим ключом.
        assert!(abandoned(&format!("{HEAD}{}", KILLED.replace("      1024 ", "       777 ").replace("      1025 ", "       778 ")), NOW, |_| false).is_empty());
        assert!(abandoned(HEAD, NOW, |_| false).is_empty() && abandoned("", NOW, |_| false).is_empty());
    }

    #[test]
    fn low_latency_asound_tunes_midi_dmix_and_preserves_other_blocks() {
        let conf = r#"pcm.mixer {
  type dmix
  ipc_key 1024
  slave {
    pcm "hw:0,0"
    channels 4
    rate 96000
    buffer_size 15360
    period_size 1920
  }
}

pcm.other {
  type hw
  buffer_size 15360
  period_size 1920
}
"#;
        let out = low_latency_asound(conf).expect("should rewrite dmix");
        assert!(out.contains("    buffer_size 3840\n"));
        assert!(out.contains("    period_size 480\n"));
        // Блок вне type dmix не трогается.
        assert!(out.contains("pcm.other {\n  type hw\n  buffer_size 15360\n  period_size 1920\n}"));
        // Повторный вызов возвращает None (идемпотентность).
        assert!(low_latency_asound(&out).is_none());
    }
}
