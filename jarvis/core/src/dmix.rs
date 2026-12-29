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
}
