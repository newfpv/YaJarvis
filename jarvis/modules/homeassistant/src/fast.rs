use super::*;
use jarvis_home_common::parser::{
    CoverAction, HomeIntent, hex_to_rgb, is_cover_word, is_generic_light,
    parse_intent, room_matches, stems, subset_stems,
};

fn entity_room_hits(client: &Client, e: &Entity, room_query: &str) -> bool {
    if room_matches(e.name(), room_query) {
        return true;
    }
    let q_stems = stems(room_query);
    if subset_stems(&q_stems, &stems(e.name())) || subset_stems(&q_stems, &stems(&e.entity_id)) {
        return true;
    }
    if let Some(area) = client.area_name_for(&e.entity_id) {
        if room_matches(&area, room_query) || subset_stems(&q_stems, &stems(&area)) {
            return true;
        }
        for alias in client.area_aliases_for(&e.entity_id) {
            if room_matches(&alias, room_query) || subset_stems(&q_stems, &stems(&alias)) {
                return true;
            }
        }
    }
    for alias in &client.cfg.aliases {
        if alias.entity_id == e.entity_id
            && !alias.area.is_empty()
            && (room_matches(&alias.area, room_query)
                || subset_stems(&q_stems, &stems(&alias.area)))
        {
            return true;
        }
    }
    for r in &client.cfg.rooms {
        if commands::binding_mention(room_query, r) || room_matches(&r.name, room_query) {
            let r_stems = stems(&r.name);
            if subset_stems(&r_stems, &stems(e.name()))
                || r.vacuum == e.entity_id
                || r.entity == e.entity_id
            {
                return true;
            }
        }
    }
    false
}

fn pick_entities<'a>(
    client: &Client,
    entities: &'a [Entity],
    target: &str,
    room: Option<&str>,
    everywhere: bool,
    speaker_room: &str,
    allowed_domains: &[&str],
) -> Vec<&'a Entity> {
    let candidates: Vec<&Entity> = entities
        .iter()
        .filter(|e| allowed_domains.contains(&e.domain()) && e.state != "unavailable")
        .collect();
    let generic_light = is_generic_light(target) || everywhere;
    let generic_cover = is_cover_word(target) && stems(target).len() <= 1;

    let mut filtered: Vec<&Entity> = if generic_light {
        candidates
            .into_iter()
            .filter(|e| {
                e.domain() == "light"
                    || (e.domain() == "switch"
                        && ["свет", "ламп", "люстр", "лент"]
                            .iter()
                            .any(|w| norm(e.name()).contains(w)))
            })
            .collect()
    } else if generic_cover {
        candidates
            .into_iter()
            .filter(|e| e.domain() == "cover" || e.name().to_lowercase().contains("штор"))
            .collect()
    } else {
        let q = stems(target);
        if q.is_empty() {
            vec![]
        } else {
            let mut exact = vec![];
            let mut partial = vec![];
            for e in &candidates {
                // Custom aliases match first
                for alias in &client.cfg.aliases {
                    if alias.entity_id == e.entity_id {
                        let a_stems = stems(&alias.name);
                        if a_stems == q {
                            exact.push(*e);
                        } else if subset_stems(&q, &a_stems) {
                            partial.push(*e);
                        }
                    }
                }
                let ns = stems(e.name());
                if ns == q {
                    exact.push(*e);
                } else if subset_stems(&q, &ns) {
                    partial.push(*e);
                }
            }
            let mut res = if !exact.is_empty() { exact } else { partial };
            let mut seen = std::collections::BTreeSet::new();
            res.retain(|e| seen.insert(e.entity_id.as_str()));
            res
        }
    };

    if let Some(r) = room {
        filtered.retain(|e| entity_room_hits(client, e, r));
        return filtered;
    }
    if !everywhere && !speaker_room.is_empty() && filtered.len() > 1 {
        let in_room: Vec<&Entity> = filtered
            .iter()
            .copied()
            .filter(|e| entity_room_hits(client, e, speaker_room))
            .collect();
        if !in_room.is_empty() {
            return in_room;
        }
    }
    filtered
}

fn pick_with_fallback<'a>(
    client: &Client,
    entities: &'a [Entity],
    target: &str,
    room: Option<&str>,
    speaker_room: &str,
    domain: &'static str,
    generic_target: &str,
) -> Vec<&'a Entity> {
    let domains = [domain];
    let picked = pick_entities(client, entities, target, room, false, speaker_room, &domains);
    if !picked.is_empty() || target != generic_target {
        return picked;
    }
    let fb = pick_domain_fallback(client, entities, domain, room, speaker_room);
    if fb.len() == 1 { fb } else { picked }
}

fn pick_domain_fallback<'a>(
    client: &Client,
    entities: &'a [Entity],
    domain: &str,
    room: Option<&str>,
    speaker_room: &str,
) -> Vec<&'a Entity> {
    let mut cands: Vec<&Entity> = entities
        .iter()
        .filter(|e| e.domain() == domain && e.state != "unavailable")
        .collect();
    if let Some(r) = room {
        cands.retain(|e| entity_room_hits(client, e, r));
        return cands;
    }
    if !speaker_room.is_empty() && cands.len() > 1 {
        let in_room: Vec<&Entity> = cands
            .iter()
            .copied()
            .filter(|e| entity_room_hits(client, e, speaker_room))
            .collect();
        if !in_room.is_empty() {
            return in_room;
        }
    }
    cands
}

fn answer_is_error(res: &str) -> bool {
    res.starts_with("Не ")
        || res.starts_with("Команда не")
        || res.starts_with("Устройство ")
        || res.starts_with("Такое ")
        || res.starts_with("Сценарий ")
}

async fn apply_batch(c: &Client, items: Vec<Value>) -> Value {
    if items.is_empty() {
        return json!({"handled": false, "answer": ""});
    }
    let results = futures_util::future::join_all(items.into_iter().map(|args| c.control(args))).await;
    let mut failed = 0usize;
    let mut last_answer = String::new();
    for res in results {
        if answer_is_error(&res) {
            failed += 1;
        }
        last_answer = res;
    }
    let ok = failed == 0;
    let answer = if ok {
        if last_answer.is_empty() { "Готово.".into() } else { last_answer }
    } else {
        last_answer
    };
    json!({"handled": true, "ok": ok, "silent": ok, "answer": answer})
}

impl Client {
    pub(crate) async fn fast(&self, text: &str, speaker_room: &str) -> Value {
        if !self.cfg.ready() {
            return json!({"handled": false, "answer": ""});
        }
        let Ok(entities) = self.catalog(false).await else {
            return json!({"handled": false, "answer": ""});
        };

        // Проверка прямого совпадения со сценой / скриптом или псевдонимом скрипта (например "Я дома")
        let bare_text = bare(text);
        if let Some(alias) = self.cfg.aliases.iter().find(|a| {
            !norm(&a.name).is_empty()
                && norm(&a.name) == bare_text
                && a.entity_id.split('.').next().is_some_and(|d| matches!(d, "scene" | "script"))
        }) && entities.iter().any(|e| e.entity_id == alias.entity_id)
        {
            let answer = self
                .control(json!({"entity_id": alias.entity_id, "action": "turn_on"}))
                .await;
            let ok = !answer_is_error(&answer);
            return json!({"handled": true, "ok": ok, "silent": ok, "answer": answer});
        }
        if let Some(scene) = entities.iter().find(|e| {
            matches!(e.domain(), "scene" | "script")
                && !norm(e.name()).is_empty()
                && norm(e.name()) == bare_text
        }) {
            let answer = self
                .control(json!({"entity_id": scene.entity_id, "action": "turn_on"}))
                .await;
            let ok = !answer_is_error(&answer);
            return json!({"handled": true, "ok": ok, "silent": ok, "answer": answer});
        }

        let Some(intent) = parse_intent(text) else {
            return json!({"handled": false, "answer": ""});
        };

        match intent {
            HomeIntent::Scene { name } => {
                let q = stems(&name);
                let hits: Vec<&Entity> = entities
                    .iter()
                    .filter(|e| {
                        matches!(e.domain(), "scene" | "script")
                            && (norm(e.name()) == norm(&name) || subset_stems(&q, &stems(e.name())))
                    })
                    .collect();
                if hits.len() != 1 {
                    return json!({"handled": false, "answer": ""});
                }
                let answer = self
                    .control(json!({"entity_id": hits[0].entity_id, "action": "turn_on"}))
                    .await;
                let ok = !answer_is_error(&answer);
                json!({"handled": true, "ok": ok, "silent": ok, "answer": answer})
            }
            HomeIntent::Power { on, target, room, everywhere } => {
                let picked = pick_entities(
                    self,
                    &entities,
                    &target,
                    room.as_deref(),
                    everywhere,
                    speaker_room,
                    &[
                        "light",
                        "switch",
                        "fan",
                        "climate",
                        "input_boolean",
                        "media_player",
                        "humidifier",
                        "water_heater",
                    ],
                );
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let action = if on { "turn_on" } else { "turn_off" };
                let items = picked
                    .into_iter()
                    .map(|e| json!({"entity_id": e.entity_id, "action": action}))
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::Brightness { pct, delta, target, room, everywhere } => {
                let picked = pick_entities(
                    self,
                    &entities,
                    &target,
                    room.as_deref(),
                    everywhere,
                    speaker_room,
                    &["light"],
                );
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let items = picked
                    .into_iter()
                    .map(|e| {
                        let p = pct.unwrap_or_else(|| {
                            let d = delta.unwrap_or(0) as i32;
                            if let Some(cur) = e.attributes["brightness"].as_f64() {
                                ((cur * 100.0 / 255.0).round() as i32 + d).clamp(5, 100) as u8
                            } else if d > 0 {
                                75
                            } else {
                                25
                            }
                        });
                        json!({"entity_id": e.entity_id, "action": "turn_on", "brightness_pct": p})
                    })
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::Color { hex, temp_k, target, room, everywhere } => {
                let picked = pick_entities(
                    self,
                    &entities,
                    &target,
                    room.as_deref(),
                    everywhere,
                    speaker_room,
                    &["light"],
                );
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let items = picked
                    .into_iter()
                    .map(|e| {
                        let mut v = json!({"entity_id": e.entity_id, "action": "turn_on"});
                        if let Some((r, g, b)) = hex.and_then(hex_to_rgb) {
                            v["rgb_color"] = json!([r, g, b]);
                        }
                        if let Some(k) = temp_k {
                            v["color_temp_kelvin"] = json!(k);
                        }
                        v
                    })
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::Cover { action, target, room, everywhere } => {
                let picked = pick_entities(
                    self,
                    &entities,
                    &target,
                    room.as_deref(),
                    everywhere,
                    speaker_room,
                    &["cover"],
                );
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let act = match action {
                    CoverAction::Open => "open_cover",
                    CoverAction::Close => "close_cover",
                    CoverAction::Stop => "stop_cover",
                };
                let items = picked
                    .into_iter()
                    .map(|e| json!({"entity_id": e.entity_id, "action": act}))
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::ClimateTemp { temp_c, target, room } => {
                let picked = pick_entities(
                    self,
                    &entities,
                    &target,
                    room.as_deref(),
                    false,
                    speaker_room,
                    &["climate"],
                );
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let items = picked
                    .into_iter()
                    .map(|e| json!({"entity_id": e.entity_id, "action": "set_temperature", "temperature": temp_c}))
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::ClimateMode { mode, target, room } => {
                let picked = pick_with_fallback(self, &entities, &target, room.as_deref(), speaker_room, "climate", "кондиционер");
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let items = picked
                    .into_iter()
                    .map(|e| json!({"entity_id": e.entity_id, "action": "set_climate", "hvac_mode": mode}))
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::FanSpeed { pct, delta, target, room } => {
                let picked = pick_with_fallback(self, &entities, &target, room.as_deref(), speaker_room, "fan", "вентилятор");
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let items = picked
                    .into_iter()
                    .map(|e| {
                        let p = pct.unwrap_or_else(|| {
                            let d = delta.unwrap_or(0) as i32;
                            if let Some(cur) = e.attributes["percentage"].as_f64() {
                                (cur.round() as i32 + d).clamp(10, 100) as u8
                            } else if d > 0 {
                                75
                            } else {
                                25
                            }
                        });
                        if p == 0 {
                            json!({"entity_id": e.entity_id, "action": "turn_off"})
                        } else {
                            json!({"entity_id": e.entity_id, "action": "turn_on", "percentage": p})
                        }
                    })
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::Lock { lock, target, room } => {
                let picked = pick_with_fallback(self, &entities, &target, room.as_deref(), speaker_room, "lock", "замок");
                if picked.is_empty() {
                    return json!({"handled": false, "answer": ""});
                }
                let action = if lock { "lock" } else { "unlock" };
                let items = picked
                    .into_iter()
                    .map(|e| json!({"entity_id": e.entity_id, "action": action}))
                    .collect();
                apply_batch(self, items).await
            }
            HomeIntent::Vacuum { action: _, room: _ } => {
                let has_vac = entities.iter().any(|e| e.domain() == "vacuum") || !self.cfg.rooms.is_empty();
                if !has_vac || !self.intent(text) {
                    return json!({"handled": false, "answer": ""});
                }
                let answer = self.vacuum_command(text).await;
                let ok = !answer_is_error(&answer);
                json!({"handled": true, "ok": ok, "silent": false, "answer": answer})
            }
            HomeIntent::Status { target, room } => {
                let mut picked = pick_entities(
                    self,
                    &entities,
                    &target,
                    room.as_deref(),
                    false,
                    speaker_room,
                    &[
                        "sensor",
                        "binary_sensor",
                        "climate",
                        "humidifier",
                        "water_heater",
                        "light",
                        "switch",
                        "cover",
                        "fan",
                        "vacuum",
                        "lock",
                        "weather",
                        "timer",
                        "media_player",
                    ],
                );
                if picked.len() > 1 {
                    // Prefer sensors when asking for temperature/humidity, or exact alias match
                    let q_norm = norm(&target);
                    let aliased: Vec<&Entity> = picked
                        .iter()
                        .copied()
                        .filter(|e| self.cfg.aliases.iter().any(|a| a.entity_id == e.entity_id && norm(&a.name) == q_norm))
                        .collect();
                    if aliased.len() == 1 {
                        picked = aliased;
                    } else if ["температур", "влажност", "мощност", "датчик"].iter().any(|k| target.contains(k)) {
                        let sensors: Vec<&Entity> = picked
                            .iter()
                            .copied()
                            .filter(|e| e.domain() == "sensor")
                            .collect();
                        if sensors.len() == 1 {
                            picked = sensors;
                        }
                    }
                }
                if picked.len() != 1 {
                    return json!({"handled": false, "answer": ""});
                }
                let answer = self
                    .control(json!({"entity_id": picked[0].entity_id, "action": "status"}))
                    .await;
                let ok = !answer_is_error(&answer);
                json!({"handled": true, "ok": ok, "silent": false, "answer": answer})
            }
        }
    }
}
