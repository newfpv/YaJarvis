//! Внешние серверы MCP в панели: добавить, выбрать инструменты, обновить список, удалить.
use super::{App, Tree, bad, ok, reply};
use crate::{mcp, settings::McpServer};
use axum::{extract::{Path, State}, http::StatusCode, response::Response};
use serde::Deserialize;
use serde_json::{Value, json};

/// Адрес для показа: у многих сервисов ключ прямо в нём, поэтому путь закрываем.
fn shown(url: &str) -> String {
    let Ok(url) = reqwest::Url::parse(url) else { return String::new() };
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    // «/api/mcp» показываем, а всё, что похоже на ключ, — нет.
    let plain = url.query().is_none() && url.path().split('/').all(|part| part.len() <= 16 && part.bytes().all(|b| b.is_ascii_lowercase() || matches!(b, b'-' | b'_' | b'.')));
    let path = if plain { url.path() } else { "/…" };
    format!("{}://{}{port}{path}", url.scheme(), url.host_str().unwrap_or_default())
}

fn view(app: &App, server: &McpServer) -> Value {
    let (tools, error, protocol, checked) = app.mcp.status(&server.id);
    let tools: Vec<Value> = tools.iter().map(|tool| json!({
        "name": tool.name, "title": tool.title, "description": tool.description,
        "read_only": tool.read_only, "on": server.tools.contains(&tool.name),
    })).collect();
    json!({"id": server.id, "name": server.name, "address": shown(&server.url), "has_url": !server.url.is_empty(), "has_token": !server.token.is_empty(),
        "enabled": server.enabled, "tools": tools, "error": error, "protocol": protocol, "checked": checked})
}

pub async fn list(State(app): State<App>) -> Response {
    let servers = app.store.with(|s| s.mcp_servers.clone());
    let views: Vec<Value> = servers.iter().map(|server| view(&app, server)).collect();
    reply(StatusCode::OK, json!({"servers": views, "max_servers": mcp::MAX_SERVERS, "max_tools": mcp::MAX_TOOLS}))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Input {
    name: Option<String>,
    url: Option<String>,
    token: Option<String>,
    enabled: Option<bool>,
    tools: Option<Vec<String>>,
}

fn clean_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    // Название попадает в описание инструментов: короткое и без управляющих символов.
    if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
        return Err("Назовите сервер: до 40 символов");
    }
    Ok(name)
}

fn clean_token(raw: &str) -> Result<String, &'static str> {
    let token = raw.trim().trim_start_matches("Bearer ").trim();
    if token.len() > 4096 || !token.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return Err("В токене лишние символы: скопируйте его ещё раз");
    }
    Ok(token.to_owned())
}

pub async fn add(State(app): State<App>, Tree(input): Tree<Input>) -> Response {
    let (name, token) = match (clean_name(input.name.as_deref().unwrap_or_default()), clean_token(input.token.as_deref().unwrap_or_default())) {
        (Ok(name), Ok(token)) => (name, token),
        (Err(e), _) | (_, Err(e)) => return bad(e),
    };
    let url = match mcp::check_url(input.url.as_deref().unwrap_or_default()) {
        Ok(url) => url.to_string(),
        Err(e) => return bad(e),
    };
    let known = app.store.with(|s| s.mcp_servers.clone());
    if known.len() >= mcp::MAX_SERVERS {
        return bad(format!("Серверов уже {}, больше нельзя", mcp::MAX_SERVERS));
    }
    if known.iter().any(|s| s.url == url) {
        return bad("Этот сервер уже добавлен");
    }
    // Инструменты хозяин включает сам: на пометки сервера «только чтение» полагаться нельзя.
    let mut server = McpServer { id: String::new(), name, url, token, enabled: true, tools: vec![] };
    // Сначала проверяем связь: неверный адрес или токен видно сразу.
    let checked = match app.mcp.probe(&server).await {
        Ok(checked) => checked,
        Err(e) => return bad(format!("Не получилось подключиться: {e}")),
    };
    let found = checked.tools().len();
    let saved = app.store.update(|s| -> std::io::Result<()> {
        server.id = mcp::free_id(&s.mcp_servers);
        s.mcp_servers.push(server.clone());
        Ok(())
    });
    if let Err(e) = saved {
        return bad(e.to_string());
    }
    app.mcp.accept(&server.id, checked);
    log::info!("MCP: добавлен сервер «{}», инструментов {found}", server.name);
    reply(StatusCode::OK, view(&app, &server))
}

fn find(app: &App, id: &str) -> Option<McpServer> {
    app.store.with(|s| s.mcp_servers.iter().find(|x| x.id == id).cloned())
}

pub async fn change(State(app): State<App>, Path(id): Path<String>, Tree(input): Tree<Input>) -> Response {
    let Some(old) = find(&app, &id) else { return bad("Такого сервера нет, обновите страницу") };
    let mut next = old.clone();
    if let Some(name) = &input.name {
        next.name = match clean_name(name) { Ok(name) => name, Err(e) => return bad(e) };
    }
    if let Some(token) = &input.token {
        next.token = match clean_token(token) { Ok(token) => token, Err(e) => return bad(e) };
    }
    if let Some(url) = input.url.as_deref().filter(|u| !u.trim().is_empty()) {
        next.url = match mcp::check_url(url) { Ok(url) => url.to_string(), Err(e) => return bad(e) };
    }
    next.enabled = input.enabled.unwrap_or(next.enabled);
    if let Some(tools) = input.tools {
        let known = app.mcp.status(&id).0;
        next.tools = known.iter().filter(|t| tools.contains(&t.name)).map(|t| t.name.clone()).collect();
        let others: usize = app.store.with(|s| s.mcp_servers.iter().filter(|x| x.id != id).map(|x| x.tools.len()).sum());
        // Выключать можно всегда, даже когда включено лишнее.
        if next.tools.len() > old.tools.len() && next.tools.len() + others > mcp::MAX_TOOLS {
            return bad(format!("Вместе у всех серверов можно включить не больше {} инструментов: лишние мешают ИИ выбирать", mcp::MAX_TOOLS));
        }
    }
    let checked = if (&next.url, &next.token) == (&old.url, &old.token) { None } else {
        match app.mcp.probe(&next).await {
            Ok(checked) => Some(checked),
            Err(e) => return bad(format!("Не получилось подключиться: {e}")),
        }
    };
    let saved = app.store.update(|s| -> std::io::Result<()> {
        if let Some(server) = s.mcp_servers.iter_mut().find(|x| x.id == id) {
            *server = next.clone();
        }
        Ok(())
    });
    if let Err(e) = saved {
        return bad(e.to_string());
    }
    if let Some(checked) = checked {
        app.mcp.accept(&id, checked);
    }
    reply(StatusCode::OK, view(&app, &next))
}

pub async fn refresh(State(app): State<App>, Path(id): Path<String>) -> Response {
    let Some(server) = find(&app, &id) else { return bad("Такого сервера нет, обновите страницу") };
    match app.mcp.refresh(&server).await {
        Ok(_) => reply(StatusCode::OK, view(&app, &server)),
        Err(e) => bad(format!("Не получилось обновить: {e}")),
    }
}

pub async fn remove(State(app): State<App>, Path(id): Path<String>) -> Response {
    if let Err(e) = app.store.update(|s| -> std::io::Result<()> { s.mcp_servers.retain(|x| x.id != id); Ok(()) }) {
        return bad(e.to_string());
    }
    app.mcp.save();
    ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_inside_the_address_is_not_shown() {
        assert_eq!(shown("https://example.com/mcp"), "https://example.com/mcp");
        assert_eq!(shown("http://192.168.1.5:8123/api/mcp"), "http://192.168.1.5:8123/api/mcp");
        assert_eq!(shown("https://example.com/s/9f8e7d6c5b4a39281706/mcp"), "https://example.com/…");
        assert_eq!(shown("https://example.com/k/abc123def456"), "https://example.com/…");
        assert_eq!(shown("https://example.com/mcp?key=abc"), "https://example.com/…");
    }

    #[test]
    fn names_and_tokens_are_cleaned() {
        assert_eq!(clean_name("  Мои   заметки "), Ok("Мои заметки".into()));
        assert!(clean_name("").is_err() && clean_name(&"я".repeat(41)).is_err());
        assert_eq!(clean_token(" Bearer abc.def "), Ok("abc.def".into()));
        assert!(clean_token("два слова").is_err() && clean_token("a\r\nX: y").is_err());
        assert_eq!(clean_token(""), Ok(String::new()));
    }
}
