use super::{Host, Plugin, Runtime};
use jarvis_plugin_sdk::process::rpc::Peer;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

pub(super) const MAX_CONTROLS: usize = 8;
pub(super) const RENDER_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const SET_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const CACHE_TTL: Duration = Duration::from_secs(1);

fn valid_id(id: &str) -> bool {
    let len = id.chars().count();
    (1..=64).contains(&len)
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

fn finite(v: &Value) -> Option<f64> {
    let n = v.as_f64()?;
    n.is_finite().then_some(n)
}

fn trim_to_chars(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect()
}

pub fn checked_control(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let id = obj.get("id")?.as_str()?;
    if !valid_id(id) {
        return None;
    }
    let label_raw = obj.get("label")?.as_str()?;
    let label = trim_to_chars(label_raw, 80);
    if label.is_empty() {
        return None;
    }
    let value = finite(obj.get("value")?)?;
    let min = finite(obj.get("min")?)?;
    let max = finite(obj.get("max")?)?;
    let step = finite(obj.get("step")?)?;
    let span = max - min;
    if !span.is_finite() || span < 1e-9 || step <= 0.0 || step > span || span / step > 1e9 {
        return None;
    }
    let value = value.clamp(min, max);

    let unit_raw = obj.get("unit").and_then(|v| v.as_str()).unwrap_or("");
    let unit_trimmed = unit_raw.trim();
    let unit = if unit_trimmed.chars().count() > 8 {
        String::new()
    } else {
        unit_trimmed.to_string()
    };

    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("label".into(), json!(label));
    out.insert("value".into(), json!(value));
    out.insert("min".into(), json!(min));
    out.insert("max".into(), json!(max));
    out.insert("step".into(), json!(step));
    out.insert("unit".into(), json!(unit));

    if let Some(hint_raw) = obj.get("hint").and_then(|v| v.as_str()) {
        let hint = trim_to_chars(hint_raw, 120);
        if !hint.is_empty() {
            out.insert("hint".into(), json!(hint));
        }
    }

    Some(Value::Object(out))
}

pub fn checked_list(raw: &Value) -> Vec<Value> {
    let items = raw
        .get("controls")
        .and_then(|v| v.as_array())
        .or_else(|| raw.as_array());
    let Some(items) = items else {
        return Vec::new();
    };
    let mut ids = HashSet::new();
    items
        .iter()
        .filter_map(checked_control)
        .filter(|c| ids.insert(c["id"].as_str().unwrap().to_owned()))
        .take(MAX_CONTROLS)
        .collect()
}

#[derive(Default)]
pub(super) struct Cache {
    at: Option<Instant>,
    controls: Vec<Value>,
}

impl Cache {
    pub(super) fn get(&self, now: Instant) -> Option<Vec<Value>> {
        let at = self.at?;
        if now.duration_since(at) < CACHE_TTL {
            Some(self.controls.clone())
        } else {
            None
        }
    }

    pub(super) fn put(&mut self, controls: Vec<Value>, now: Instant) {
        self.at = Some(now);
        self.controls = controls;
    }

    pub(super) fn clear(&mut self) {
        self.at = None;
        self.controls.clear();
    }
}

fn connection(p: &Plugin) -> Option<Peer> {
    if !p.manifest.volume_controls || p.manifest.kind != "rust" || p.manifest.api != 2 {
        return None;
    }
    let peer = match p.rt.as_ref()? {
        Runtime::Process(rt) if rt.running() => rt.peer()?.0,
        Runtime::Official(rt) => rt.peer(),
        _ => return None,
    };
    peer.running().then_some(peer)
}

async fn render(peer: &Peer) -> Vec<Value> {
    match peer
        .call("panel.volume.render", json!({}), RENDER_TIMEOUT)
        .await
    {
        Ok(raw) => checked_list(&raw),
        Err(_) => Vec::new(),
    }
}

// Сверяем ID и диапазон с текущим набором регуляторов на том же соединении.
// После перезапуска плагина запоздалый запрос не попадёт в новый процесс.
async fn change(peer: &Peer, id: &str, value: f64) -> Result<Vec<Value>, String> {
    let c = render(peer)
        .await
        .into_iter()
        .find(|c| c["id"] == id)
        .ok_or("Регулятор громкости недоступен")?;
    let (min, max, step) = (
        c["min"].as_f64().unwrap(),
        c["max"].as_f64().unwrap(),
        c["step"].as_f64().unwrap(),
    );
    let steps = (value - min) / step;
    if !(min..=max).contains(&value) || (value != max && (steps - steps.round()).abs() > 1e-6) {
        return Err("Недопустимый уровень громкости".into());
    }
    let raw = peer
        .call(
            "panel.volume.set",
            json!({"id": id, "value": value}),
            SET_TIMEOUT,
        )
        .await?;
    let items = raw
        .get("controls")
        .unwrap_or(&raw)
        .as_array()
        .ok_or("Некорректный ответ плагина")?;
    let controls = checked_list(&raw);
    if !items.is_empty() && controls.is_empty() {
        return Err("Плагин вернул некорректные регуляторы".into());
    }
    Ok(controls)
}

impl Host {
    async fn collect_volume_controls(&self, changed: Option<(&str, Vec<Value>)>) -> Vec<Value> {
        let mut targets: Vec<_> = self
            .inner
            .lock()
            .unwrap()
            .plugins
            .iter()
            .filter_map(|(id, p)| Some((id.clone(), connection(p)?)))
            .collect();
        targets.sort_by(|a, b| a.0.cmp(&b.0));
        let calls = targets.into_iter().map(|(id, peer)| {
            let updated = changed
                .as_ref()
                .filter(|(name, _)| *name == id)
                .map(|(_, rows)| rows.clone());
            async move {
                let mut rows = match updated {
                    Some(rows) => rows,
                    None => render(&peer).await,
                };
                if !peer.running() {
                    return Vec::new();
                }
                for c in &mut rows {
                    c["plugin"] = json!(id);
                }
                rows
            }
        });
        let controls: Vec<_> = futures_util::future::join_all(calls)
            .await
            .into_iter()
            .flatten()
            .take(MAX_CONTROLS)
            .collect();
        controls
    }

    pub async fn player_volume_controls(&self) -> Vec<Value> {
        let mut cache = self.volume_cache.lock().await;
        if let Some(cached) = cache.get(Instant::now()) {
            return cached;
        }
        let controls = self.collect_volume_controls(None).await;
        cache.put(controls.clone(), Instant::now());
        controls
    }

    pub async fn set_player_volume(
        &self,
        plugin: &str,
        id: &str,
        value: f64,
    ) -> Result<Vec<Value>, String> {
        if !value.is_finite() {
            return Err("value must be finite".into());
        }
        // Запись и фоновый опрос упорядочены, старый GET не перезапишет кеш после SET.
        let mut cache = self.volume_cache.lock().await;
        let peer = {
            let g = self.inner.lock().unwrap();
            let p = g.plugins.get(plugin).ok_or("plugin not found")?;
            if !p.manifest.volume_controls {
                return Err("plugin has no volume controls".into());
            }
            connection(p).ok_or("plugin not running")?
        };
        cache.clear();
        let rows = change(&peer, id, value).await?;
        if !peer.running() {
            return Err("Связь с плагином прервана".into());
        }
        let controls = self.collect_volume_controls(Some((plugin, rows))).await;
        cache.put(controls.clone(), Instant::now());
        Ok(controls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn setter_checks_live_range_and_id_before_sending() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{duplex, split};
        let (a, b) = duplex(8192);
        let (ar, aw) = split(a);
        let (br, bw) = split(b);
        let peer = Peer::open(ar, aw, Box::new(|_, _, _| panic!("unexpected callback")));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let seen = writes.clone();
        let player = Peer::open(
            br,
            bw,
            Box::new(move |_, method, args| {
                let seen = seen.clone();
                Box::pin(async move {
                    let value = match method.as_str() {
                        "panel.volume.render" => json!(21),
                        "panel.volume.set" => {
                            seen.lock().unwrap().push(args.clone());
                            args["value"].clone()
                        }
                        _ => panic!("unexpected call"),
                    };
                    let row = json!({"id":"level","label":"Выход","min":1,"max":91,"step":5,"value":value});
                    Ok(json!({"controls":[row,row]}))
                })
            }),
        );
        for (id, value) in [
            ("other", 21.),
            ("level", 0.),
            ("level", 25.),
            ("level", 96.),
        ] {
            assert!(change(&peer, id, value).await.is_err());
        }
        let updated = change(&peer, "level", 26.).await.unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0]["value"].as_f64(), Some(26.));
        assert_eq!(
            *writes.lock().unwrap(),
            vec![json!({"id":"level","value":26.0})]
        );
        player.close();
        peer.closed().await;
        assert!(change(&peer, "level", 31.).await.is_err());
    }

    #[test]
    fn checked_control_clamps_and_trims() {
        let raw = json!({
            "id":"aa:bb",
            "label":" JBL ",
            "value":150,
            "min":0,
            "max":100,
            "step":5,
            "unit":"%",
            "hint":"h"
        });
        let got = checked_control(&raw).expect("valid control");
        assert_eq!(got["id"], "aa:bb");
        assert_eq!(got["label"], "JBL");
        assert_eq!(got["value"].as_f64(), Some(100.0));
        assert_eq!(got["min"].as_f64(), Some(0.0));
        assert_eq!(got["max"].as_f64(), Some(100.0));
        assert_eq!(got["step"].as_f64(), Some(5.0));
        assert_eq!(got["unit"], "%");
        assert_eq!(got["hint"], "h");
    }

    #[test]
    fn checked_control_rejects_bad_fields() {
        // bad ids
        for id in ["", "a b", "a/b", &"a".repeat(65)] {
            let raw = json!({"id":id,"label":"L","value":1,"min":0,"max":10,"step":1,"unit":"%"});
            assert!(
                checked_control(&raw).is_none(),
                "id should be rejected: {id:?}"
            );
        }
        // empty label
        let raw = json!({"id":"ok","label":"  ","value":1,"min":0,"max":10,"step":1,"unit":"%"});
        assert!(checked_control(&raw).is_none());

        // non-number / NaN / inf for value/min/max/step (NaN/inf not representable in JSON Values; guard is defensive)
        for (field, bad) in [
            ("value", json!("x")),
            ("min", json!(null)),
            ("max", json!(true)),
            ("step", json!("1")),
        ] {
            let mut raw =
                json!({"id":"ok","label":"L","value":1,"min":0,"max":10,"step":1,"unit":"%"});
            raw[field] = bad;
            assert!(
                checked_control(&raw).is_none(),
                "field {field} should reject non-number"
            );
        }
        // min >= max
        let raw = json!({"id":"ok","label":"L","value":1,"min":10,"max":10,"step":1,"unit":"%"});
        assert!(checked_control(&raw).is_none());
        let raw = json!({"id":"ok","label":"L","value":1,"min":10,"max":5,"step":1,"unit":"%"});
        assert!(checked_control(&raw).is_none());
        // step <= 0
        let raw = json!({"id":"ok","label":"L","value":1,"min":0,"max":10,"step":0,"unit":"%"});
        assert!(checked_control(&raw).is_none());
        let raw = json!({"id":"ok","label":"L","value":1,"min":0,"max":10,"step":-1,"unit":"%"});
        assert!(checked_control(&raw).is_none());

        // label 100->80; hint 200->120; unit >8 -> ""
        let raw = json!({
            "id":"ok",
            "label": "x".repeat(100),
            "value":5,
            "min":0,
            "max":10,
            "step":1,
            "unit":"percent!!", // 9 chars
            "hint":"h".repeat(200)
        });
        let got = checked_control(&raw).expect("valid after truncation");
        assert_eq!(got["label"].as_str().unwrap().chars().count(), 80);
        assert_eq!(got["hint"].as_str().unwrap().chars().count(), 120);
        assert_eq!(got["unit"], "");
    }

    #[test]
    fn checked_list_limits_and_skips_invalid() {
        // 12 valid controls -> len 8
        let controls: Vec<Value> = (0..12)
            .map(|i| {
                json!({
                    "id": format!("id{i}"),
                    "label": format!("L{i}"),
                    "value": i,
                    "min": 0,
                    "max": 100,
                    "step": 1,
                    "unit": "%"
                })
            })
            .collect();
        let got = checked_list(&json!({"controls": controls}));
        assert_eq!(got.len(), 8);

        // broken entries skipped
        let mixed = json!({"controls":[
            {"id":"ok","label":"L","value":1,"min":0,"max":10,"step":1,"unit":"%"},
            {"id":"bad id","label":"L","value":1,"min":0,"max":10,"step":1,"unit":"%"},
            {"id":"ok2","label":"L2","value":2,"min":0,"max":10,"step":1,"unit":"%"}
        ]});
        let got = checked_list(&mixed);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["id"], "ok");
        assert_eq!(got[1]["id"], "ok2");

        // empty / no controls -> []
        assert!(checked_list(&json!({})).is_empty());
        assert!(checked_list(&json!({"controls":[]})).is_empty());
        assert!(checked_list(&json!(null)).is_empty());
    }

    #[test]
    fn cache_ttl_expires_and_caches_empty() {
        let mut cache = Cache::default();
        let t0 = Instant::now();
        let c = json!({"id":"x","label":"X","value":1,"min":0,"max":2,"step":1,"unit":""});
        cache.put(vec![c.clone()], t0);
        let got = cache.get(t0 + Duration::from_millis(500)).expect("fresh");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["id"], "x");
        assert!(
            cache.get(t0 + Duration::from_millis(1500)).is_none(),
            "expired"
        );

        let t1 = t0 + Duration::from_secs(10);
        cache.put(vec![], t1);
        let got = cache
            .get(t1 + Duration::from_millis(200))
            .expect("empty cached");
        assert!(got.is_empty());
    }
}
