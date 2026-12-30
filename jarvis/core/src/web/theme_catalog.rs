//! Онлайн-каталог тем: официальный индекс (`themes/index.json`) и репозитории сообщества GitHub с темой `yajarvis-theme`.
use super::{App, Tree, bad, panel::{self, ThemeOrigin}, reply, theme_style::ThemeStyle};
use crate::plugins::catalog::{github_api, github_web, valid_repo};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::Response,
};
use futures_util::stream::{self, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

pub const THEME_TOPIC: &str = "yajarvis-theme";
const BUNDLED_OFFICIAL_INDEX: &str = include_str!("../../../../themes/index.json");

struct CacheSlot {
    items: Vec<Value>,
    error: String,
    checked: Instant,
}

#[derive(Default)]
struct ThemeCatalogCache {
    official: Mutex<Option<CacheSlot>>,
    community: Mutex<Option<CacheSlot>>,
}

fn cache() -> &'static ThemeCatalogCache {
    static C: OnceLock<ThemeCatalogCache> = OnceLock::new();
    C.get_or_init(ThemeCatalogCache::default)
}

fn official_index_url() -> String {
    let reference = option_env!("JARVIS_CATALOG_REF").unwrap_or("main");
    format!(
        "https://raw.githubusercontent.com/{}/{reference}/themes/index.json",
        crate::DEFAULT_REPO
    )
}

fn parse_official_index(index: &Value) -> Result<Vec<Value>, String> {
    let entries = index["themes"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("Каталог тем пуст")?;
    let mut out = Vec::new();
    for mut item in entries.iter().cloned() {
        let Some(id) = item["id"].as_str().filter(|s| panel::valid_theme_id(s)) else {
            continue;
        };
        if out.iter().any(|x: &Value| x["id"] == id) {
            continue;
        }
        item["official"] = true.into();
        if item["author"].is_null() {
            item["author"] = "YaJarvis".into();
        }
        if item["scheme"].as_str() != Some("light") {
            item["scheme"] = "dark".into();
        }
        if item["preview"].is_null() && item["vars"].is_object() {
            item["preview"] = preview_from_vars(&item["vars"], item["scheme"].as_str().unwrap_or("dark"));
        }
        let shots = collect_screenshots(&item["screenshots"], None, None);
        item["screenshots"] = json!(shots);
        out.push(item);
    }
    Ok(out)
}

fn collect_screenshots(val: &Value, repo: Option<&str>, branch: Option<&str>) -> Vec<String> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for entry in arr {
        let Some(raw) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if raw.starts_with("https://") {
            urls.push(raw.to_string());
        } else if let (Some(r), Some(b)) = (repo, branch) {
            let clean = raw.trim_start_matches("./").trim_start_matches('/');
            if !clean.is_empty() && !clean.contains("..") {
                urls.push(format!("https://raw.githubusercontent.com/{r}/{b}/{clean}"));
            }
        }
    }
    panel::sanitize_screenshots(&urls)
}

fn preview_from_vars(vars: &Value, scheme: &str) -> Value {
    let is_light = scheme == "light";
    json!({
        "bg0": vars["--bg0"].as_str().unwrap_or(if is_light { "#eef1f6" } else { "#121218" }),
        "card": vars["--card"].as_str().unwrap_or(if is_light { "#ffffff" } else { "#1b1b22" }),
        "acc": vars["--acc"].as_str().unwrap_or("#ff8c43"),
        "fg": vars["--fg"].as_str().unwrap_or(if is_light { "#14161f" } else { "#f7f5f4" }),
    })
}

fn bundled_official_themes() -> Result<Vec<Value>, String> {
    let index: Value = serde_json::from_str(BUNDLED_OFFICIAL_INDEX).map_err(|_| "Встроенный каталог тем повреждён")?;
    parse_official_index(&index)
}

async fn fetch_official_themes() -> Result<Vec<Value>, String> {
    let url = official_index_url();
    let fetched = tokio::time::timeout(Duration::from_secs(10), crate::net::download(&url, 256 << 10))
        .await
        .map_err(|_| "GitHub не ответил вовремя".to_string())
        .and_then(|res| res)
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).map_err(|_| "Каталог тем повреждён".to_string()))
        .and_then(|index| parse_official_index(&index));
    match fetched {
        Ok(items) => Ok(items),
        Err(err) => {
            log::debug!("каталог тем: {url} недоступен ({err}), использую встроенный индекс");
            bundled_official_themes().map_err(|_| err)
        }
    }
}

async fn fetch_community_themes() -> Result<Vec<Value>, String> {
    let url = format!(
        "{}/search/repositories?per_page=40&sort=stars&order=desc&q=topic%3A{THEME_TOPIC}+fork%3Afalse+archived%3Afalse",
        github_api().trim_end_matches('/')
    );
    let data = tokio::time::timeout(Duration::from_secs(12), crate::net::get_json(&url))
        .await
        .map_err(|_| "GitHub не ответил вовремя")??;
    let Some(repos) = data["items"].as_array() else {
        return Ok(Vec::new());
    };
    let candidates: Vec<Value> = repos
        .iter()
        .filter(|r| {
            r["fork"].as_bool() != Some(true)
                && r["archived"].as_bool() != Some(true)
                && r["full_name"].as_str().is_some_and(valid_repo)
        })
        .take(30)
        .cloned()
        .collect();

    let items: Vec<Option<Value>> = stream::iter(candidates.into_iter().map(|repo| {
        let full_name = repo["full_name"].as_str().unwrap_or("").to_string();
        let default_branch = repo["default_branch"].as_str().unwrap_or("main").to_string();
        let name_fallback = repo["name"].as_str().unwrap_or("").to_string();
        let desc_fallback = repo["description"].as_str().unwrap_or("").to_string();
        let owner = repo["owner"]["login"].as_str().unwrap_or("").to_string();
        let html_url = repo["html_url"].as_str().unwrap_or("").to_string();
        let stars = repo["stargazers_count"].as_u64().unwrap_or(0);
        let updated = repo["pushed_at"].as_str().unwrap_or("").to_string();
        async move {
            let raw_url = format!("https://raw.githubusercontent.com/{full_name}/{default_branch}/theme.json");
            let meta = tokio::time::timeout(Duration::from_secs(4), crate::net::download(&raw_url, 64 << 10))
                .await
                .ok()
                .and_then(|r| r.ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());

            let (id, name, scheme, vars, screenshots) = if let Some(m) = &meta {
                let id = m["id"]
                    .as_str()
                    .filter(|s| panel::valid_theme_id(s))
                    .map(str::to_string)
                    .unwrap_or_else(|| panel::slugify_theme_id(&name_fallback));
                let name = m["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&name_fallback)
                    .to_string();
                let scheme = if m["scheme"].as_str() == Some("light") { "light" } else { "dark" };
                let shots = collect_screenshots(&m["screenshots"], Some(&full_name), Some(&default_branch));
                (id, name, scheme.to_string(), m["vars"].clone(), shots)
            } else {
                (panel::slugify_theme_id(&name_fallback), name_fallback, "dark".to_string(), json!({}), Vec::new())
            };
            let preview = preview_from_vars(&vars, &scheme);
            Some(json!({
                "id": id,
                "name": name,
                "description": desc_fallback,
                "author": owner,
                "repo": full_name,
                "source": full_name,
                "default_branch": default_branch,
                "url": html_url,
                "stars": stars,
                "updated": updated,
                "scheme": scheme,
                "preview": preview,
                "style": meta.as_ref().map(|m| ThemeStyle::from_json(&m["style"])),
                "screenshots": screenshots,
                "official": false,
            }))
        }
    }))
    .buffered(6)
    .collect()
    .await;

    Ok(items.into_iter().flatten().collect())
}

#[derive(Deserialize)]
pub struct CatalogQuery {
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub fresh: bool,
}

pub async fn catalog_get(State(_app): State<App>, Query(q): Query<CatalogQuery>) -> Response {
    let scope = if q.scope == "community" { "community" } else { "official" };
    let slot = if scope == "community" { &cache().community } else { &cache().official };

    let requested = Instant::now();
    let mut g = slot.lock().await;
    if let Some(snap) = g.as_ref() {
        let ttl = Duration::from_secs(if snap.error.is_empty() { 3600 } else { 300 });
        if snap.checked >= requested || (!q.fresh && snap.checked.elapsed() < ttl) {
            return reply(StatusCode::OK, json!({ "scope": scope, "items": snap.items, "error": snap.error }));
        }
    }
    let res = if scope == "community" {
        fetch_community_themes().await
    } else {
        fetch_official_themes().await
    };
    let (items, error) = match res {
        Ok(items) => (items, String::new()),
        Err(err) => (g.as_ref().map(|s| s.items.clone()).unwrap_or_default(), err),
    };
    *g = Some(CacheSlot {
        items: items.clone(),
        error: error.clone(),
        checked: Instant::now(),
    });
    reply(StatusCode::OK, json!({ "scope": scope, "items": items, "error": error }))
}

#[derive(Deserialize)]
pub struct InstallThemeReq {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub default_branch: String,
    #[serde(default)]
    pub official: bool,
    #[serde(default = "default_activate")]
    pub activate: bool,
    /// Человек прочитал предупреждение и согласился подключить свои стили темы сообщества (#594).
    #[serde(default)]
    pub allow_css: bool,
}

impl InstallThemeReq {
    /// Со стилями тема сообщества ставится, только если человек на это согласился.
    fn community_origin(&self) -> ThemeOrigin {
        if self.allow_css { ThemeOrigin::Owner } else { ThemeOrigin::Community }
    }
}

fn default_activate() -> bool {
    true
}

pub async fn catalog_install(State(app): State<App>, Tree(req): Tree<InstallThemeReq>) -> Response {
    // 1) Официальная тема из индекса (может содержать inline vars или repo)
    if req.official || (req.repo.is_empty() && !req.id.is_empty()) {
        let items = {
            let g = cache().official.lock().await;
            if let Some(snap) = g.as_ref() {
                snap.items.clone()
            } else {
                drop(g);
                fetch_official_themes().await.unwrap_or_default()
            }
        };
        if let Some(found) = items.iter().find(|it| it["id"].as_str() == Some(req.id.as_str())) {
            if let Some(repo) = found["repo"].as_str().filter(|r| valid_repo(r)) {
                let branch = found["default_branch"].as_str().unwrap_or("main");
                return install_from_github_repo(&app, repo, branch, found["name"].as_str().unwrap_or(&req.id), req.activate, ThemeOrigin::Owner).await;
            }
            let bytes = serde_json::to_vec(found).unwrap_or_default();
            return match panel::install_theme_bytes(&app, &bytes, found["name"].as_str().unwrap_or(&req.id), req.activate, ThemeOrigin::Owner) {
                Ok(resp) => reply(StatusCode::OK, resp),
                Err(e) => bad(e),
            };
        }
        return bad("Тема не найдена в официальном каталоге");
    }

    // 2) Тема сообщества из GitHub-репозитория
    let repo = req.repo.trim();
    if !valid_repo(repo) {
        return bad("Некорректное имя репозитория GitHub");
    }
    let branch = if req.default_branch.trim().is_empty() {
        "main"
    } else {
        req.default_branch.trim()
    };
    let fallback_name = repo.split('/').nth(1).unwrap_or(repo);
    install_from_github_repo(&app, repo, branch, fallback_name, req.activate, req.community_origin()).await
}

async fn install_from_github_repo(
    app: &App,
    repo: &str,
    branch: &str,
    fallback_name: &str,
    activate: bool,
    origin: ThemeOrigin,
) -> Response {
    // Сначала пробуем релизный пакет jarvis-theme.zip
    let zip_url = format!(
        "{}/{repo}/releases/latest/download/jarvis-theme.zip",
        github_web().trim_end_matches('/')
    );
    if let Ok(Ok(bytes)) = tokio::time::timeout(
        Duration::from_secs(15),
        crate::net::download(&zip_url, panel::THEME_ZIP_MAX),
    )
    .await
        && bytes.starts_with(b"PK\x03\x04")
    {
        return match panel::install_theme_bytes(app, &bytes, fallback_name, activate, origin) {
            Ok(resp) => reply(StatusCode::OK, resp),
            Err(e) => bad(e),
        };
    }

    // Иначе скачиваем theme.json (и опционально theme.css) из ветки репозитория
    let safe_branch = if branch
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
        && !branch.contains("..")
    {
        branch
    } else {
        "main"
    };
    let json_url = format!("https://raw.githubusercontent.com/{repo}/{safe_branch}/theme.json");
    let json_bytes = match tokio::time::timeout(
        Duration::from_secs(12),
        crate::net::download(&json_url, 256 << 10),
    )
    .await
    {
        Ok(Ok(b)) => b,
        _ => return bad("В репозитории не найдены ни jarvis-theme.zip в релизе, ни theme.json"),
    };

    let css_url = format!("https://raw.githubusercontent.com/{repo}/{safe_branch}/theme.css");
    let extra_css = tokio::time::timeout(Duration::from_secs(6), crate::net::download(&css_url, 64 << 10))
        .await
        .ok()
        .and_then(|r| r.ok())
        .and_then(|b| String::from_utf8(b).ok());

    let merged = if let Some(css) = extra_css {
        if let Ok(mut v) = serde_json::from_slice::<Value>(&json_bytes) {
            if v["custom_css"].as_str().unwrap_or("").is_empty() {
                v["custom_css"] = json!(css);
            }
            serde_json::to_vec(&v).unwrap_or(json_bytes)
        } else {
            json_bytes
        }
    } else {
        json_bytes
    };

    match panel::install_theme_bytes(app, &merged, fallback_name, activate, origin) {
        Ok(resp) => reply(StatusCode::OK, resp),
        Err(e) => bad(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_official_themes_index_is_valid() {
        let v: Value = serde_json::from_str(include_str!("../../../../themes/index.json")).unwrap();
        let items = parse_official_index(&v).unwrap();
        assert!(items.len() >= 4);
        assert!(items.iter().any(|t| t["scheme"] == "light"));
        assert!(items.iter().any(|t| t["id"] == "nord-frost"));
        for theme in v["themes"].as_array().unwrap() {
            let id = theme["id"].as_str().unwrap();
            assert!(items.iter().any(|t| t["id"] == id), "{id}: тема не попадёт в каталог");
            assert!(!panel::is_builtin_id(id), "{id}: уже есть в ядре, поставить не получится");
        }
    }

    #[test]
    fn community_css_needs_an_explicit_yes() {
        let origin = |body: &str| serde_json::from_str::<InstallThemeReq>(body).unwrap().community_origin();
        assert!(origin(r#"{"repo":"a/b"}"#) == ThemeOrigin::Community);
        assert!(origin(r#"{"repo":"a/b","allow_css":false}"#) == ThemeOrigin::Community);
        assert!(origin(r#"{"repo":"a/b","allow_css":true}"#) == ThemeOrigin::Owner);
    }

    #[test]
    fn bundled_official_themes_fallback_returns_six_inline_themes() {
        let items = bundled_official_themes().unwrap();
        assert!(items.len() >= 6, "len={}", items.len());
        for item in &items {
            assert_eq!(item["official"], json!(true));
            assert!(item["vars"].is_object(), "missing vars on {}", item["id"]);
        }
    }
}
