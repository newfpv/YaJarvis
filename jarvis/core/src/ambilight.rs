mod api;
mod voice;
pub(crate) use voice::{available, tool, voice, wanted};
pub(crate) mod engine;
#[cfg(target_os = "linux")]
mod store;
#[cfg(not(target_os = "linux"))]
mod store {
    use super::{Settings, Value};

    // No Runtime can be initialized off Linux. Keep the routes returning 503.
    pub(super) struct Store(());
    impl Store {
        pub fn save(&self, _: &Settings) -> Result<(), String> {
            Err("Подсветка недоступна на этой платформе".into())
        }
        pub fn presets(&self) -> Result<Value, String> {
            Err("Подсветка недоступна на этой платформе".into())
        }
        pub fn save_presets(&self, _: &Value) -> Result<(), String> {
            Err("Подсветка недоступна на этой платформе".into())
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
mod tests;
use engine::{Settings, Spectrum};
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
const TTL: Duration = Duration::from_secs(30);
const SAMPLE_TTL: Duration = Duration::from_millis(200);
pub(crate) struct Runtime {
    // Serializes panel transactions, never acquired by the LED thread.
    store: Mutex<store::Store>,
    published: Mutex<Arc<Snapshot>>,
    sample: Mutex<Option<Sample>>,
}
#[derive(Clone)]
struct Preview {
    id: String,
    silent: bool,
    settings: Arc<Settings>,
    deadline: Instant,
}
#[derive(Clone)]
struct Snapshot {
    saved: Arc<Settings>,
    preview: Option<Preview>,
}
impl Snapshot {
    fn active(&self) -> Option<&Preview> {
        self.preview
            .as_ref()
            .filter(|p| p.deadline > Instant::now())
    }
    fn current(&self) -> (Arc<Settings>, bool) {
        match self.active() {
            Some(p) => (p.settings.clone(), p.silent),
            None => (self.saved.clone(), false),
        }
    }
}
impl Runtime {
    #[cfg(target_os = "linux")]
    fn open(root: &Path) -> Result<Self, String> {
        let (store, saved) = store::Store::open(root)?;
        Ok(Self {
            sample: Mutex::new(None),
            store: Mutex::new(store),
            published: Mutex::new(Arc::new(Snapshot {
                saved: Arc::new(saved),
                preview: None,
            })),
        })
    }
    fn snapshot(&self) -> Arc<Snapshot> {
        self.published.lock().unwrap().clone()
    }
    fn publish(&self, s: Snapshot) {
        *self.published.lock().unwrap() = Arc::new(s);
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

pub(crate) fn current() -> Option<(Arc<Settings>, bool)> {
    let app = RUNTIME.get()?;
    // Never wait on a panel write. Even the cached snapshot checks preview expiry.
    thread_local! {
        static LAST: std::cell::RefCell<Option<Arc<Snapshot>>> = const { std::cell::RefCell::new(None) };
    }
    LAST.with_borrow_mut(|last| {
        if let Ok(s) = app.published.try_lock() {
            *last = Some(s.clone());
        }
        last.as_ref().map(|s| s.current())
    })
}
#[derive(Clone)]
struct Sample {
    at: Instant,
    settings: Arc<Settings>,
    silent: bool,
    audio: Spectrum,
    output: bool,
    error: Option<String>,
}
impl Runtime {
    fn report(
        &self,
        settings: &Arc<Settings>,
        silent: bool,
        audio: &Spectrum,
        output: bool,
        error: Option<&str>,
    ) {
        if let Ok(mut slot) = self.sample.try_lock() {
            // The panel needs only scalars, never copy the cover palette on a tick.
            let audio = Spectrum {
                available: audio.available,
                playing: audio.playing,
                kick: audio.kick,
                level: audio.level,
                beat_count: audio.beat_count,
                missing_beat_count: audio.missing_beat_count,
                ..Default::default()
            };
            *slot = Some(Sample {
                at: Instant::now(),
                settings: settings.clone(),
                silent,
                audio,
                output,
                error: error.map(|s| s.chars().take(240).collect()),
            });
        }
    }
}
pub(crate) fn report(
    settings: &Arc<Settings>,
    silent: bool,
    audio: &Spectrum,
    output: bool,
    error: Option<&str>,
) {
    if let Some(app) = RUNTIME.get() {
        app.report(settings, silent, audio, output, error)
    }
}
pub(crate) fn runtime() -> Option<&'static Runtime> {
    RUNTIME.get()
}
