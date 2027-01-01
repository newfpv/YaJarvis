mod api;
pub(crate) mod engine;
#[cfg(target_os = "linux")]
mod store;
#[cfg(not(target_os = "linux"))]
mod store {
    use super::Settings;

    // No Runtime can be initialized off Linux. Keep the routes returning 503.
    pub(super) struct Store(());
    impl Store {
        pub fn save(&self, _: &Settings) -> Result<(), String> {
            Err("Подсветка недоступна на этой платформе".into())
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests;
use engine::Settings;
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
const SAMPLE_TTL: Duration = Duration::from_millis(200);

pub(crate) struct Runtime {
    // Serializes panel transactions, never acquired by the LED thread.
    store: Mutex<store::Store>,
    published: Mutex<Arc<Settings>>,
    sample: Mutex<Option<Sample>>,
}

#[derive(Clone)]
struct Sample {
    at: Instant,
    settings: Arc<Settings>,
    output: bool,
    error: Option<String>,
}

impl Runtime {
    #[cfg(target_os = "linux")]
    fn open(root: &Path) -> Result<Self, String> {
        let (store, saved) = store::Store::open(root)?;
        Ok(Self {
            store: Mutex::new(store),
            published: Mutex::new(Arc::new(saved)),
            sample: Mutex::new(None),
        })
    }

    fn snapshot(&self) -> Arc<Settings> {
        self.published.lock().unwrap().clone()
    }

    fn publish(&self, settings: Arc<Settings>) {
        *self.published.lock().unwrap() = settings;
        crate::led::wake_ambilight();
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn init(root: &Path) {
    match Runtime::open(root) {
        Ok(app) => {
            let _ = RUNTIME.set(app);
        }
        Err(e) => log::warn!("ambilight: {e}"),
    }
}

pub(crate) fn current() -> Option<Arc<Settings>> {
    let app = runtime()?;
    // Never wait on a panel transaction in the LED thread.
    thread_local! {
        static LAST: std::cell::RefCell<Option<Arc<Settings>>> = const { std::cell::RefCell::new(None) };
    }
    LAST.with_borrow_mut(|last| {
        if let Ok(s) = app.published.try_lock() {
            *last = Some(s.clone());
        }
        last.clone()
    })
}

pub(crate) fn report(settings: &Arc<Settings>, output: bool, error: Option<&str>) {
    if let Some(app) = runtime() {
        if let Ok(mut slot) = app.sample.try_lock() {
            *slot = Some(Sample {
                at: Instant::now(),
                settings: settings.clone(),
                output,
                error: error.map(|s| s.chars().take(240).collect()),
            });
        }
    }
}

pub(crate) fn runtime() -> Option<&'static Runtime> {
    RUNTIME.get()
}
