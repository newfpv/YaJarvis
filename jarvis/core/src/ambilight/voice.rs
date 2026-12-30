//! Voice and model-tool control for the native rear light (Orion).
use super::runtime;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Off,
    On,
    Scene(&'static str),
    Brightness(f64),
    Step(f64),
}

const SCENES: [(&str, &str); 6] = [
    ("candle", "Свеча"),
    ("night", "Ночник"),
    ("breathe", "Дыхание"),
    ("flow", "Поток"),
    ("static", "Цвета зон"),
    ("music", "Светомузыка"),
];

fn scene_title(scene: &str) -> &'static str {
    SCENES
        .iter()
        .find(|(id, _)| *id == scene)
        .map_or("Подсветка", |(_, name)| name)
}

fn scene_from_text(t: &str) -> Option<&'static str> {
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&["свеч"]) {
        Some("candle")
    } else if has(&["ночник", "ночной свет", "ночной режим"]) {
        Some("night")
    } else if has(&["дыхание", "дышащ"]) {
        Some("breathe")
    } else if has(&["поток", "перелив"]) {
        Some("flow")
    } else if has(&["цвета зон", "свои зоны", "статичн", "постоянн"])
    {
        Some("static")
    } else if has(&["светомузык", "музыкальн"]) {
        Some("music")
    } else {
        None
    }
}

fn mentions_rear(t: &str) -> bool {
    [
        "подсветк",
        "бэклайт",
        "беклайт",
        "бэк лайт",
        "бек лайт",
        "амбилайт",
        "ambilight",
        "задний свет",
        "заднюю подсветку",
        "задняя подсветка",
        "светомузык",
        "свеч",
        "ночник",
        "ночной свет",
        "дыхание",
        "поток",
        "цвета зон",
        "свои зоны",
    ]
    .iter()
    .any(|w| t.contains(w))
}

fn strip_wake(mut t: &str) -> &str {
    loop {
        let before = t;
        t = t.trim();
        for wake in [
            "джарвис",
            "jarvis",
            "алиса",
            "gratis",
            "эй",
            "слушай",
            "ну",
            "пожалуйста",
        ] {
            if let Some(rest) = t.strip_prefix(wake)
                && (rest.is_empty() || rest.starts_with(' '))
            {
                t = rest;
            }
        }
        if t == before {
            return t;
        }
    }
}

/// Parse a Russian phrase about the rear light into a concrete action.
pub(crate) fn parse(text: &str) -> Option<Action> {
    let norm = crate::fastcmd::norm_text(text);
    let t = strip_wake(norm.trim_end_matches(" пожалуйста"));
    if t.is_empty() || t.starts_with("не ") || !mentions_rear(t) {
        return None;
    }
    let first = t.split_whitespace().next().unwrap_or("");
    let off = matches!(
        first,
        "выключи"
            | "выключить"
            | "отключи"
            | "отключить"
            | "погаси"
            | "погасить"
            | "убери"
            | "убрать"
            | "останови"
            | "остановить"
            | "отруби"
    );
    let on = matches!(
        first,
        "включи" | "включить" | "зажги" | "зажечь" | "запусти" | "запустить" | "вруби"
    );
    let set = matches!(
        first,
        "поставь"
            | "поставить"
            | "сделай"
            | "сделать"
            | "установи"
            | "переключи"
            | "смени"
            | "режим"
    );
    let brighter = ["ярче", "поярче", "светлее", "посветлее"]
        .iter()
        .any(|w| t.contains(w));
    let dimmer = ["тише", "потише", "темнее", "потускнее", "слабее"]
        .iter()
        .any(|w| t.contains(w));
    if off {
        return Some(Action::Off);
    }
    if brighter {
        return Some(Action::Step(0.1));
    }
    if dimmer {
        return Some(Action::Step(-0.1));
    }
    if on || set {
        if let Some(scene) = scene_from_text(t) {
            return Some(Action::Scene(scene));
        }
        if let Some(level) = percent(t) {
            return Some(Action::Brightness(level));
        }
        if on {
            return Some(Action::On);
        }
    }
    if let Some(level) = percent(t) {
        return Some(Action::Brightness(level));
    }
    None
}

/// First 0..100 number in the phrase (with optional `%` or «процентов»).
fn percent(t: &str) -> Option<f64> {
    if !t.contains("яркост") && !t.contains("процент") && !t.contains('%') && !t.contains(" на ")
    {
        return None;
    }
    let tokens: Vec<&str> = t.split_whitespace().collect();
    for (i, token) in tokens.iter().enumerate() {
        let clean = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
        let Ok(n) = clean.parse::<f64>() else {
            continue;
        };
        if !(0.0..=100.0).contains(&n) {
            continue;
        }
        let near = tokens[i + 1..]
            .iter()
            .any(|w| w.starts_with("процент") || w.starts_with('%'))
            || token.contains('%')
            || tokens[..i].iter().any(|w| w.starts_with("яркост"))
            || tokens[..i].contains(&"на");
        if near {
            return Some(n / 100.0);
        }
    }
    None
}

pub(crate) fn available() -> bool {
    runtime().is_some()
}

/// True when the phrase is a rear-light command and this station has the light.
pub(crate) fn wanted(text: &str) -> bool {
    available() && parse(text).is_some()
}

fn apply(app: &super::Runtime, action: Action) -> Result<String, String> {
    let patch = match action {
        Action::Off => json!({"enabled": false}),
        Action::On => {
            let values = app.values();
            let scene = values["values"]["scene"].as_str().unwrap_or("candle");
            if scene == "off" {
                json!({"enabled": true, "scene": "candle"})
            } else {
                json!({"enabled": true})
            }
        }
        Action::Scene(scene) => json!({"enabled": true, "scene": scene}),
        Action::Brightness(level) => json!({"brightness": level.clamp(0., 1.)}),
        Action::Step(delta) => {
            let cur = app.values()["values"]["brightness"]
                .as_f64()
                .unwrap_or(0.25);
            json!({"brightness": (cur + delta).clamp(0., 1.)})
        }
    };
    let response = app.update(&patch)?;
    let level = response["values"]["brightness"].as_f64().unwrap_or(0.0);
    Ok(match action {
        Action::Off => "Выключил подсветку.".into(),
        Action::On => "Включил подсветку.".into(),
        Action::Scene(scene) => format!("Включил режим «{}».", scene_title(scene)),
        Action::Brightness(_) | Action::Step(_) => {
            format!("Яркость подсветки {}%.", (level * 100.0).round() as i32)
        }
    })
}

/// Reply for a voice phrase, or None if this is not a rear-light command.
pub(crate) fn voice(text: &str) -> Option<String> {
    let action = parse(text)?;
    let app = runtime()?;
    match apply(app, action) {
        Ok(reply) => Some(reply),
        Err(e) => Some(format!("Не получилось изменить подсветку: {e}.")),
    }
}

/// Model tool `set_ambilight`: enabled, scene and/or brightness 0..100.
pub(crate) fn tool(args: &Value) -> String {
    let Some(app) = runtime() else {
        return "Задняя подсветка недоступна на этой колонке.".into();
    };
    let mut patch = serde_json::Map::new();
    if let Some(enabled) = args.get("enabled").and_then(Value::as_bool) {
        patch.insert("enabled".into(), json!(enabled));
    }
    if let Some(scene) = args.get("scene").and_then(Value::as_str) {
        let scene = scene.trim();
        if scene.is_empty() || scene == "off" {
            patch.insert("enabled".into(), json!(false));
        } else if SCENES.iter().any(|(id, _)| *id == scene) {
            patch.insert("enabled".into(), json!(true));
            patch.insert("scene".into(), json!(scene));
        } else {
            let ids: Vec<&str> = SCENES.iter().map(|(id, _)| *id).chain(["off"]).collect();
            return format!("Неизвестный режим подсветки. Доступны: {}.", ids.join(", "));
        }
    }
    if let Some(level) = args.get("brightness").and_then(Value::as_f64) {
        patch.insert("brightness".into(), json!((level / 100.0).clamp(0., 1.)));
    }
    if patch.is_empty() {
        return "Укажите enabled, scene или brightness.".into();
    }
    let saved = app.values();
    if patch.get("enabled") == Some(&json!(true))
        && !patch.contains_key("scene")
        && saved["values"]["scene"].as_str() == Some("off")
    {
        patch.insert("scene".into(), json!("candle"));
    }
    match app.update(&Value::Object(patch)) {
        Ok(response) => {
            let values = &response["values"];
            let enabled = values["enabled"].as_bool().unwrap_or(false);
            let scene = values["scene"].as_str().unwrap_or("candle");
            let level = (values["brightness"].as_f64().unwrap_or(0.0) * 100.0).round() as i32;
            if enabled {
                format!(
                    "Подсветка включена: режим «{}», яркость {level}%.",
                    scene_title(scene)
                )
            } else {
                "Подсветка выключена.".into()
            }
        }
        Err(e) => format!("Не получилось изменить подсветку: {e}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_power_and_scenes() {
        assert_eq!(parse("Джарвис, выключи подсветку"), Some(Action::Off));
        assert_eq!(parse("выключи весь бэклайт"), Some(Action::Off));
        assert_eq!(
            parse("погаси заднюю подсветку, пожалуйста"),
            Some(Action::Off)
        );
        assert_eq!(parse("включи подсветку"), Some(Action::On));
        assert_eq!(parse("зажги свечу"), Some(Action::Scene("candle")));
        assert_eq!(parse("включи режим свеча"), Some(Action::Scene("candle")));
        assert_eq!(parse("включи ночник"), Some(Action::Scene("night")));
        assert_eq!(
            parse("включи дыхание подсветки"),
            Some(Action::Scene("breathe"))
        );
        assert_eq!(parse("светомузыка"), None);
        assert_eq!(parse("включи светомузыку"), Some(Action::Scene("music")));
        assert_eq!(parse("включи поток"), Some(Action::Scene("flow")));
        assert_eq!(parse("поставь цвета зон"), Some(Action::Scene("static")));
    }

    #[test]
    fn parses_brightness_and_rejects_unrelated_speech() {
        assert_eq!(
            parse("яркость подсветки 50 процентов"),
            Some(Action::Brightness(0.5))
        );
        assert_eq!(parse("подсветку на 30%"), Some(Action::Brightness(0.3)));
        assert_eq!(parse("сделай подсветку ярче"), Some(Action::Step(0.1)));
        assert_eq!(parse("подсветка потише"), Some(Action::Step(-0.1)));
        assert_eq!(parse("не выключай подсветку"), None);
        assert_eq!(parse("выключи свет в зале"), None);
        assert_eq!(parse("включи лампу"), None);
        assert_eq!(parse("какая сегодня погода"), None);
    }
}
