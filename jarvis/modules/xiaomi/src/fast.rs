use super::{Auth, Xiaomi, devices::Device};
use jarvis_home_common::{
    normal,
    parser::{
        CoverAction, HomeIntent, VacuumAction, hex_to_rgb, is_cover_word, is_generic_light,
        parse_intent, room_matches, stems, subset_stems,
    },
};
use serde_json::{Value, json};

fn is_light(d: &Device) -> bool {
    d.kind.contains("light")
        || d.props.iter().any(|p| p.name.starts_with("light."))
        || ["свет", "ламп", "люстр", "лент"]
            .iter()
            .any(|w| normal(&d.name).contains(w))
}

fn is_cover(d: &Device) -> bool {
    d.kind.contains("curtain")
        || d.props.iter().any(|p| p.name.starts_with("curtain."))
}

fn is_vacuum(d: &Device) -> bool {
    d.kind.contains("vacuum")
        || d.actions.iter().any(|a| a.name.starts_with("vacuum."))
}

fn find_prop<'a>(d: &'a Device, exact: &[&str], suffix: &str) -> Option<&'a str> {
    for name in exact {
        if d.props.iter().any(|p| p.name == *name && p.access.contains('w')) {
            return Some(d.props.iter().find(|p| p.name == *name).unwrap().name.as_str());
        }
    }
    d.props
        .iter()
        .find(|p| p.access.contains('w') && p.name.ends_with(suffix))
        .map(|p| p.name.as_str())
}

fn prop_range(d: &Device, prop_name: &str, def_min: f64, def_max: f64) -> (f64, f64) {
    let Some(p) = d.props.iter().find(|p| p.name == prop_name) else {
        return (def_min, def_max);
    };
    let min = p.range.first().and_then(Value::as_f64).unwrap_or(def_min);
    let max = p.range.get(1).and_then(Value::as_f64).unwrap_or(def_max);
    if max > min { (min, max) } else { (def_min, def_max) }
}

fn pick_devices<'a>(
    devices: &'a [Device],
    target: &str,
    room: Option<&str>,
    everywhere: bool,
    speaker_room: &str,
    pred: impl Fn(&Device) -> bool,
) -> Vec<&'a Device> {
    let named_room = room.map(|r| devices.iter().map(|d| &d.room).find(|dr| room_matches(dr, r)));
    if room.is_some() && named_room.as_ref().is_none_or(|x| x.is_none()) {
        return vec![];
    }
    let resolved_room = named_room.flatten().map(String::as_str);
    let active_room = resolved_room.unwrap_or(speaker_room);
    let in_room = |d: &Device| {
        everywhere
            || active_room.is_empty()
            || room_matches(&d.room, active_room)
            || normal(&d.room) == normal(active_room)
    };
    let generic_light = is_generic_light(target) || everywhere;
    let generic_cover = is_cover_word(target) && stems(target).len() <= 1;
    let query = stems(target);

    let mut picked: Vec<&Device> = devices
        .iter()
        .filter(|d| {
            if !pred(d) {
                return false;
            }
            if resolved_room.is_some() && !everywhere && !in_room(d) {
                return false;
            }
            if generic_light {
                return is_light(d) && in_room(d);
            }
            if generic_cover {
                return is_cover(d) && in_room(d);
            }
            if query.is_empty() {
                return in_room(d);
            }
            subset_stems(&query, &stems(&d.name))
        })
        .collect();
    if !generic_light && !generic_cover && picked.len() > 1 && picked.iter().any(|d| in_room(d)) {
        picked.retain(|d| in_room(d));
    }
    picked
}

pub fn plan(
    text: &str,
    devices: &[Device],
    speaker_room: &str,
) -> Option<Vec<(String, Vec<(&'static str, String, Value)>)>> {
    // Returns list of (did, [(kind: "set"|"do"|"get", prop_or_action_name, value)])
    let intent = parse_intent(text)?;
    let mut plan_items: Vec<(String, Vec<(&'static str, String, Value)>)> = vec![];
    match intent {
        HomeIntent::Power { on, target, room, everywhere } => {
            let picked = pick_devices(devices, &target, room.as_deref(), everywhere, speaker_room, |d| {
                find_prop(d, &["light.on", "switch.on", "outlet.on", "fan.on", "air-conditioner.on", "heater.on", "humidifier.on"], ".on").is_some()
            });
            for d in picked {
                if let Some(p) = find_prop(d, &["light.on", "switch.on", "outlet.on", "fan.on", "air-conditioner.on", "heater.on", "humidifier.on"], ".on") {
                    plan_items.push((d.did.clone(), vec![("set", p.to_string(), json!(on))]));
                }
            }
        }
        HomeIntent::Brightness { pct, delta, target, room, everywhere } => {
            let picked = pick_devices(devices, &target, room.as_deref(), everywhere, speaker_room, |d| {
                is_light(d) && find_prop(d, &["light.brightness"], ".brightness").is_some()
            });
            let p = pct.unwrap_or_else(|| if delta.unwrap_or(0) >= 0 { 75 } else { 25 }).clamp(1, 100);
            for d in picked {
                if let Some(bp) = find_prop(d, &["light.brightness"], ".brightness") {
                    let (min, max) = prop_range(d, bp, 1.0, 100.0);
                    let scaled = if (min - 0.0).abs() < f64::EPSILON && (max - 100.0).abs() < f64::EPSILON
                        || (min - 1.0).abs() < f64::EPSILON && (max - 100.0).abs() < f64::EPSILON
                    {
                        i64::from(p)
                    } else {
                        (min + (max - min) * f64::from(p) / 100.0).round() as i64
                    };
                    let mut ops = vec![];
                    if let Some(on_p) = find_prop(d, &["light.on"], ".on") {
                        ops.push(("set", on_p.to_string(), json!(true)));
                    }
                    ops.push(("set", bp.to_string(), json!(scaled.clamp(min as i64, max as i64))));
                    plan_items.push((d.did.clone(), ops));
                }
            }
        }
        HomeIntent::Color { hex, temp_k, target, room, everywhere } => {
            let picked = pick_devices(devices, &target, room.as_deref(), everywhere, speaker_room, is_light);
            for d in picked {
                let mut ops = vec![];
                if let Some((r, g, b)) = hex.and_then(hex_to_rgb) {
                    if let Some(cp) = find_prop(d, &["light.color"], ".color") {
                        let rgb_int = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                        ops.push(("set", cp.to_string(), json!(rgb_int)));
                    }
                } else if let Some(k) = temp_k {
                    if let Some(tp) = find_prop(d, &["light.color-temperature"], ".color-temperature") {
                        let (min, max) = prop_range(d, tp, 2700.0, 6500.0);
                        ops.push(("set", tp.to_string(), json!((f64::from(k).clamp(min, max)) as i64)));
                    }
                }
                if !ops.is_empty() {
                    if let Some(on_p) = find_prop(d, &["light.on"], ".on") {
                        ops.insert(0, ("set", on_p.to_string(), json!(true)));
                    }
                    plan_items.push((d.did.clone(), ops));
                }
            }
        }
        HomeIntent::Cover { action, target, room, everywhere } => {
            let picked = pick_devices(devices, &target, room.as_deref(), everywhere, speaker_room, is_cover);
            let keyword = match action {
                CoverAction::Open => "open",
                CoverAction::Close => "close",
                CoverAction::Stop => "pause",
            };
            for d in picked {
                if let Some(mp) = d.props.iter().find(|p| p.access.contains('w') && p.name.ends_with(".motor-control")) {
                    if let Some(code_val) = mp.values.iter().find_map(|entry| {
                        let (v, desc) = entry.split_once('=')?;
                        desc.to_lowercase().contains(keyword).then(|| v.parse::<i64>().unwrap_or(0))
                    }) {
                        plan_items.push((d.did.clone(), vec![("set", mp.name.clone(), json!(code_val))]));
                    }
                }
            }
        }
        HomeIntent::ClimateTemp { temp_c, target, room } => {
            let picked = pick_devices(devices, &target, room.as_deref(), false, speaker_room, |d| {
                find_prop(d, &["air-conditioner.target-temperature", "heater.target-temperature", "thermostat.target-temperature"], ".target-temperature").is_some()
            });
            for d in picked {
                if let Some(tp) = find_prop(d, &["air-conditioner.target-temperature", "heater.target-temperature", "thermostat.target-temperature"], ".target-temperature") {
                    let (min, max) = prop_range(d, tp, 16.0, 32.0);
                    let mut ops = vec![];
                    if let Some(on_p) = find_prop(d, &["air-conditioner.on", "heater.on"], ".on") {
                        ops.push(("set", on_p.to_string(), json!(true)));
                    }
                    ops.push(("set", tp.to_string(), json!(f64::from(temp_c).clamp(min, max) as i64)));
                    plan_items.push((d.did.clone(), ops));
                }
            }
        }
        HomeIntent::Vacuum { action, room: _ } => {
            let vacuums: Vec<&Device> = devices.iter().filter(|d| is_vacuum(d)).collect();
            if vacuums.len() != 1 {
                return None;
            }
            let d = vacuums[0];
            match action {
                VacuumAction::Start => {
                    if let Some(a) = d.actions.iter().find(|a| a.name.contains("start-sweep")) {
                        plan_items.push((d.did.clone(), vec![("do", a.name.clone(), json!([]))]));
                    }
                }
                VacuumAction::Stop => {
                    if let Some(a) = d.actions.iter().find(|a| a.name.contains("stop-sweep")) {
                        plan_items.push((d.did.clone(), vec![("do", a.name.clone(), json!([]))]));
                    }
                }
                VacuumAction::Pause => {
                    if let Some(a) = d.actions.iter().find(|a| a.name.contains("pause")) {
                        plan_items.push((d.did.clone(), vec![("do", a.name.clone(), json!([]))]));
                    }
                }
                VacuumAction::ReturnToBase => {
                    if let Some(a) = d.actions.iter().find(|a| a.name.contains("start-charge")) {
                        plan_items.push((d.did.clone(), vec![("do", a.name.clone(), json!([]))]));
                    }
                }
                VacuumAction::Status => {
                    plan_items.push((d.did.clone(), vec![("get", String::new(), Value::Null)]));
                }
                VacuumAction::CleanRoom => return None, // Покомнатная уборка требует id комнаты из get vacuum.room-information
            }
        }
        HomeIntent::Status { target, room } => {
            let picked = pick_devices(devices, &target, room.as_deref(), false, speaker_room, |d| {
                d.props.iter().any(|p| p.access.contains('r'))
            });
            if picked.len() == 1 {
                plan_items.push((picked[0].did.clone(), vec![("get", String::new(), Value::Null)]));
            }
        }
        HomeIntent::Scene { .. }
        | HomeIntent::ClimateMode { .. }
        | HomeIntent::FanSpeed { .. }
        | HomeIntent::Lock { .. } => return None,
    }
    (!plan_items.is_empty()).then_some(plan_items)
}

impl Xiaomi {
    pub(crate) async fn fast(
        &self,
        auth: &Auth,
        devices: &[Device],
        text: &str,
        speaker_room: &str,
    ) -> (bool, bool, bool, String) {
        if !auth.signed_in() {
            return (false, false, false, String::new());
        }
        let Some(items) = plan(text, devices, speaker_room) else {
            return (false, false, false, String::new());
        };
        let mut failed = 0usize;
        let mut last_msg = String::new();
        let total = items.len();
        for (did, ops) in items {
            for (kind, name, value) in ops {
                let args = match kind {
                    "set" => json!({"action": "set", "did": did, "name": name, "value": value}),
                    "do" => json!({"action": "do", "did": did, "name": name, "params": value}),
                    _ => json!({"action": "get", "did": did}),
                };
                match self.control(auth, devices, &args).await {
                    Ok(msg) => last_msg = msg,
                    Err(_) => failed += 1,
                }
            }
        }
        let ok = failed == 0;
        let silent = ok && !last_msg.starts_with('«');
        let answer = if ok {
            if last_msg.starts_with('«') { last_msg } else { "Готово.".into() }
        } else if failed >= total {
            "Xiaomi не выполнил команду.".into()
        } else {
            "Часть устройств Xiaomi не ответила.".into()
        };
        (true, ok, silent, answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{Action, Property};

    fn sample_devices() -> Vec<Device> {
        vec![
            Device {
                did: "d1".into(),
                name: "Потолочный свет".into(),
                room: "Зал".into(),
                kind: "light".into(),
                online: true,
                props: vec![
                    Property { name: "light.on".into(), siid: 2, piid: 1, access: "rw".into(), ..Default::default() },
                    Property { name: "light.brightness".into(), siid: 2, piid: 2, access: "rw".into(), range: vec![json!(1), json!(100)], ..Default::default() },
                    Property { name: "light.color".into(), siid: 2, piid: 3, access: "rw".into(), ..Default::default() },
                ],
                ..Default::default()
            },
            Device {
                did: "d2".into(),
                name: "Шторы".into(),
                room: "Спальня".into(),
                kind: "curtain".into(),
                online: true,
                props: vec![
                    Property { name: "curtain.motor-control".into(), siid: 2, piid: 2, access: "w".into(), values: vec!["0=Pause".into(), "1=Open".into(), "2=Close".into()], ..Default::default() },
                ],
                ..Default::default()
            },
            Device {
                did: "d3".into(),
                name: "Пылесос".into(),
                room: "Коридор".into(),
                kind: "vacuum".into(),
                online: true,
                actions: vec![
                    Action { name: "vacuum.start-sweep".into(), siid: 2, aiid: 1, ..Default::default() },
                    Action { name: "battery.start-charge".into(), siid: 3, aiid: 1, ..Default::default() },
                ],
                ..Default::default()
            },
        ]
    }

    #[test]
    fn xiaomi_fast_plans_power_brightness_color_curtains_and_vacuum() {
        let ds = sample_devices();
        let p = plan("выключи свет в зале", &ds, "Зал").unwrap();
        assert_eq!(p[0].0, "d1");
        assert_eq!(p[0].1[0].1, "light.on");
        assert_eq!(p[0].1[0].2, json!(false));

        let b = plan("поставь яркость света в зале 40%", &ds, "Зал").unwrap();
        assert_eq!(b[0].1[1].2, json!(40));

        let c = plan("сделай свет красным", &ds, "Зал").unwrap();
        assert_eq!(c[0].1[1].2, json!(0xFF0000));

        let cov = plan("открой шторы в спальне", &ds, "Зал").unwrap();
        assert_eq!(cov[0].0, "d2");
        assert_eq!(cov[0].1[0].2, json!(1));

        let vac = plan("отправь пылесос на базу", &ds, "Зал").unwrap();
        assert_eq!(vac[0].0, "d3");
        assert_eq!(vac[0].1[0].1, "battery.start-charge");

        assert!(plan("включи свет в подвале", &ds, "Зал").is_none());
    }
}
