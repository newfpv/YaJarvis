//! Обмен с плагином виртуальных колонок. Выбор физических устройств остаётся у ядра.
use jarvis_plugin_sdk::process::rpc::Peer;
use serde_json::{Value, json};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(3);
const UNAVAILABLE: &str = "Плагин виртуальных колонок не ответил. Обновите список выходов.";

// Идентификаторы физических колонок и Bluetooth создаёт только ядро.
// Виртуальный узел не должен перекрыть их или дать Svelte два одинаковых ключа.
fn snapshot(raw: Value) -> Result<Value, String> {
    let rows = raw["outputs"].as_array().ok_or(UNAVAILABLE)?;
    let mut ids = std::collections::BTreeSet::new();
    let mut outputs = Vec::new();
    for row in rows {
        if row["online"] != true || (row["kind"] != "node" && row["group"] != "virtual") {
            continue;
        }
        let Some(id) = row["node_id"].as_str() else {
            continue;
        };
        if id.is_empty()
            || id.len() > 75
            || id.trim() != id
            || id.chars().any(char::is_control)
            || row["id"].as_str().and_then(|v| v.strip_prefix("node:")) != Some(id)
            || !ids.insert(id)
        {
            continue;
        }
        outputs.push(json!({
            "kind": "node", "group": "virtual", "id": row["id"], "node_id": id, "online": true,
            "label": row["label"].as_str().unwrap_or("Виртуальная колонка"),
            "sub": row["sub"].as_str().unwrap_or(""),
            "icon": row["icon"].as_str().unwrap_or("pc"),
        }));
        if outputs.len() == 64 {
            break;
        }
    }
    let active: std::collections::BTreeSet<_> = raw["active_node_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| ids.contains(*id))
        .collect();
    Ok(json!({
        "outputs": outputs, "active_node_ids": active,
        "active_local": active.is_empty() || raw["active_local"].as_bool().unwrap_or(true),
        "sync_buffer_ms": raw["sync_buffer_ms"].as_u64().unwrap_or(260),
    }))
}

async fn read(peer: &Peer) -> Result<Value, String> {
    snapshot(
        peer.call("audio.outputs", Value::Null, TIMEOUT)
            .await
            .map_err(|_| UNAVAILABLE)?,
    )
}

async fn set(peer: &Peer, request: &Value) -> Result<Value, String> {
    let reply = peer
        .call("audio.set_virtual", request.clone(), TIMEOUT)
        .await
        .map_err(|_| "Плагин не смог переключить виртуальные колонки.")?;
    if reply == false || reply["ok"] == false {
        return Err("Плагин отклонил выбор выхода.".into());
    }
    let after = if reply["outputs"].is_array() {
        snapshot(reply)?
    } else {
        read(peer).await?
    };
    let mut wanted = request["node_ids"].as_array().cloned().unwrap_or_default();
    wanted.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    if after["active_node_ids"].as_array() != Some(&wanted)
        || (!wanted.is_empty() && after["active_local"] != request["local"])
    {
        return Err("Плагин не подтвердил выбор выхода.".into());
    }
    Ok(after)
}

pub(super) struct Outputs {
    peer: Peer,
    pub(super) state: Value,
}

impl Outputs {
    pub(super) async fn load(peer: Option<Peer>) -> Result<Option<Self>, String> {
        let Some(peer) = peer else { return Ok(None) };
        let state = read(&peer).await?;
        Ok(Some(Self { peer, state }))
    }

    /// Сначала ждём подтверждения плагина, затем меняем группу и Bluetooth.
    /// При отказе колонки пытаемся вернуть прежний выбор виртуальных узлов.
    pub(super) async fn switch(
        bridge: Option<&Self>,
        house: &Value,
        local: bool,
        peers: bool,
        nodes: &[String],
        physical: impl std::future::Future<Output = Result<Value, String>>,
    ) -> Result<Value, String> {
        let changed = bridge.filter(|b| {
            !nodes.is_empty()
                || b.state["active_node_ids"]
                    .as_array()
                    .is_some_and(|ids| !ids.is_empty())
        });
        let mut after = bridge.map(|b| b.state.clone());
        if let Some(b) = changed {
            let request = json!({"local": local, "has_physical_peers": peers, "node_ids": nodes});
            after = Some(set(&b.peer, &request).await?);
        }
        let result = physical.await;
        if result.is_err()
            && let Some(b) = changed
        {
            let old = json!({
                "local": b.state["active_local"] == true && house["local_active"] != false,
                "has_physical_peers": house["active_peers"].as_array().is_some_and(|ids| !ids.is_empty()),
                "node_ids": b.state["active_node_ids"],
            });
            if set(&b.peer, &old).await.is_err() {
                return Err("Не удалось вернуть прежние выходы. Проверьте выбор колонок.".into());
            }
        }
        let bt = crate::bluetooth::output_picker_state();
        Ok(super::merge_outputs_snapshot(
            &result?,
            after.as_ref(),
            Some(&bt),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{duplex, split};

    fn devices(active: bool) -> Value {
        let ids: Vec<_> = if active { vec!["desk"] } else { vec![] };
        json!({"active_local":!active, "active_node_ids":ids, "outputs":[
            {"id":"node:desk", "node_id":"desk", "kind":"node", "label":"ПК", "online":true}
        ]})
    }

    fn house() -> Value {
        json!({"local_name":"Колонка", "local_active":true, "peers":[], "active_peers":[]})
    }

    #[test]
    fn only_online_virtual_nodes_have_unique_keys_and_can_be_selected() {
        let mut raw = devices(true);
        let rows = raw["outputs"].as_array_mut().unwrap();
        rows.push(rows[0].clone());
        for (id, name, online) in [
            ("station", "station", true),
            ("bt:headphones", "headphones", true),
            ("node:abc", "other", true),
            ("node:offline", "offline", false),
            ("node:", "", true),
        ] {
            rows.push(json!({"id":id,"node_id":name,"group":"virtual","online":online}));
        }
        raw["active_node_ids"] = json!(["offline", "ghost", "desk", "desk"]);
        let safe = snapshot(raw.clone()).unwrap();
        assert_eq!(safe["outputs"].as_array().unwrap().len(), 1);
        assert_eq!(safe["active_node_ids"], json!(["desk"]));
        let snap = super::super::merge_outputs_snapshot(&house(), Some(&safe), None);
        assert_eq!(snap["active_ids"], json!(["node:desk"]));
        assert_eq!(snap["online_count"], 2);
        let bt = crate::bluetooth::OutputTarget {
            mac: "headphones".into(),
            name: "Наушники".into(),
            active: false,
            icon: "headphones".into(),
            codec: String::new(),
        };
        let plan = |v| super::super::plan_merged_selection(&house(), Some(&safe), Some(&bt), &v);
        assert_eq!(
            plan(json!({"target":"bt:headphones"})).unwrap(),
            (false, vec![], vec![], true)
        );
        assert!(plan(json!({"targets":["node:desk","bt:headphones"]})).is_err());
        assert!(plan(json!({"target":"node:offline"})).is_err());
        raw["active_node_ids"] = json!(["ghost", "offline"]);
        let stale = snapshot(raw).unwrap();
        assert_eq!(stale["active_local"], true);
        let snap = super::super::merge_outputs_snapshot(&house(), Some(&stale), None);
        assert_eq!(snap["active_ids"], json!(["station"]));
    }

    fn pair(handler: jarvis_plugin_sdk::process::rpc::Handler) -> (Peer, Peer) {
        let (a, b) = duplex(8192);
        let (reader, writer) = split(a);
        let (other_reader, other_writer) = split(b);
        (
            Peer::open(
                reader,
                writer,
                Box::new(|_, _, _| Box::pin(async { Err("unexpected".into()) })),
            ),
            Peer::open(other_reader, other_writer, handler),
        )
    }

    #[tokio::test]
    async fn refusal_and_stale_ack_never_change_physical_outputs() {
        for answer in [
            Err("busy".to_string()),
            Ok(json!(false)),
            Ok(devices(false)),
        ] {
            let (peer, _plugin) = pair(Box::new(move |_, method, _| {
                let answer = answer.clone();
                Box::pin(async move {
                    if method == "audio.outputs" {
                        Ok(devices(false))
                    } else {
                        answer
                    }
                })
            }));
            let bridge = Outputs::load(Some(peer)).await.unwrap().unwrap();
            let switch = Outputs::switch(
                Some(&bridge),
                &house(),
                false,
                false,
                &["desk".into()],
                async { panic!("physical output changed before confirmation") },
            )
            .await;
            assert!(switch.is_err());
            bridge.peer.close();
        }
    }

    #[tokio::test]
    async fn failed_physical_change_restores_previous_nodes_and_reconnect_requires_a_new_snapshot()
    {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let requests = calls.clone();
        let (peer, plugin) = pair(Box::new(move |_, method, params| {
            let requests = requests.clone();
            Box::pin(async move {
                match method.as_str() {
                    "audio.outputs" => Ok(devices(true)),
                    "audio.set_virtual" => {
                        requests.lock().unwrap().push(params.clone());
                        Ok(devices(params["node_ids"] == json!(["desk"])))
                    }
                    _ => Err("unexpected".into()),
                }
            })
        }));
        let bridge = Outputs::load(Some(peer)).await.unwrap().unwrap();
        let result = Outputs::switch(Some(&bridge), &house(), true, false, &[], async {
            Err("output disappeared".into())
        })
        .await;
        assert_eq!(result.unwrap_err(), "output disappeared");
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                json!({"local":true,"node_ids":[],"has_physical_peers":false}),
                json!({"local":false,"node_ids":["desk"],"has_physical_peers":false}),
            ]
        );
        plugin.close();
        tokio::time::timeout(std::time::Duration::from_secs(2), bridge.peer.closed())
            .await
            .unwrap();
        let result = Outputs::switch(Some(&bridge), &house(), true, false, &[], async {
            panic!("stale provider must not receive the new selection")
        })
        .await;
        assert!(result.is_err());
    }
}
