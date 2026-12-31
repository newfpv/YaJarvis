//! Bounded in-memory voice diagnostics. Only fixed event names and durations.
//! A separate handle per dialog keeps concurrent sessions and old callbacks apart.
use crate::settings::Profile;
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};
static RECENT: Mutex<VecDeque<Run>> = Mutex::new(VecDeque::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize, Clone)]
struct Run {
    id: u64,
    profile: String,
    time: u64,
    before_wake_ms: Option<u64>,
    classic: bool,
    mic: String,
    gate: bool,
    engine: String,
    stt: String,
    llm: String,
    tts: String,
    #[serde(skip)]
    origin: Instant,
    events: Vec<(&'static str, u64)>,
    end: Option<u64>,
}
fn ms(at: Instant) -> u64 {
    at.elapsed().as_millis() as u64
}

// 16 kHz pre-roll. Estimate the beginning of the wake phrase only when a
// sustained onset follows a quiet interval. Keep no samples or transcripts.
pub fn onset_ms(pcm: &[i16]) -> Option<u64> {
    let levels: Vec<f64> = pcm
        .rchunks_exact(320)
        .take(100)
        .map(|chunk| (chunk.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() / 320.).sqrt())
        .collect();
    if levels.len() < 15 {
        return None;
    }
    let mut sorted = levels.clone();
    sorted.sort_by(f64::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let limit = (floor * 2.5).max(floor + 50.);
    let first = levels
        .windows(4)
        .position(|w| w.iter().filter(|x| **x > limit).count() >= 3)?;
    if first > 30 {
        return None;
    }
    let quiet = levels[first..]
        .windows(10)
        .position(|w| w.iter().all(|v| *v <= limit))?
        + first;
    if levels[..quiet].iter().filter(|x| **x > limit).count() < 6 {
        return None;
    }
    Some(quiet as u64 * 20)
}
#[cfg(test)]
#[test]
fn wake_estimate_rejects_noise_and_single_clicks() {
    let mut buf = vec![10i16; 32000];
    assert_eq!(onset_ms(&buf), None);
    buf[30000] = 10000;
    assert_eq!(onset_ms(&buf), None);
    buf[22400..].fill(600);
    assert_eq!(onset_ms(&buf), Some(600));
    buf.fill(600);
    assert_eq!(onset_ms(&buf), None);
}

#[derive(Default)]
pub struct Flow(OnceLock<u64>, AtomicU64);
impl Flow {
    pub fn begin(
        &self,
        p: &Profile,
        at: Instant,
        word: bool,
        settings: &crate::settings::Settings,
        before_wake_ms: Option<u64>,
    ) {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if self.0.set(id).is_err() {
            return;
        }
        let mut q = RECENT.lock().unwrap();
        if q.len() >= 12 {
            q.pop_back();
        }
        q.push_front(Run {
            id,
            profile: p.id.clone(),
            before_wake_ms,
            classic: p.is_classic(),
            mic: format!("{:?}", settings.classic_mic),
            gate: settings.classic_native_vad,
            engine: p.engine.clone(),
            stt: p.effective_stt_engine().into(),
            llm: p.effective_llm_engine().into(),
            tts: p.effective_tts_engine().into(),
            time: (SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64)
                .saturating_sub(ms(at)),
            origin: at,
            events: vec![(if word { "wake" } else { "start" }, 0), ("open", ms(at))],
            end: None,
        });
    }
    pub fn estimated_end(&self, ms_before_final:u64) {
        let Some(id)=self.0.get() else { return };
        let mut rows=RECENT.lock().unwrap();
        let Some(row)=rows.iter_mut().find(|x| x.id==*id) else {return};
        if row.events.iter().any(|(k,_)| matches!(*k, "EstimatedEnd"|"Think"|"Answer")) {return}
        if let Some(pos)=row.events.iter().position(|(k,_)| *k=="Recognized") {
            let at=row.events[pos].1.saturating_sub(ms_before_final);
            if row.events.iter().any(|(k,t)| *k=="Stream" && *t<=at) {
                row.events.insert(pos,("EstimatedEnd",at));
            }
        }
    }
    pub fn hit(&self, e: Event) {
        self.hit_at(e,Instant::now());
    }
    pub fn hit_at(&self,e:Event,at:Instant) {
        let Some(id) = self.0.get() else { return };
        let mask = 1u64 << e as u8;
        if self.1.load(Ordering::Relaxed) & mask != 0
            || self.1.fetch_or(mask, Ordering::Relaxed) & mask != 0
        {
            return;
        }
        if let Some(row) = RECENT.lock().unwrap().iter_mut().find(|x| x.id == *id) {
            let offset=at.saturating_duration_since(row.origin).as_millis() as u64;
            let index=row.events.partition_point(|(_,time)| *time<=offset);
            row.events.insert(index,(e.label(),offset));
        }
    }
}
impl Drop for Flow {
    fn drop(&mut self) {
        if let Some(id) = self.0.get() {
            if let Some(row) = RECENT.lock().unwrap().iter_mut().find(|x| x.id == *id) {
                row.end = Some(ms(row.origin));
            }
        }
    }
}
macro_rules! events {
    ($($name:ident),*)=>{
        #[derive(Copy,Clone)]
        pub enum Event {$($name),*}
        impl Event{fn label(self)->&'static str{match self{$(Self::$name=>stringify!($name)),*}}}
    }
}
events!(
    Ready,
    Speech,
    VadEnd,
    NativeEnd,
    Pause,
    Stream,
    Batch,
    Recognized,
    Plugins,
    Checked,
    Think,
    Token,
    Answer,
    Tool,
    Synthesis,
    Audio,
    NativeAudio,
    NativeDone,
    Drained,
    Error,
    Timeout,
    Rejected,
    LiveInput,
    LiveText,
    LiveDone
);
pub async fn recent() -> axum::Json<serde_json::Value> {
    let rows = RECENT.lock().unwrap().clone();
    axum::Json(
        serde_json::json!({"runs":rows,"now":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()}),
    )
}

#[cfg(test)]
#[test]
fn independent_and_bounded() {
    let p = Profile::default();
    let a = Flow::default();
    let b = Flow::default();
    a.begin(&p, Instant::now(), true, &Default::default(), None);
    b.begin(&p, Instant::now(), false, &Default::default(), None);
    a.hit(Event::Batch);
    a.hit(Event::Batch);
    b.hit(Event::Ready);
    drop(b);
    {
        let q = RECENT.lock().unwrap();
        assert!(q[0].end.is_some());
        assert_eq!(q[1].events.len(), 3);
        assert_eq!(q[1].events[2].0, "Batch");
    }
    for _ in 0..15 {
        Flow::default().begin(&p, Instant::now(), true, &Default::default(), None);
    }
    assert_eq!(RECENT.lock().unwrap().len(), 12);
}
