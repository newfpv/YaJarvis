//! Каталог официальных пакетов и открытых репозиториев из GitHub.

use futures_util::stream::{self, StreamExt};
use super::{Host, valid_category, valid_id};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    future::Future,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

pub const TOPIC: &str = "yajarvis-plugin";

pub fn official_url(path: &str) -> String {
    let reference = option_env!("JARVIS_CATALOG_REF").unwrap_or("main");
    official_url_at(reference, path)
}

fn official_url_at(reference: &str, path: &str) -> String {
    format!(
        "https://raw.githubusercontent.com/{}/{reference}/plugins/{path}",
        crate::PLUGINS_REPO
    )
}

/// Каждый официальный плагин — свой репозиторий у владельца ядра: `newfpv/yajarvis-plugin-<id>`.
pub fn official_source(id: &str) -> String {
    let owner = crate::PLUGINS_REPO.split('/').next().unwrap_or("newfpv");
    format!("{owner}/yajarvis-plugin-{id}")
}

pub fn github_api() -> String {
    std::env::var("JARVIS_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into())
}

pub fn github_web() -> String {
    std::env::var("JARVIS_GITHUB_WEB").unwrap_or_else(|_| "https://github.com".into())
}

pub fn valid_repo(r: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            && s != "."
            && s != ".."
    };
    r.split_once('/').is_some_and(|(a, b)| ok(a) && ok(b))
}

#[derive(Default)]
pub struct Cache {
    official: Source,
    community: Source,
}

#[derive(Default)]
struct Source {
    state: Mutex<Option<Snapshot>>,
}

struct Snapshot {
    items: Vec<Value>,
    error: String,
    checked: Instant,
}

impl Source {
    async fn get(
        &self,
        fresh: bool,
        fetch: impl Future<Output = Result<Vec<Value>, String>>,
    ) -> (Vec<Value>, String) {
        let requested = Instant::now();
        let mut state = self.state.lock().await;
        if let Some(snapshot) = state.as_ref() {
            let ttl = Duration::from_secs(if snapshot.error.is_empty() { 3600 } else { 300 });
            if snapshot.checked >= requested || (!fresh && snapshot.checked.elapsed() < ttl) {
                return (snapshot.items.clone(), snapshot.error.clone());
            }
        }
        let (items, error) = match fetch.await {
            Ok(items) => (items, String::new()),
            Err(error) => (
                state
                    .take()
                    .map(|snapshot| snapshot.items)
                    .unwrap_or_default(),
                error,
            ),
        };
        *state = Some(Snapshot {
            items: items.clone(),
            error: error.clone(),
            checked: Instant::now(),
        });
        (items, error)
    }
}

fn official_items(index: &Value) -> Result<Vec<Value>, String> {
    let entries = index["plugins"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or("GitHub вернул пустой каталог")?;
    let mut items = Vec::new();
    for mut item in entries.iter().cloned() {
        let id = item["id"]
            .as_str()
            .filter(|id| valid_id(id))
            .ok_or("Неверный ID в каталоге")?;
        if super::modules::is_embedded(id) {
            continue;
        }
        let supported = match item["kind"].as_str() {
            Some("rust") => true,
            Some("lua") => cfg!(feature = "lua"),
            _ => continue,
        };
        if !supported || items.iter().any(|known: &Value| known["id"] == id) {
            continue;
        }
        // Исходники и релизы — в собственном репозитории плагина.
        let source = official_source(id);
        item["official"] = true.into();
        item["repo"] = crate::PLUGINS_REPO.into();
        item["homepage"] = format!("{}/{source}", github_web()).into();
        item["source"] = source.into();
        if item["author"].is_null() {
            item["author"] = "YaJarvis".into();
        }
        if !item["category"].as_str().is_some_and(valid_category) {
            item["category"] = "other".into();
        }
        item["types"] = json!(super::types::official(&item));
        items.push(item);
    }
    if items.is_empty() {
        return Err("В каталоге нет пакетов для этой версии Джарвиса".into());
    }
    Ok(items)
}

async fn fetch_index(url: &str) -> Result<Vec<Value>, String> {
    let raw = tokio::time::timeout(
        Duration::from_secs(12),
        crate::net::download(url, 128 << 10),
    )
    .await
    .map_err(|_| "GitHub не ответил вовремя")??;
    let index = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    official_items(&index)
}

fn response_size(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
}

async fn probe_asset_size(url: &str) -> Option<u64> {
    let resp = tokio::time::timeout(
        Duration::from_secs(2),
        crate::net::direct().head(url).send(),
    )
    .await
    .ok()?
    .ok()?;
    resp.status().is_success().then(|| response_size(&resp)).flatten()
}

async fn probe_official_size(web_base: &str, item: &Value, arch: &str) -> Option<u64> {
    let source = item["source"].as_str()?;
    let asset = match item["kind"].as_str() {
        Some("rust") => format!("jarvis-plugin-{arch}.zip"),
        Some("lua") => "jarvis-plugin.zip".to_string(),
        _ => return None,
    };
    let url = format!("{}/{source}/releases/latest/download/{asset}", web_base.trim_end_matches('/'));
    probe_asset_size(&url).await
}

/// Каталог официальных плагинов — `plugins/index.json` ядра. Версии плагинов не привязаны
/// к версии ядра: каждый выпускается в своём репозитории.
async fn fetch_official() -> Result<Vec<Value>, String> {
    if let Some(base) = option_env!("JARVIS_PLUGIN_ASSETS") {
        return fetch_index(&format!("{base}/index.json")).await;
    }
    let mut items = fetch_index(&official_url("index.json")).await?;
    // Звёзды и дата обновления — как у плагинов сообщества. Без них каталог всё равно рабочий.
    if let Ok(Ok(found)) = tokio::time::timeout(Duration::from_secs(8), official_repos(&github_api())).await {
        apply_repo_stats(&mut items, &found);
    }
    let web_base = github_web();
    let arch = super::arch();
    let missing: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| (!item["size"].is_u64()).then_some(idx))
        .collect();
    if !missing.is_empty() {
        let _ = tokio::time::timeout(Duration::from_secs(6), async {
            let sizes: Vec<(usize, Option<u64>)> = stream::iter(missing.into_iter().map(|idx| {
                let item = items[idx].clone();
                let web_base = web_base.clone();
                async move { (idx, probe_official_size(&web_base, &item, arch).await) }
            }))
            .buffered(6)
            .collect()
            .await;
            for (idx, size) in sizes {
                if let Some(size) = size {
                    items[idx]["size"] = json!(size);
                }
            }
        })
        .await;
    }
    Ok(items)
}

pub const OFFICIAL_TOPIC: &str = "yajarvis-official-plugin";

async fn official_repos(api_base: &str) -> Result<Value, String> {
    let owner = crate::PLUGINS_REPO.split('/').next().unwrap_or("newfpv");
    crate::net::get_json(&format!(
        "{}/search/repositories?per_page=100&q=topic%3A{OFFICIAL_TOPIC}+user%3A{owner}",
        api_base.trim_end_matches('/')
    ))
    .await
}

/// Берёт из поиска GitHub звёзды и дату последнего пуша для репозиториев официальных плагинов.
fn apply_repo_stats(items: &mut [Value], search: &Value) {
    let Some(repos) = search["items"].as_array() else { return };
    for item in items {
        let Some(source) = item["source"].as_str() else { continue };
        let Some(repo) = repos
            .iter()
            .find(|repo| repo["full_name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(source)))
        else {
            continue;
        };
        if repo["stargazers_count"].is_u64() {
            item["stars"] = repo["stargazers_count"].clone();
        }
        if repo["pushed_at"].is_string() {
            item["updated"] = repo["pushed_at"].clone();
        }
        if let Some(url) = repo["html_url"].as_str() {
            item["url"] = url.into();
        }
    }
}

fn topic_category(topics: &[Value]) -> &str {
    topics
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|t| t.strip_prefix("yajarvis-"))
        .find(|c| valid_category(c))
        .unwrap_or("other")
}

fn community_id(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for prefix in ["yajarvis-plugin-", "jarvis-plugin-", "yajarvis-", "jarvis-"] {
        if let Some(rest) = lower.strip_prefix(prefix) && !rest.is_empty() {
            return rest.to_string();
        }
    }
    lower
}

#[derive(Debug, PartialEq, Eq)]
enum ReleaseProbe {
    Available { tag: String, size: Option<u64> },
    Unavailable,
    Uncertain,
}

fn parse_release_tag(location: &str) -> Option<&str> {
    let (_, tail) = location.split_once("/releases/tag/")?;
    let tag = tail.split(['?', '#']).next()?.trim_end_matches('/');
    (!tag.is_empty() && !tag.contains('/') && tag != "." && tag != "..").then_some(tag)
}

async fn probe_release_at(
    client: &reqwest::Client,
    web_base: &str,
    full: &str,
    arch: &str,
) -> ReleaseProbe {
    let base = web_base.trim_end_matches('/');
    let latest_url = format!("{base}/{full}/releases/latest");
    let Ok(Ok(resp)) = tokio::time::timeout(
        Duration::from_secs(6),
        client.head(&latest_url).send(),
    )
    .await
    else {
        return ReleaseProbe::Uncertain;
    };
    let tag = if resp.status().is_redirection() {
        let loc = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        match parse_release_tag(loc) {
            Some(tag) => tag.to_owned(),
            None => return ReleaseProbe::Unavailable,
        }
    } else if matches!(resp.status().as_u16(), 404 | 410) {
        return ReleaseProbe::Unavailable;
    } else {
        return ReleaseProbe::Uncertain;
    };

    let candidates = [
        format!("jarvis-plugin-{arch}.zip"),
        "jarvis-plugin.zip".to_string(),
    ];
    let mut all_not_found = true;
    for asset in &candidates {
        let asset_url = format!("{base}/{full}/releases/download/{tag}/{asset}");
        let Ok(Ok(resp)) = tokio::time::timeout(
            Duration::from_secs(6),
            client.head(&asset_url).send(),
        )
        .await
        else {
            all_not_found = false;
            continue;
        };
        let status = resp.status();
        if status.is_success() {
            return ReleaseProbe::Available {
                tag,
                size: response_size(&resp),
            };
        }
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let size = if loc.starts_with("http://") || loc.starts_with("https://") {
                probe_asset_size(loc).await
            } else {
                None
            };
            return ReleaseProbe::Available { tag, size };
        }
        if !matches!(status.as_u16(), 404 | 410) {
            all_not_found = false;
        }
    }
    if all_not_found {
        ReleaseProbe::Unavailable
    } else {
        ReleaseProbe::Uncertain
    }
}

async fn release_metadata(web_base: &str, repo: &str, tag: &str) -> Option<(String, Option<String>, Option<String>, Value)> {
    let base = format!("{}/{repo}/raw/refs/tags/{tag}", web_base.trim_end_matches('/'));
    tokio::time::timeout(Duration::from_secs(3), async {
        for path in ["plugin.json", "plugin/plugin.json"] {
            let Ok(bytes) = crate::net::download(&format!("{base}/{path}"), 32 << 10).await else {
                continue;
            };
            let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if let Some(name) = manifest["name"].as_str().map(str::trim).filter(|name| {
                !name.is_empty() && name.chars().count() <= 120 && !name.chars().any(char::is_control)
            }) {
                let version = manifest["version"].as_str().filter(|v| !v.is_empty() && v.len() <= 64
                    && v.bytes().all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)));
                let id = manifest["id"].as_str().filter(|v| super::valid_id(v));
                return Some((name.to_owned(), version.map(str::to_owned), id.map(str::to_owned), manifest.clone()));
            }
        }
        None
    })
    .await
    .ok()?
}

fn community_page(
    repos: &[Value],
    seen: &mut HashSet<String>,
) -> impl Iterator<Item = (String, Value)> {
    repos
        .iter()
        .filter_map(|repo| {
            let full = repo["full_name"].as_str()?;
            if repo["archived"].as_bool() == Some(true)
                || full.eq_ignore_ascii_case(crate::PLUGINS_REPO)
                || full.eq_ignore_ascii_case(crate::DEFAULT_REPO)
            {
                return None;
            }
            let name = repo["name"].as_str()?;
            let id = community_id(name);
            let category =
                topic_category(repo["topics"].as_array().map(Vec::as_slice).unwrap_or(&[]));
            Some((
                full.to_string(),
                json!({
                    "id": id,
                    "repo": full,
                    "name": name,
                    "description": repo["description"],
                    "author": repo["owner"]["login"],
                    "stars": repo["stargazers_count"],
                    "updated": repo["pushed_at"],
                    "url": repo["html_url"],
                    "category": category,
                    "official": false
                }),
            ))
        })
        .filter(move |(full, _)| seen.insert(full.to_ascii_lowercase()))
}

async fn fetch_community_from(
    api_base: &str,
    web_base: &str,
    arch: &str,
) -> Result<Vec<Value>, String> {
    // GitHub Search отдаёт не больше 1000 результатов; ограничиваем 5 страницами (500 репозиториев),
    // чтобы не перегружать канал колонки лишними запросами.
    const PER_PAGE: u64 = 100;
    const MAX_PAGES: u64 = 5;
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for page in 1..=MAX_PAGES {
        let query = format!(
            "{}/search/repositories?per_page={PER_PAGE}&sort=stars&q=topic%3A{TOPIC}+fork%3Atrue&page={page}",
            api_base.trim_end_matches('/')
        );
        let response = crate::net::get_json(&query).await?;
        if response["incomplete_results"] == true {
            return Err("GitHub вернул неполные результаты поиска".into());
        }
        let repos = response["items"]
            .as_array()
            .ok_or("GitHub не вернул список репозиториев")?;
        candidates.extend(community_page(repos, &mut seen));
        // Считаем исходные записи, а не оставшиеся после фильтрации и удаления дублей.
        let total = response["total_count"].as_u64();
        if repos.len() < PER_PAGE as usize || total.is_some_and(|n| page * PER_PAGE >= n) {
            break;
        }
    }
    let client = crate::net::direct_no_redirect();
    let probes: Vec<(Value, ReleaseProbe)> = stream::iter(candidates.into_iter().map(
        |(full, mut item)| async move {
            let probe = probe_release_at(client, web_base, &full, arch).await;
            if let ReleaseProbe::Available { tag, size } = &probe {
                if let Some((name, version, id, manifest)) = release_metadata(web_base, &full, tag).await {
                    item["name"] = json!(name);
                    item["types"] = json!(super::types::community(&manifest));
                    if let Some(id) = id { item["id"] = json!(id); }
                    if let Some(version) = version { item["version"] = json!(version); }
                }
                if let Some(size) = size {
                    item["size"] = json!(size);
                }
                // A tag can differ from the manifest version. It is a display
                // hint only and never becomes the expected archive version.
                item["release_tag"] = json!(tag);
            }
            (item, probe)
        },
    ))
    .buffered(8)
    .collect()
    .await;
    Ok(probes
        .into_iter()
        .filter_map(|(item, probe)| (probe != ReleaseProbe::Unavailable).then_some(item))
        .collect())
}

async fn fetch_community() -> Result<Vec<Value>, String> {
    fetch_community_from(&github_api(), &github_web(), super::arch()).await
}

impl Host {
    pub async fn official_catalog(&self, fresh: bool) -> (Vec<Value>, String) {
        let (mut items, error) = self.catalog.official.get(fresh, fetch_official()).await;
        for (manifest, compiled) in super::modules::catalog() {
            items.retain(|item| item["id"] != manifest.id);
            let types = manifest.plugin_types();
            let mut item = serde_json::to_value(manifest).expect("module manifest");
            item["official"] = true.into();
            item["repo"] = crate::PLUGINS_REPO.into();
            item["bundled"] = compiled.into();
            item["types"] = json!(types);
            items.push(item);
        }
        (items, error)
    }

    pub async fn community_catalog(&self, fresh: bool) -> (Vec<Value>, String) {
        self.catalog.community.get(fresh, fetch_community()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    #[test]
    fn official_plugins_come_from_their_own_repositories() {
        let items = official_items(&json!({"plugins":[{"id":"weather","kind":"lua","name":"Погода","version":"1.2.0"}]})).unwrap();
        assert_eq!(items[0]["source"], "newfpv/yajarvis-plugin-weather");
        assert_eq!(items[0]["repo"], crate::PLUGINS_REPO);
        assert!(valid_repo(items[0]["source"].as_str().unwrap()));
        assert_eq!(items[0]["author"], "YaJarvis");
    }

    #[test]
    fn official_plugins_show_stars_and_last_update() {
        let mut items = official_items(&json!({"plugins":[
            {"id":"weather","kind":"lua","name":"Погода","version":"1.2.0"},
            {"id":"dice","kind":"lua","name":"Кубик","version":"1.1.0"}
        ]}))
        .unwrap();
        apply_repo_stats(&mut items, &json!({"items":[
            {"full_name":"newfpv/yajarvis-plugin-weather","stargazers_count":7,"pushed_at":"2026-12-14T10:00:00Z",
             "html_url":"https://github.com/newfpv/yajarvis-plugin-weather"},
            {"full_name":"someone/yajarvis-plugin-dice-fork","stargazers_count":99,"pushed_at":"2026-12-01T00:00:00Z"}
        ]}));
        assert_eq!(items[0]["stars"], 7);
        assert_eq!(items[0]["updated"], "2026-12-14T10:00:00Z");
        assert_eq!(items[0]["url"], "https://github.com/newfpv/yajarvis-plugin-weather");
        assert!(items[1]["stars"].is_null() && items[1]["updated"].is_null());
        apply_repo_stats(&mut items, &json!({"message":"API rate limit exceeded"}));
        assert_eq!(items[0]["stars"], 7);
    }

    #[test]
    fn available_catalog_excludes_embedded_voice_and_tracks_lua_yandexhome() {
        let index = serde_json::from_str(include_str!("../../../../plugins/index.json")).unwrap();
        let items = official_items(&index).unwrap();
        for id in super::super::modules::EMBEDDED_VOICE_IDS {
            assert!(!items.iter().any(|item| item["id"] == *id), "{id}");
        }
        assert!(items.iter().any(|item| item["id"] == "yandexhome" && item["category"] == "home"));
        for id in ["homeassistant", "smartlife", "xiaomi"] {
            assert!(items.iter().any(|item| item["id"] == id && item["kind"] == "rust" && item["category"] == "home"));
        }
        for id in ["vpn", "training"] {
            assert!(items.iter().any(|item| item["id"] == id && item["kind"] == "rust" && item["category"] == "system"));
        }
        assert!(items.iter().any(|item| item["id"] == "youtube" && item["kind"] == "rust" && item["category"] == "media"));
        assert!(official_items(&json!({"plugins":[]})).is_err());
    }

    #[test]
    fn official_items_preserve_archive_size() {
        let items = official_items(&json!({"plugins":[
            {"id":"youtube","kind":"rust","name":"YouTube","version":"1.1.9","size":2134746},
            {"id":"weather","kind":"lua","name":"Погода","version":"1.2.0"}
        ]})).unwrap();
        assert_eq!(items[0]["size"], 2134746);
        assert!(items[1].get("size").is_none());

        let index: Value = serde_json::from_str(include_str!("../../../../plugins/index.json")).unwrap();
        let all = official_items(&index).unwrap();
        assert!(all.iter().all(|item| item["size"].as_u64().is_some_and(|s| s > 0)));
    }

    #[test]
    fn official_url_defaults_to_main_and_skips_embedded_voice_engines() {
        if option_env!("JARVIS_CATALOG_REF").is_none() {
            assert!(official_url("index.json").ends_with("/main/plugins/index.json"));
        }
        // Сборка форка (JARVIS_REPO) берёт плагины там же, где и сборка автора.
        if option_env!("JARVIS_PLUGINS_REPO").is_none() {
            assert_eq!(official_source("weather"), "newfpv/yajarvis-plugin-weather");
            assert!(official_url("index.json").contains("/newfpv/YaJarvis/"));
        }
        let mixed = json!({"plugins": [
            {"id": "chatgpt", "kind": "rust", "name": "ChatGPT"},
            {"id": "openai", "kind": "rust", "name": "OpenAI"},
            {"id": "gemini", "kind": "rust", "name": "Gemini"},
            {"id": "grok", "kind": "rust", "name": "Grok"},
            {"id": "elevenlabs", "kind": "rust", "name": "ElevenLabs"},
            {"id": "weather", "kind": "lua", "name": "Погода", "category": "info"}
        ]});
        let items = official_items(&mixed).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "weather");
    }

    #[tokio::test]
    async fn failed_refresh_keeps_the_last_valid_catalog() {
        let source = Source::default();
        let original = vec![json!({"id":"gemini"})];
        assert_eq!(
            source.get(false, ready(Ok(original.clone()))).await,
            (original.clone(), String::new())
        );
        let (items, error) = source.get(true, ready(Err("offline".into()))).await;
        assert_eq!(items, original);
        assert_eq!(error, "offline");
        let added = vec![json!({"id":"gemini"}), json!({"id":"new-provider"})];
        assert_eq!(
            source.get(true, ready(Ok(added.clone()))).await,
            (added, String::new())
        );
    }

    #[test]
    fn community_id_strips_yajarvis_and_plugin_prefixes() {
        assert_eq!(community_id("yajarvis-plugin-zapret2"), "zapret2");
        assert_eq!(community_id("jarvis-plugin-weather"), "weather");
        assert_eq!(community_id("yajarvis-zapret"), "zapret");
        assert_eq!(community_id("jarvis-radio"), "radio");
        assert_eq!(community_id("MyPlugin"), "myplugin");
    }

    #[test]
    fn parse_release_tag_handles_valid_tags_and_rejects_unreleased_redirects() {
        assert_eq!(
            parse_release_tag("https://github.com/Moby812/yajarvis-plugin-zapret2/releases/tag/v2.0.0"),
            Some("v2.0.0")
        );
        assert_eq!(
            parse_release_tag("https://github.com/a/b/releases/tag/v1.0.0?foo=bar"),
            Some("v1.0.0")
        );
        assert_eq!(
            parse_release_tag("https://github.com/Moby812/yajarvis-plugin-gigachat/releases"),
            None
        );
        assert_eq!(parse_release_tag("https://github.com/a/b/releases/tag/.."), None);
    }

    #[tokio::test]
    async fn community_catalog_reads_past_filtered_repos_and_deduplicates_pages() {
        use axum::extract::{Path, Query};
        use axum::{Json, Router, http::StatusCode, routing::get};
        use std::collections::HashMap;

        async fn search(
            Path(case): Path<String>,
            Query(q): Query<HashMap<String, String>>,
        ) -> Result<Json<Value>, StatusCode> {
            let page = q.get("page").map_or("1", String::as_str);
            let mut items = vec![json!({"full_name":"one/demo", "name":"demo"})];
            match (case.as_str(), page) {
                // Полная выдача на каждой странице. После фильтрации с первой
                // по четвёртую нет кандидатов, на пятой остаётся один.
                ("limit", "1" | "2" | "3" | "4" | "5") => {
                    let mut items = vec![
                        json!({"full_name":"old/repo", "name":"repo", "archived":true}); 100
                    ];
                    if page == "5" {
                        items[99] = json!({"full_name":"last/demo", "name":"demo"});
                    }
                    return Ok(Json(json!({"total_count":501, "items":items})));
                }
                (_, "1") => items.resize(
                    100,
                    json!({"full_name":"old/repo", "name":"repo", "archived":true}),
                ),
                ("ok", "2") => {
                    items[0]["full_name"] = json!("ONE/demo");
                    items.push(json!({"full_name":"two/demo", "name":"demo"}));
                }
                ("partial", "2") => return Ok(Json(json!({"incomplete_results":true,"items":[]}))),
                _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
            }
            let total = if case == "exact" { 100 } else { 102 };
            Ok(Json(json!({"total_count":total, "items":items})))
        }
        // Временный сбой проверки релиза не скрывает репозиторий из поиска.
        let app = Router::new()
            .route("/{case}/search/repositories", get(search))
            .fallback(|| async { StatusCode::SERVICE_UNAVAILABLE });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let exact = fetch_community_from(&format!("{base}/exact"), &base, "armv7").await;
        assert_eq!(exact.unwrap().len(), 1);

        // Преждевременная остановка потеряет last/demo, шестой запрос вернёт 503.
        let limit = fetch_community_from(&format!("{base}/limit"), &base, "armv7").await.unwrap();
        assert_eq!(limit.len(), 1);
        assert_eq!(limit[0]["repo"], "last/demo");

        let source = Source::default();
        let api = format!("{base}/ok");
        let (items, error) = source
            .get(true, fetch_community_from(&api, &base, "armv7"))
            .await;
        assert!(error.is_empty(), "{error}");
        let repos: Vec<_> = items
            .iter()
            .filter_map(|item| item["repo"].as_str())
            .collect();
        assert_eq!(repos, ["one/demo", "two/demo"]);

        for case in ["offline", "partial"] {
            let api = format!("{base}/{case}");
            let (cached, error) = source
                .get(true, fetch_community_from(&api, &base, "armv7"))
                .await;
            assert!(!error.is_empty());
            assert_eq!(cached, items);
        }
        server.abort();
    }

    #[tokio::test]
    async fn community_catalog_filters_unreleased_and_incompatible_repos() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let search_body = json!({
            "items": [
                {
                    "full_name": "alice/yajarvis-plugin-arm64only",
                    "name": "yajarvis-plugin-arm64only",
                    "description": "arm64 plugin",
                    "owner": {"login": "alice"},
                    "stargazers_count": 10,
                    "pushed_at": "2026-12-01T00:00:00Z",
                    "html_url": format!("{base}/alice/yajarvis-plugin-arm64only"),
                    "topics": ["yajarvis-plugin", "yajarvis-assistant"],
                    "archived": false
                },
                {
                    "full_name": "bob/yajarvis-plugin-lua",
                    "name": "yajarvis-plugin-lua",
                    "description": "lua plugin",
                    "owner": {"login": "bob"},
                    "stargazers_count": 8,
                    "pushed_at": "2026-12-01T00:00:00Z",
                    "html_url": format!("{base}/bob/yajarvis-plugin-lua"),
                    "topics": ["yajarvis-plugin", "yajarvis-info"],
                    "archived": false
                },
                {
                    "full_name": "moby/yajarvis-plugin-gigachat",
                    "name": "yajarvis-plugin-gigachat",
                    "description": "no release yet",
                    "owner": {"login": "moby"},
                    "stargazers_count": 5,
                    "pushed_at": "2026-12-01T00:00:00Z",
                    "html_url": format!("{base}/moby/yajarvis-plugin-gigachat"),
                    "topics": ["yajarvis-plugin", "yajarvis-assistant"],
                    "archived": false
                },
                {
                    "full_name": "carol/yajarvis-plugin-emptyrel",
                    "name": "yajarvis-plugin-emptyrel",
                    "description": "release without zip assets",
                    "owner": {"login": "carol"},
                    "stargazers_count": 3,
                    "pushed_at": "2026-12-01T00:00:00Z",
                    "html_url": format!("{base}/carol/yajarvis-plugin-emptyrel"),
                    "topics": ["yajarvis-plugin"],
                    "archived": false
                },
                {
                    "full_name": "dave/yajarvis-plugin-flaky",
                    "name": "yajarvis-plugin-flaky",
                    "description": "transient 503",
                    "owner": {"login": "dave"},
                    "stargazers_count": 1,
                    "pushed_at": "2026-12-01T00:00:00Z",
                    "html_url": format!("{base}/dave/yajarvis-plugin-flaky"),
                    "topics": ["yajarvis-plugin"],
                    "archived": false
                }
            ]
        })
        .to_string();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let body = search_body.clone();
                let base_url = format!("http://{addr}");
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let _method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("/");

                    let reply = if path.starts_with("/search/repositories") {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if path == "/alice/yajarvis-plugin-arm64only/releases/latest" {
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: {base_url}/alice/yajarvis-plugin-arm64only/releases/tag/v1.0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                    } else if path == "/alice/yajarvis-plugin-arm64only/releases/download/v1.0/jarvis-plugin-arm64.zip" {
                        "HTTP/1.1 302 Found\r\nLocation: https://cdn.example/arm64.zip\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else if path == "/alice/yajarvis-plugin-arm64only/raw/refs/tags/v1.0/plugin/plugin.json" {
                        let manifest = json!({"id": "arm64only", "name": "Пульт для телевизора"}).to_string();
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{manifest}", manifest.len())
                    } else if path == "/bob/yajarvis-plugin-lua/releases/latest" {
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: {base_url}/bob/yajarvis-plugin-lua/releases/tag/v1.2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                    } else if path == "/bob/yajarvis-plugin-lua/releases/download/v1.2/jarvis-plugin.zip" {
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: {base_url}/cdn/lua.zip\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                    } else if path == "/cdn/lua.zip" {
                        "HTTP/1.1 200 OK\r\nContent-Length: 54321\r\nConnection: close\r\n\r\n".to_string()
                    } else if path == "/bob/yajarvis-plugin-lua/raw/refs/tags/v1.2/plugin.json" {
                        let manifest = json!({"id": "lua", "name": "Проверка каталога", "version":"1.2.0"}).to_string();
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{manifest}", manifest.len())
                    } else if path == "/moby/yajarvis-plugin-gigachat/releases/latest" {
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: {base_url}/moby/yajarvis-plugin-gigachat/releases\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                    } else if path == "/carol/yajarvis-plugin-emptyrel/releases/latest" {
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: {base_url}/carol/yajarvis-plugin-emptyrel/releases/tag/v0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                    } else if path == "/dave/yajarvis-plugin-flaky/releases/latest" {
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });

        let arm64 = fetch_community_from(&base, &base, "arm64").await.unwrap();
        let arm64_ids: Vec<_> = arm64.iter().filter_map(|x| x["id"].as_str()).collect();
        assert_eq!(arm64_ids, vec!["arm64only", "lua", "flaky"]);
        assert_eq!(arm64[0]["name"], "Пульт для телевизора");
        assert_eq!(arm64[1]["name"], "Проверка каталога");
        assert_eq!(arm64[2]["name"], "yajarvis-plugin-flaky");
        assert_eq!(arm64[1]["version"], "1.2.0");
        assert_eq!(arm64[1]["size"], 54321);
        assert_eq!(arm64[0]["release_tag"], "v1.0");
        assert!(arm64[2].get("version").is_none());

        let armv7 = fetch_community_from(&base, &base, "armv7").await.unwrap();
        let armv7_ids: Vec<_> = armv7.iter().filter_map(|x| x["id"].as_str()).collect();
        assert_eq!(armv7_ids, vec!["lua", "flaky"]);

        server.abort();
    }
}
