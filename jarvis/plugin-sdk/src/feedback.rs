//! Optional metadata from the host. Session-relative observations only.
/// Old hosts omit extensions and feedback entirely.
pub fn supports(open: &serde_json::Value, name: &str) -> bool {
    open["extensions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == name))
}

#[derive(Default)]
pub struct Observer {
    pub last_us: u64,
    pub transitions: u32,
    pub overlaps: u32,
    pub skipped: u32,
    pub coalesced: u32,
    pub gated: bool,
    pub playback_edges: u32,
}

impl Observer {
    pub fn observe(&mut self, feed: &serde_json::Value) {
        let f = &feed["feedback"];
        let Some(edges) = f["edges"].as_array().filter(|v| v.len() <= 16) else {
            return;
        };
        // Events in a single batch can have the same timestamp.
        let previous = (self.transitions > 0).then_some(self.last_us);
        let mut seen = false;
        for pair in edges {
            let (Some(kind), Some(at)) = (
                pair.get(0).and_then(|x| x.as_str()),
                pair.get(1).and_then(|x| x.as_u64()),
            ) else {
                continue;
            };
            if previous.is_some_and(|last| at <= last) || at < self.last_us {
                continue;
            }
            match kind {
                "double_talk" => self.overlaps = self.overlaps.saturating_add(1),
                "activity" | "quiet" | "gate" => (),
                "received" | "queued" | "pending" | "empty" | "active_est" | "drained_est"
                | "cut" | "stopped" => self.playback_edges = self.playback_edges.saturating_add(1),
                _ => continue,
            }
            self.last_us = at;
            self.transitions = self.transitions.saturating_add(1);
            seen = true;
        }
        if seen {
            self.skipped = self
                .skipped
                .saturating_add(f["skipped"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32);
            self.coalesced = self
                .coalesced
                .saturating_add(f["coalesced"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32);
            if let Some(input) = f["input"]
                .as_array()
                .filter(|a| a.len() == 3 && a.iter().all(|x| x.is_boolean()))
            {
                self.gated = input[1] == true || input[2] == true;
            }
        }
    }
}

#[test]
fn old_hosts_and_delayed_edges() {
    use serde_json::json;
    let mut s = Observer::default();
    assert!(!supports(&json!({}), "input.v1"));
    for feed in [
        json!({}),
        json!({"feedback":{"edges":[["activity",10],["double_talk",11]],"input":[false,true,false]}}),
        json!({"feedback":{"edges":[["quiet",5],["unknown",900],null],"input":[false,false,false]}}),
    ] {
        s.observe(&feed);
    }
    s.observe(&json!({"feedback":{"edges":[["double_talk",11]],"coalesced":20}}));
    assert!(s.gated);
    assert_eq!(s.coalesced, 0);
    assert_eq!((s.transitions, s.overlaps, s.last_us), (2, 1, 11));
    s.observe(
        &json!({"feedback":{"edges":[["quiet",41]], "input":[false,false,false],
        "coalesced":55,"skipped":69}}),
    );
    assert_eq!((s.skipped, s.coalesced, s.gated), (69, 55, false));
}
