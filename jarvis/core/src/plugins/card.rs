//! Interactive setup steps. Only the authenticated panel invokes these actions.
use super::{Host, Runtime, valid_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CardAction {
    pub id: String,
    pub label: String,
}

pub(super) fn validate(actions: &[CardAction]) -> Result<(), String> {
    if actions.len() > 16 {
        return Err(format!("actions: не больше 16 кнопок, а их {}", actions.len()));
    }
    // Автору плагина нужно знать, какая кнопка и что с ней не так (#461).
    for (i, a) in actions.iter().enumerate() {
        let what = if !valid_id(&a.id) {
            "id — латиница в нижнем регистре, цифры и дефис, 2–32 символа"
        } else if !label(&a.label) {
            "label — непустая подпись до 120 символов"
        } else if actions[..i].iter().any(|other| other.id == a.id) {
            "такой id уже есть у другой кнопки"
        } else {
            continue;
        };
        return Err(format!("actions[{i}] «{}»: {what}", a.id));
    }
    Ok(())
}

fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 120
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    #[serde(default)]
    step: String,
    #[serde(default)]
    value: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind { Text, Password, Select }

#[derive(Deserialize, Serialize)]
struct Choice { value: String, label: String }

#[derive(Deserialize, Serialize)]
struct Prompt {
    step: String,
    label: String,
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    options: Vec<Choice>,
}

#[derive(Deserialize, Serialize)]
struct Reply {
    #[serde(default)]
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visible: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt: Option<Prompt>,
}

fn checked_reply(value: Value) -> Result<Value, String> {
    let bad = || "Некорректный ответ действия плагина".to_owned();
    let reply: Reply = serde_json::from_value(value).map_err(|_| bad())?;
    if reply.message.chars().count() > 500 || (reply.prompt.is_none() && reply.message.trim().is_empty()) {
        return Err(bad());
    }
    if let Some(ids) = &reply.visible
        && (ids.len() > 16 || ids.iter().any(|id| !valid_id(id)))
    {
        return Err(bad());
    }
    if let Some(p) = &reply.prompt {
        if !valid_id(&p.step) || !label(&p.label) || p.options.len() > 100
            || match p.kind { Kind::Select => p.options.is_empty(), _ => !p.options.is_empty() }
            || p.options.iter().enumerate().any(|(i, o)| {
                o.value.is_empty() || o.value.len() > 512 || !label(&o.label)
                    || p.options[..i].iter().any(|prev| prev.value == o.value)
            })
        {
            return Err(bad());
        }
    }
    Ok(json!(reply))
}

impl Host {
    pub async fn card_action(&self, id: &str, action: &str, input: Submission) -> Result<Value, String> {
        if (!input.step.is_empty() && !valid_id(&input.step)) || input.value.len() > 1024
            || (input.step.is_empty() && !input.value.is_empty()) {
            return Err("Некорректные данные шага".into());
        }
        let (runtime, state) = {
            let g = self.inner.lock().unwrap();
            let plugin = g.plugins.get(id).ok_or("Плагин не установлен")?;
            let state = action == "panel-state" && plugin.manifest.kind == "rust" && plugin.manifest.provides("panel_state");
            if !state && !plugin.manifest.actions.iter().any(|a| a.id == action) {
                return Err("Действие не объявлено плагином".into());
            }
            if !g.state.get(id).is_some_and(|s| s.enabled) {
                return Err("Плагин выключен".into());
            }
            (plugin.rt.clone().ok_or("Плагин не запущен")?, state)
        };
        let request = json!({"action":action,"step":input.step,"value":input.value});
        let result = match runtime {
            Runtime::Process(p) if state => p.request("panel.state", json!({}), Duration::from_secs(2)).await,
            Runtime::Process(p) => p.request("panel.action", request, Duration::from_secs(21)).await,
            #[cfg(feature = "lua")]
            Runtime::Lua(p) => p.panel_action(request).await,
            _ => return Err("Этот тип плагина не поддерживает действия карточки".into()),
        };
        // Runtime errors may contain the submitted value (e.g. a pairing PIN).
        checked_reply(result.map_err(|_| "Плагин не выполнил действие")?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_device_choices_and_password_step() {
        let prompt = |kind, options| json!({"prompt":{"type":kind,"step":"device","label":"Приставка","options":options}});
        let choices = json!([{"label":"Гостиная","value":"one"}]);
        assert!(checked_reply(prompt("select", choices.clone())).is_ok());
        assert!(checked_reply(prompt("select", json!([]))).is_err());
        assert!(checked_reply(prompt("password", choices)).is_err());
        assert!(checked_reply(json!({"prompt":{"step":"pin","type":"password","label":"PIN"}})).is_ok());
        assert!(checked_reply(prompt("html", json!([]))).is_err());
        assert!(checked_reply(json!({"message":"OK", "visible":["../reset"]})).is_err());
        assert_eq!(checked_reply(json!({"message":"OK", "visible":["check"]})).unwrap()["visible"], json!(["check"]));
    }

    #[test]
    fn action_errors_name_the_button_and_the_problem() {
        let a = |id: &str, label: &str| CardAction { id: id.into(), label: label.into() };
        assert!(validate(&[a("login", "Войти"), a("reset", "Сбросить")]).is_ok());
        assert_eq!(validate(&[a("login", "Войти"), a("Log In", "Войти")]).unwrap_err(),
            "actions[1] «Log In»: id — латиница в нижнем регистре, цифры и дефис, 2–32 символа");
        assert!(validate(&[a("login", " ")]).unwrap_err().starts_with("actions[0] «login»: label"));
        assert!(validate(&[a("login", "Войти"), a("login", "Ещё раз")]).unwrap_err().contains("уже есть"));
        assert!(validate(&vec![a("login", "Войти"); 17]).unwrap_err().contains("16"));
    }
}
