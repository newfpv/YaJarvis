//! Negotiated control metadata on the existing feed. No PCM or new RPCs.
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Instant;

// Latest observation per family. No control signal goes through this buffer.
fn family(name: &str) -> u8 {
    match name {
        "activity" | "quiet" => 0,
        "gate" => 1,
        "double_talk" => 2,
        "pending" | "empty" => 3,
        "queued" => 4,
        _ => 5, // active, drained, cut or stopped
    }
}

#[derive(Default)]
struct State {
    input: Option<(bool, bool, bool)>,
    edges: Vec<(&'static str, u64)>,
    coalesced: u32,
    queued: bool,
    pending: bool,
    active: bool,
}

pub(super) struct Feedback {
    start: Instant,
    state: Mutex<State>,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            state: Mutex::default(),
        }
    }
}

impl Feedback {
    fn push(&self, s: &mut State, name: &'static str) {
        if let Some(i) = s
            .edges
            .iter()
            .position(|(old, _)| family(old) == family(name))
        {
            s.edges.remove(i);
            s.coalesced = s.coalesced.saturating_add(1);
        }
        s.edges
            .push((name, self.start.elapsed().as_micros() as u64));
    }

    pub fn edge(&self, name: &'static str) {
        self.push(&mut self.state.lock().unwrap(), name);
    }

    pub fn input(&self, active: bool, muted: bool, gated: bool) {
        let mut s = self.state.lock().unwrap();
        let now = (active && !muted && !gated, muted, gated);
        let old = s.input.replace(now);
        if old == Some(now) {
            return;
        }
        if old.is_none_or(|v| v.0 != now.0) {
            self.push(&mut s, if now.0 { "activity" } else { "quiet" });
        }
        if old.is_none_or(|v| v.1 != muted || v.2 != gated) {
            self.push(&mut s, "gate");
        }
    }

    // Keep only transitions. Player backlog counts bytes not yet handed to aplay.
    pub fn output(&self, event: &'static str) {
        let mut s = self.state.lock().unwrap();
        let changed = match event {
            "queued" => !std::mem::replace(&mut s.queued, true),
            // "queued" means the first admission of this playout, not queue depth.
            "pending" => !std::mem::replace(&mut s.pending, true),
            "empty" => std::mem::take(&mut s.pending),
            "active_est" => !std::mem::replace(&mut s.active, true),
            "drained_est" | "stopped" | "cut" => {
                let had = s.pending || s.active || s.queued;
                s.pending = false;
                s.queued = false;
                s.active = false;
                had || event != "drained_est"
            }
            _ => false,
        };
        if changed {
            self.push(&mut s, event);
        }
    }

    pub fn attach(&self, packet: &mut Value) {
        let mut s = self.state.lock().unwrap();
        if s.edges.is_empty() {
            return;
        }
        packet["feedback"] = json!({"edges":s.edges, "coalesced":s.coalesced, "input":s.input,
            "output":[s.queued,s.pending,s.active]});
        s.edges.clear();
        s.coalesced = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeats_and_long_open_deliver_latest_state() {
        for lost in [69, 55] {
            let f = Feedback::default();
            for i in 0..(16 + lost - 1) {
                f.input(i % 2 == 0, false, false);
            }
            let mut p = json!({});
            f.attach(&mut p);
            let meta = &p["feedback"];
            assert_eq!(meta["edges"].as_array().unwrap().len(), 2);
            assert_eq!(meta["coalesced"], 16 + lost - 2);
            assert_eq!(meta["input"], json!([false, false, false]));
        }
        let f = Feedback::default();
        for _ in 0..10000 {
            for event in ["queued", "pending", "active_est"] {
                f.output(event);
            }
        }
        let mut p = json!({});
        f.attach(&mut p);
        assert_eq!(p["feedback"]["edges"].as_array().unwrap().len(), 3);
        assert_eq!(p["feedback"]["coalesced"], 0);
    }

    #[test]
    fn edges_only_and_bounded_during_open() {
        let f = Feedback::default();
        for _ in 0..100 {
            f.input(true, false, false);
        }
        let mut p = json!({});
        f.attach(&mut p);
        assert_eq!(p["feedback"]["edges"].as_array().unwrap().len(), 2);
        let mut next = json!({});
        f.attach(&mut next);
        assert_eq!(next, json!({}));
        f.input(true, true, false);
        f.attach(&mut next);
        assert_eq!(next["feedback"]["input"], json!([false, true, false]));
        for _ in 0..100 {
            f.edge("double_talk");
            f.output("pending");
            f.output("empty");
        }
        f.output("active_est");
        f.output("drained_est");
        f.output("stopped");
        f.attach(&mut next);
        let edges = next["feedback"]["edges"].as_array().unwrap();
        assert_eq!(
            edges.iter().map(|e| &e[0]).collect::<Vec<_>>(),
            ["double_talk", "empty", "stopped"]
        );
        assert_eq!(next["feedback"]["coalesced"], 300);
        assert_eq!(next["feedback"]["output"], json!([false, false, false]));
    }
}
