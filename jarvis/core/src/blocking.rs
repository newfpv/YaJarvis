//! Блокирующая работа внутри async-кода.
//!
//! У рантайма всего два воркера (память колонки), поэтому секунды на флеше (zip, sha256, копия сборки с
//! `fsync`) прямо в задаче замораживают половину панели и сетевых задач. `block_in_place` отдаёт
//! остальные задачи этого воркера соседнему потоку, а работа идёт здесь же, без `'static`-копий данных.

/// Выполнить блокирующую `f` из async-задачи, не занимая воркер рантайма.
/// На однопоточном рантайме (тесты) и вне рантайма просто вызывает `f`.
pub fn block_in_place<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// `std::fs::remove_dir_all`, где «нет такой папки» — не ошибка.
pub fn remove_dir_all_if_exists(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn multi_thread_worker_stays_responsive() {
        // единственный воркер занят блокирующей работой, а таймер другой задачи всё равно срабатывает вовремя
        use std::time::{Duration, Instant};
        let ticker = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Instant::now()
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let heavy = tokio::spawn(async {
            let value = block_in_place(|| {
                std::thread::sleep(Duration::from_millis(300));
                7
            });
            (value, Instant::now())
        });
        let (value, heavy_done) = heavy.await.unwrap();
        let ticked = ticker.await.unwrap();
        assert_eq!(value, 7);
        assert!(ticked + Duration::from_millis(150) < heavy_done, "задача рантайма ждала блокирующую работу");
    }

    #[tokio::test]
    async fn current_thread_runtime_runs_inline() {
        assert_eq!(block_in_place(|| 5), 5);
    }

    #[test]
    fn missing_dir_is_not_an_error() {
        let dir = std::env::temp_dir().join(format!("jarvis-blocking-{}", std::process::id()));
        assert!(remove_dir_all_if_exists(&dir).is_ok());
        std::fs::create_dir_all(dir.join("a")).unwrap();
        assert!(remove_dir_all_if_exists(&dir).is_ok());
        assert!(!dir.exists());
    }
}
