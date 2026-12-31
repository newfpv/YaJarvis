//! Voice and model-tool control for the native rear light (Orion).
use super::runtime;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Off,
    On,
    Scene(&'static str),
    OnAt(Option<&'static str>, f64),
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

fn scene_target(t: &str) -> Option<&'static str> {
    match t.trim_matches(['«', '»', '"']) {
        "свеча" | "свечу" | "свечи" => Some("candle"),
        "ночник" | "ночника" | "ночной свет" | "ночной режим" => {
            Some("night")
        }
        "дыхание" | "дыхания" | "дышащая подсветка" | "дышащую подсветку" => {
            Some("breathe")
        }
        "поток" | "поток цветов" | "перелив" | "переливы" => {
            Some("flow")
        }
        "цвета зон"
        | "свои зоны"
        | "статичная подсветка"
        | "статичную подсветку"
        | "постоянная подсветка"
        | "постоянную подсветку" => Some("static"),
        "светомузыка"
        | "светомузыку"
        | "светомузыки"
        | "музыкальная подсветка"
        | "музыкальную подсветку" => Some("music"),
        _ => None,
    }
}

fn rear_target(t: &str) -> bool {
    let Some(t) = t
        .strip_suffix(" колонки")
        .or_else(|| t.strip_suffix(" на колонке"))
    else {
        return false;
    };
    let t = t
        .strip_prefix("весь ")
        .or_else(|| t.strip_prefix("всю "))
        .unwrap_or(t);
    matches!(
        t,
        "подсветка"
            | "подсветку"
            | "подсветки"
            | "бэклайт"
            | "беклайт"
            | "бэк лайт"
            | "бек лайт"
            | "бэк-лайт"
            | "бек-лайт"
            | "амбилайт"
            | "ambilight"
            | "задний свет"
            | "заднего света"
            | "заднюю подсветку"
            | "задняя подсветка"
            | "задней подсветки"
    )
}

fn strip_wake(mut t: &str) -> &str {
    while let Some((word, rest)) = t.split_once(' ')
        && matches!(
            word.trim_end_matches(','),
            "джарвис" | "jarvis" | "алиса" | "gratis" | "эй" | "слушай" | "ну" | "пожалуйста"
        )
    {
        t = rest;
    }
    t
}

/// Parse a complete command explicitly addressed to the speaker's rear light.
pub(crate) fn parse(text: &str) -> Option<Action> {
    // Keep %, decimal separators and signs so malformed numbers cannot become
    // positive levels. Only allow punctuation around the command or its address.
    let norm = text.to_lowercase().replace('ё', "е");
    let norm = norm.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = strip_wake(norm.trim_end_matches(['.', '!', '?', '…']).trim_end());

    let (first, rest) = t.split_once(' ').unwrap_or((t, ""));
    let (on, set, target) = match first {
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
        | "отруби" => {
            return (rear_target(rest) || command_scene(rest).is_some()).then_some(Action::Off);
        }
        "включи" | "включить" | "зажги" | "зажечь" | "запусти" | "запустить" | "вруби" => {
            (true, false, rest)
        }
        "поставь" | "поставить" | "сделай" | "сделать" | "установи" | "переключи" | "смени" => {
            (false, true, rest)
        }
        _ => (false, false, t),
    };
    if let Some((step, name)) = target.split_once(' ')
        && let Some(delta) = brightness_step(step)
        && rear_target(name)
    {
        return Some(Action::Step(delta));
    }
    if let Some((name, step)) = target.rsplit_once(' ')
        && let Some(delta) = brightness_step(step)
        && rear_target(name)
    {
        return Some(Action::Step(delta));
    }
    if let Some((target, level, has_unit)) = level_suffix(target) {
        let (target, has_na) = target
            .strip_suffix(" на")
            .map_or((target, false), |s| (s, true));
        let (target, has_brightness) = target
            .strip_prefix("яркость ")
            .map_or((target, false), |s| (s, true));
        if !(has_na || has_brightness || has_unit) {
            return None;
        }
        if (on || set)
            && !has_brightness
            && let Some(scene) = command_scene(target)
        {
            return Some(Action::OnAt(Some(scene), level));
        }
        return rear_target(target).then_some(if on {
            Action::OnAt(None, level)
        } else {
            Action::Brightness(level)
        });
    }
    if on || set {
        if let Some(scene) = command_scene(target) {
            return Some(Action::Scene(scene));
        }
        if on && rear_target(target) {
            return Some(Action::On);
        }
    }
    None
}

fn command_scene(t: &str) -> Option<&'static str> {
    if let Some(scene) = t.strip_prefix("на колонке режим ") {
        return scene_target(scene);
    }
    let (rear, scene) = t
        .split_once(" в режиме ")
        .or_else(|| t.split_once(" на режим "))?;
    if !rear_target(rear) {
        return None;
    }
    scene_target(scene)
}

fn brightness_step(t: &str) -> Option<f64> {
    match t {
        "ярче" | "поярче" | "светлее" | "посветлее" => Some(0.1),
        "тише" | "потише" | "темнее" | "потускнее" | "слабее" => {
            Some(-0.1)
        }
        _ => None,
    }
}

fn level_suffix(t: &str) -> Option<(&str, f64, bool)> {
    let without_unit = t.strip_suffix('%').map(str::trim_end).or_else(|| {
        let (value, unit) = t.rsplit_once(' ')?;
        matches!(unit, "процент" | "процента" | "процентов").then_some(value)
    });
    let (target, number) = without_unit.unwrap_or(t).rsplit_once(' ')?;
    if !number.as_bytes().first()?.is_ascii_digit()
        || !number.as_bytes().last()?.is_ascii_digit()
        || !number
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b','))
    {
        return None;
    }
    let n: f64 = number.replace(',', ".").parse().ok()?;
    (0.0..=100.0)
        .contains(&n)
        .then_some((target, n / 100.0, without_unit.is_some()))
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
        Action::On => json!({"enabled": true}),
        Action::Scene(scene) => json!({"enabled": true, "scene": scene}),
        Action::OnAt(Some(scene), level) => {
            json!({"enabled": true, "scene": scene, "brightness": level})
        }
        Action::OnAt(None, level) => json!({"enabled": true, "brightness": level}),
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
    let pct = (level * 100.0).round() as i32;
    Ok(match action {
        Action::Off => "Выключил подсветку.".into(),
        Action::On => "Включил подсветку.".into(),
        Action::Scene(scene) => format!("Включил режим «{}».", scene_title(scene)),
        Action::OnAt(Some(scene), _) => {
            format!("Включил режим «{}», яркость {pct}%.", scene_title(scene))
        }
        Action::OnAt(None, _) => format!("Включил подсветку, яркость {pct}%."),
        Action::Brightness(_) | Action::Step(_) => format!("Яркость подсветки {pct}%."),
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
    apply_tool(app, args).unwrap_or_else(|e| e)
}

fn apply_tool(app: &super::Runtime, args: &Value) -> Result<String, String> {
    let mut patch = serde_json::Map::new();
    if let Some(enabled) = args.get("enabled").and_then(Value::as_bool) {
        patch.insert("enabled".into(), json!(enabled));
    }
    if let Some(scene) = args.get("scene").and_then(Value::as_str) {
        let scene = scene.trim();
        if scene == "off" || scene.is_empty() {
            patch.insert("enabled".into(), json!(false));
            if scene == "off" {
                patch.insert("scene".into(), json!(scene));
            }
        } else if SCENES.iter().any(|(id, _)| *id == scene) {
            patch.entry("enabled").or_insert(json!(true));
            patch.insert("scene".into(), json!(scene));
        } else {
            let ids: Vec<&str> = SCENES.iter().map(|(id, _)| *id).chain(["off"]).collect();
            return Err(format!(
                "Неизвестный режим подсветки. Доступны: {}.",
                ids.join(", ")
            ));
        }
    }
    if let Some(level) = args.get("brightness").and_then(Value::as_f64) {
        patch.insert("brightness".into(), json!((level / 100.0).clamp(0., 1.)));
    }
    if patch.is_empty() {
        return Err("Укажите enabled, scene или brightness.".into());
    }
    let response = app
        .update(&Value::Object(patch))
        .map_err(|e| format!("Не получилось изменить подсветку: {e}."))?;
    let values = &response["values"];
    let enabled = values["enabled"].as_bool().unwrap_or(false);
    let scene = values["scene"].as_str().unwrap_or("candle");
    let level = (values["brightness"].as_f64().unwrap_or(0.0) * 100.0).round() as i32;
    Ok(if enabled && scene != "off" {
        format!(
            "Подсветка включена: режим «{}», яркость {level}%.",
            scene_title(scene)
        )
    } else {
        "Подсветка выключена.".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_qualified_and_negated_commands_for_other_handlers() {
        for phrase in [
            "останови поток",
            "включи поток",
            "включи ночник",
            "зажги свечу",
            "включи подсветку",
            "погаси заднюю подсветку",
            "включи амбилайт",
            "включи режим свеча",
            "включи подсветку в режиме свеча на 20 процентов",
            "сделай подсветку ярче",
            "яркость подсветки 50 процентов",
            "включи поток новостей",
            "выключи ночник в детской",
            "включи подсветку в комнате",
            "включи подсветку на телевизоре",
            "поставь яркость подсветки в Home Assistant на 40 процентов",
            "не включай подсветку колонки",
            "включи не подсветку колонки",
            "включи подсветку колонки, нет, не включай",
            "включи подсветку колонки и свет в комнате",
            "включи подсветку колонки в гостиной",
            "включи подсветку колонки пожалуйста",
            "включи на колонке режим свеча потом",
            "включи подсветку колонки на 30 процентов и ночник",
            "сделай подсветку колонки ярче в детской",
            "расскажи про подсветку колонки на 30 процентов",
            "включи подсветку колонки на -30%",
            "включи подсветку колонки на 101%",
            "выключи ночники",
        ] {
            assert_eq!(parse(phrase), None, "{phrase}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn voice_power_scene_and_brightness_are_saved_together() {
        let t = super::super::tests::Temp::new();
        let app = super::super::Runtime::open(&t.0).unwrap();
        app.update(&json!({"enabled":false,"scene":"off"})).unwrap();
        apply(
            &app,
            parse("включи подсветку колонки на 30 процентов").unwrap(),
        )
        .unwrap();
        let saved = super::super::Runtime::open(&t.0).unwrap().snapshot();
        assert!(saved.saved.enabled);
        assert_eq!(saved.saved.scene, "candle");
        assert_eq!(saved.saved.brightness, 0.3);

        app.update(&json!({"enabled":false,"scene":"night"}))
            .unwrap();
        apply(
            &app,
            parse("включи подсветку колонки в режиме свеча на 20 процентов").unwrap(),
        )
        .unwrap();
        let saved = super::super::Runtime::open(&t.0).unwrap().snapshot();
        assert!(saved.saved.enabled);
        assert_eq!(saved.saved.scene, "candle");
        assert_eq!(saved.saved.brightness, 0.2);

        apply(&app, parse("выключи подсветку колонки").unwrap()).unwrap();
        apply(&app, parse("яркость подсветки колонки 12.5%").unwrap()).unwrap();
        let saved = app.snapshot();
        assert!(!saved.saved.enabled);
        assert_eq!(saved.saved.brightness, 0.125);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tool_explicit_off_wins_and_on_uses_shared_fallback() {
        let t = super::super::tests::Temp::new();
        let app = super::super::Runtime::open(&t.0).unwrap();
        apply_tool(
            &app,
            &json!({"enabled":false,"scene":"night","brightness":20}),
        )
        .unwrap();
        let saved = app.snapshot();
        assert!(!saved.saved.enabled);
        assert_eq!(saved.saved.scene, "night");
        assert_eq!(saved.saved.brightness, 0.2);

        apply_tool(&app, &json!({"scene":"night"})).unwrap();
        assert!(app.snapshot().saved.enabled);
        apply_tool(&app, &json!({"enabled":true,"scene":"off"})).unwrap();
        let saved = app.snapshot();
        assert!(!saved.saved.enabled);
        assert_eq!(saved.saved.scene, "off");
        apply_tool(&app, &json!({"enabled":true})).unwrap();
        let saved = app.snapshot();
        assert!(saved.saved.enabled);
        assert_eq!(saved.saved.scene, "candle");
    }

    #[test]
    fn parses_power_and_scenes() {
        assert_eq!(parse("выключи подсветку колонки"), Some(Action::Off));
        assert_eq!(
            parse("Джарвис, погаси заднюю подсветку колонки!"),
            Some(Action::Off)
        );
        assert_eq!(parse("включи подсветку на колонке"), Some(Action::On));
        assert_eq!(parse("включи заднюю подсветку колонки"), Some(Action::On));
        assert_eq!(parse("светомузыка"), None);
        for (phrase, scene) in [
            ("включи на колонке режим свеча", "candle"),
            ("включи на колонке режим ночник", "night"),
            ("включи подсветку колонки в режиме дыхания", "breathe"),
            ("переключи подсветку колонки на режим поток", "flow"),
            ("поставь на колонке режим цвета зон", "static"),
            ("включи подсветку на колонке в режиме светомузыки", "music"),
        ] {
            assert_eq!(parse(phrase), Some(Action::Scene(scene)), "{phrase}");
        }
    }

    #[test]
    fn parses_brightness_and_rejects_unrelated_speech() {
        assert_eq!(
            parse("яркость подсветки колонки 50 процентов"),
            Some(Action::Brightness(0.5))
        );
        assert_eq!(
            parse("включи подсветку колонки на 30 процентов"),
            Some(Action::OnAt(None, 0.3))
        );
        assert_eq!(
            parse("включи подсветку колонки в режиме свеча на 20 процентов"),
            Some(Action::OnAt(Some("candle"), 0.2))
        );
        assert_eq!(
            parse("сделай подсветку колонки ярче"),
            Some(Action::Step(0.1))
        );
        assert_eq!(
            parse("подсветка на колонке потускнее"),
            Some(Action::Step(-0.1))
        );
        assert_eq!(parse("не выключай подсветку"), None);
        assert_eq!(parse("выключи свет в зале"), None);
        assert_eq!(parse("включи лампу"), None);
        assert_eq!(parse("какая сегодня погода"), None);
    }

    #[test]
    fn wake_address_does_not_change_brightness_or_trailing_words() {
        use crate::engine::ambilight_command;

        let wake = "Привет Орион";
        for (text, expected) in [
            (
                "Эй, Привет Орион, включи подсветку колонки на 12,5%",
                Some(Action::OnAt(None, 0.125)),
            ),
            ("Привет Орион, включи подсветку колонки на -30%", None),
            ("Привет Орион, включи подсветку колонки в зале", None),
            ("Не включай подсветку колонки, Привет Орион", None),
        ] {
            assert_eq!(parse(ambilight_command(text, wake)), expected, "{text}");
        }
    }
}
