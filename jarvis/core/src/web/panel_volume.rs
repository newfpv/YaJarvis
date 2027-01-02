use axum::{Json, body::Bytes, extract::State, http::StatusCode, response::Response};
use serde_json::{Value, json};

use super::{App, bad, reply};

pub(super) fn parse_set(v: &Value) -> Result<(String, String, f64), String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "ожидается объект".to_string())?;
    let plugin = obj
        .get("plugin")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let plugin_len = plugin.chars().count();
    if !(1..=64).contains(&plugin_len) {
        return Err("некорректный plugin".into());
    }
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let id_len = id.chars().count();
    if !(1..=64).contains(&id_len)
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
    {
        return Err("некорректный id".into());
    }
    let value = obj
        .get("value")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .ok_or_else(|| "некорректное значение громкости".to_string())?;
    Ok((plugin.to_string(), id.to_string(), value))
}

pub async fn get(State(app): State<App>) -> Json<Value> {
    Json(json!({"controls": app.plugins.player_volume_controls().await}))
}

pub async fn set(State(app): State<App>, body: Bytes) -> Response {
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return bad("некорректный JSON"),
    };
    let (plugin, id, value) = match parse_set(&v) {
        Ok(v) => v,
        Err(e) => return bad(e),
    };
    match app.plugins.set_player_volume(&plugin, &id, value).await {
        Ok(controls) => reply(StatusCode::OK, json!({"controls": controls})),
        Err(e) => bad(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_set_accepts_valid_and_rejects_missing_or_nonfinite() {
        // valid
        let v = json!({"plugin":"bt-speakers","id":"group","value":40});
        assert_eq!(
            parse_set(&v).unwrap(),
            ("bt-speakers".to_string(), "group".to_string(), 40.0)
        );

        // missing plugin/id/value
        assert!(parse_set(&json!({"id":"group","value":40})).is_err());
        assert!(parse_set(&json!({"plugin":"bt-speakers","value":40})).is_err());
        assert!(parse_set(&json!({"plugin":"bt-speakers","id":"group"})).is_err());

        // value wrong type
        assert!(parse_set(&json!({"plugin":"bt-speakers","id":"group","value":"40"})).is_err());
        assert!(parse_set(&json!({"plugin":"bt-speakers","id":"group","value":true})).is_err());
        assert!(parse_set(&json!({"plugin":"bt-speakers","id":"group","value":null})).is_err());

        // plugin empty
        assert!(parse_set(&json!({"plugin":"","id":"group","value":40})).is_err());
        assert!(parse_set(&json!({"plugin":"   ","id":"group","value":40})).is_err());

        // id too long / bad chars
        let long_id = "a".repeat(65);
        assert!(parse_set(&json!({"plugin":"bt-speakers","id":long_id,"value":40})).is_err());
        assert!(parse_set(&json!({"plugin":"bt-speakers","id":"a b","value":40})).is_err());
        assert!(parse_set(&json!({"plugin":"bt-speakers","id":"a/b","value":40})).is_err());

        // not an object
        assert!(parse_set(&json!(["bt-speakers", "group", 40])).is_err());
    }

    #[test]
    fn parse_set_accepts_ids_with_allowed_punctuation() {
        for id in ["group", "AA:BB:CC:DD:EE:01", "name.with-dots_1:2"] {
            let v = json!({"plugin":"bt-speakers","id":id,"value":1});
            let got = parse_set(&v).unwrap();
            assert_eq!(got.1, id);
        }
    }
}
