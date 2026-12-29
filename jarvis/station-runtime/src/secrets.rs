//! Чистые операции над секретами в JSON: общие для ядра и установщика.

use serde_json::Value;

/// Ключ (или объект/массив целиком) содержит секреты.
pub fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "chatgpt" | "chatgpt_accounts" | "vpn_subscriptions" | "vless" | "ssecurity" | "passtoken"
    ) {
        return true;
    }
    if lower == "auth" || lower == "oauth" || lower == "authorization" {
        return true;
    }
    // camelCase: passToken → pass, token; apiKey → api, key.
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in key.chars() {
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        } else if ch.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
            cur.push(ch.to_ascii_lowercase());
            prev_lower = false;
        } else {
            cur.push(ch.to_ascii_lowercase());
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "key"
                | "keys"
                | "token"
                | "tokens"
                | "secret"
                | "secrets"
                | "password"
                | "passwd"
                | "pass"
                | "pwd"
                | "auth"
                | "authorization"
                | "credential"
                | "credentials"
                | "cookie"
                | "cookies"
                | "apikey"
                | "apitoken"
                | "accesstoken"
                | "refreshtoken"
                | "idtoken"
                | "clientsecret"
                | "privatekey"
                | "sessionkey"
        )
    })
}

/// Разделы, где слово «key» значит «имя», а не ключ доступа: своё меню панели.
pub fn is_public_section(key: &str) -> bool {
    key == "menu"
}

/// Файл данных плагина с секретами внутри (cookies, базы входа, конфиги VPN). В копию без ключей он не идёт,
/// а обученные слова, картинки и прочие данные идут.
pub fn is_secret_payload(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
    matches!(ext, "txt" | "conf" | "cfg" | "ini" | "env" | "pem" | "key" | "crt" | "p12" | "db" | "sqlite" | "sqlite3" | "session")
        || is_secret_key(stem)
        || ["account", "session", "login"].iter().any(|word| stem.contains(word))
}

fn redact_node(value: &mut Value, inside: bool) {
    match value {
        Value::String(s) if inside => s.clear(),
        Value::Array(items) => items.iter_mut().for_each(|item| redact_node(item, inside)),
        Value::Object(map) => {
            for (key, child) in map.iter_mut().filter(|(key, _)| !is_public_section(key)) {
                redact_node(child, inside || is_secret_key(key));
            }
        }
        _ => {}
    }
}

/// Убрать все секреты из JSON перед записью в резервную копию.
pub fn redact_json(value: &mut Value) {
    redact_node(value, false);
}

fn preserve_node(local: &Value, incoming: &mut Value) {
    match incoming {
        Value::Object(map) => {
            let local_map = local.as_object();
            for (key, child) in map.iter_mut().filter(|(key, _)| !is_public_section(key)) {
                if is_secret_key(key) {
                    match local_map.and_then(|m| m.get(key)) {
                        Some(saved) => *child = saved.clone(),
                        None => redact_node(child, true),
                    }
                } else {
                    match local_map.and_then(|m| m.get(key)) {
                        Some(saved) => preserve_node(saved, child),
                        None => redact_node(child, false),
                    }
                }
            }
            // Секреты, которых в архиве нет совсем (например, ключ сессии), тоже остаются локальными.
            if let Some(saved_map) = local_map {
                for (key, saved) in saved_map {
                    if is_secret_key(key) && !map.contains_key(key) {
                        map.insert(key.clone(), saved.clone());
                    }
                }
            }
        }
        Value::Array(items) => {
            let local_items = local.as_array();
            for (index, item) in items.iter_mut().enumerate() {
                let matched = local_items.and_then(|saved| {
                    let id = item.get("id").and_then(Value::as_str);
                    id.and_then(|id| {
                        saved
                            .iter()
                            .find(|x| x.get("id").and_then(Value::as_str) == Some(id))
                    })
                    .or_else(|| saved.get(index))
                });
                match matched {
                    Some(saved) => preserve_node(saved, item),
                    None => redact_node(item, false),
                }
            }
        }
        _ => {}
    }
}

/// Подставить в восстановленный JSON секреты с этой колонки. Секреты из архива
/// (в том числе из старых архивов с открытым текстом) не импортируются никогда.
pub fn preserve_secrets(local: &Value, incoming: &mut Value) {
    preserve_node(local, incoming);
}

fn has_secret_value(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => items.iter().any(has_secret_value),
        Value::Object(map) => map.values().any(has_secret_value),
        _ => false,
    }
}

fn fill_empty_node(local: &Value, incoming: &mut Value) {
    match incoming {
        Value::Object(map) => {
            let local_map = local.as_object();
            for (key, child) in map.iter_mut() {
                if is_secret_key(key) {
                    if !has_secret_value(child) {
                        if let Some(saved) = local_map.and_then(|m| m.get(key)) {
                            *child = saved.clone();
                        }
                    }
                } else if let Some(saved) = local_map.and_then(|m| m.get(key)) {
                    fill_empty_node(saved, child);
                }
            }
        }
        Value::Array(items) => {
            let local_items = local.as_array();
            for (index, item) in items.iter_mut().enumerate() {
                let matched = local_items.and_then(|saved| {
                    let id = item.get("id").and_then(Value::as_str);
                    id.and_then(|id| {
                        saved
                            .iter()
                            .find(|x| x.get("id").and_then(Value::as_str) == Some(id))
                    })
                    .or_else(|| saved.get(index))
                });
                if let Some(saved) = matched {
                    fill_empty_node(saved, item);
                }
            }
        }
        _ => {}
    }
}

/// При импорте секретов из архива пустые секретные поля не затирают локальные:
/// так повреждённый или подменённый архив без ключей не уничтожит ключи колонки.
pub fn keep_local_when_secrets_empty(local: &Value, incoming: &mut Value) {
    fill_empty_node(local, incoming);
}

/// Настройка экспорта ключей не переносится между колонками.
pub fn keep_local_backup_setting(local: &Value, incoming: &mut Value) {
    if let Value::Object(map) = incoming {
        let value = local
            .get("backup_include_sensitive")
            .cloned()
            .unwrap_or(Value::Bool(false));
        map.insert("backup_include_sensitive".into(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn menu_names_are_not_secrets() {
        let menu = json!({"menu": {"groups": [{"key": "home", "title": "Дом", "items": ["scenes"]}]}, "openai_key": "sk"});
        let mut copy = menu.clone();
        redact_json(&mut copy);
        assert_eq!(copy["menu"], menu["menu"]);
        assert_eq!(copy["openai_key"], "");
        preserve_secrets(&json!({"menu": {"groups": [{"key": "old"}]}, "openai_key": "local"}), &mut copy);
        assert_eq!(copy["menu"], menu["menu"]);
        assert_eq!(copy["openai_key"], "local");
    }

    #[test]
    fn trained_words_stay_in_a_copy_without_keys() {
        for kept in ["plugins/training/data/wake-profiles/abc.bin", "plugins/x/data/icon.svg", "plugins/x/data/model.onnx"] {
            assert!(!is_secret_payload(kept), "{kept}");
        }
        for secret in ["plugins/youtube/data/cookies.txt", "plugins/vpn/data/wg0.conf", "plugins/x/data/auth.bin", "plugins/x/data/tg.session", "plugins/x/data/accounts.bin"] {
            assert!(is_secret_payload(secret), "{secret}");
        }
    }

    #[test]
    fn empty_secrets_from_import_do_not_wipe_local_values() {
        let local = json!({
            "openai_key": "local-key",
            "gemini_keys": ["local-gemini"],
            "home_assistant": {"url": "http://old", "token": "local-ha"}
        });
        let mut incoming = json!({
            "openai_key": "",
            "gemini_keys": [""],
            "home_assistant": {"url": "http://new", "token": ""}
        });
        keep_local_when_secrets_empty(&local, &mut incoming);
        assert_eq!(incoming["openai_key"], "local-key");
        assert_eq!(incoming["gemini_keys"][0], "local-gemini");
        assert_eq!(incoming["home_assistant"]["url"], "http://new");
        assert_eq!(incoming["home_assistant"]["token"], "local-ha");

        let mut with_secret = json!({"openai_key": "archive-key"});
        keep_local_when_secrets_empty(&local, &mut with_secret);
        assert_eq!(with_secret["openai_key"], "archive-key");
    }

    #[test]
    fn backup_toggle_setting_stays_local() {
        let local = json!({"backup_include_sensitive": true});
        let mut incoming = json!({"backup_include_sensitive": false});
        keep_local_backup_setting(&local, &mut incoming);
        assert_eq!(incoming["backup_include_sensitive"], true);

        let mut fresh = json!({"backup_include_sensitive": true});
        keep_local_backup_setting(&Value::Null, &mut fresh);
        assert_eq!(fresh["backup_include_sensitive"], false);
    }
}
