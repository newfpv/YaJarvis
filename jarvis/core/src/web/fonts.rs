//! Шрифт панели: свой файл хранится на колонке, шрифт Google Fonts — только по названию,
//! сам файл браузер берёт у Google.
use super::{App, Tree, bad, panel::{self, slugify_id, valid_id}, reply};
use crate::settings::{rand_hex, read_tree, write_atomic};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path as FsPath, PathBuf},
};

/// Файлы приходят внутри JSON в base64, поэтому тело на треть больше самих шрифтов.
pub const UPLOAD_MAX: usize = 6 << 20;
const FONT_MAX: usize = 4 << 20;
const FACES_MAX: usize = 8;
const FONTS_MAX: usize = 20;
/// Выбор «всегда стандартный»; пустой выбор значит «как в теме».
const STANDARD: &str = "standard";
const OWN: &str = "file:";
const FALLBACK: &str = "Manrope, system-ui, -apple-system, \"Segoe UI\", Roboto, sans-serif";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Face {
    file: String,
    /// Одно начертание («700») или границы изменяемого шрифта («100 900»).
    weight: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Font {
    #[serde(default)]
    id: String,
    name: String,
    faces: Vec<Face>,
}

fn root(data_dir: &FsPath) -> PathBuf {
    data_dir.join("panel").join("fonts")
}

fn read(data_dir: &FsPath, id: &str) -> Option<Font> {
    if !valid_id(id) {
        return None;
    }
    let mut font: Font = read_tree(&fs::read(root(data_dir).join(id).join("font.json")).ok()?)?;
    font.id = id.to_string();
    font.faces.retain(|f| valid_file(&f.file) && valid_weight(&f.weight));
    Some(font)
}

fn list(data_dir: &FsPath) -> Vec<Font> {
    let Ok(entries) = fs::read_dir(root(data_dir)) else { return Vec::new() };
    let mut fonts: Vec<_> = entries.flatten().filter_map(|e| read(data_dir, e.file_name().to_str()?)).collect();
    fonts.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    fonts
}

fn valid_file(name: &str) -> bool {
    name.len() <= 40
        && name.split_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && mime(ext).is_some()
        })
}

fn mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => return None,
    })
}

fn valid_weight(weight: &str) -> bool {
    let parts: Vec<_> = weight.split(' ').map(|p| p.parse::<u16>().ok().filter(|n| (1..=1000).contains(n))).collect();
    match parts[..] {
        [Some(_)] => true,
        [Some(from), Some(to)] => from < to,
        _ => false,
    }
}

fn font_ext(bytes: &[u8]) -> Option<&'static str> {
    match bytes.get(..4)? {
        b"wOF2" => Some("woff2"),
        b"wOFF" => Some("woff"),
        b"OTTO" => Some("otf"),
        [0, 1, 0, 0] | b"true" => Some("ttf"),
        _ => None,
    }
}

/// Название шрифта Google Fonts: в нём бывают только буквы, цифры и пробелы.
fn google_name(font: &str) -> bool {
    (2..=40).contains(&font.len())
        && font != STANDARD
        && font.starts_with(|c: char| c.is_ascii_alphabetic())
        && font.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ')
}

/// Шрифт, который можно записать в тему: пусто, название Google Fonts или свой файл.
pub(super) fn valid(data_dir: &FsPath, font: &str) -> bool {
    font.is_empty() || font.strip_prefix(OWN).map_or_else(|| google_name(font), |id| read(data_dir, id).is_some())
}

/// Часть стилей темы. Название шрифта Google панель подключает отдельной ссылкой (panelTheme.js):
/// медленный ответ Google не должен задерживать саму тему.
pub(super) fn css(data_dir: &FsPath, font: &str) -> String {
    if let Some(id) = font.strip_prefix(OWN) {
        let Some(own) = read(data_dir, id).filter(|f| !f.faces.is_empty()) else { return String::new() };
        let mut out = String::new();
        for face in &own.faces {
            out.push_str(&format!(
                "@font-face {{ font-family: \"own-{id}\"; src: url('/api/panel/fonts/{id}/{}'); font-weight: {}; font-display: swap; }}\n",
                face.file, face.weight
            ));
        }
        return out + &format!("html:root {{ --sans: \"own-{id}\", {FALLBACK}; }}\n");
    }
    if !google_name(font) {
        return String::new();
    }
    format!("html:root {{ --sans: \"{font}\", {FALLBACK}; --google-font: {font}; }}\n")
}

/// Шрифт, который сейчас нужен панели: свой выбор важнее темы.
pub(super) fn resolve<'a>(choice: &'a str, theme: &'a str) -> &'a str {
    match choice {
        "" => theme,
        STANDARD => "",
        other => other,
    }
}

#[derive(Deserialize)]
struct NewFace {
    weight: String,
    data: String,
}

#[derive(Deserialize)]
pub struct NewFont {
    #[serde(default)]
    name: String,
    faces: Vec<NewFace>,
}

fn save(data_dir: &FsPath, req: &NewFont, fallback: &str) -> Result<Font, String> {
    if req.faces.is_empty() || req.faces.len() > FACES_MAX {
        return Err("Выберите от одного до восьми файлов шрифта".into());
    }
    let mut files = Vec::new();
    let mut total = 0;
    for face in &req.faces {
        let bytes = BASE64.decode(&face.data).map_err(|_| "Файл шрифта повреждён".to_string())?;
        let ext = font_ext(&bytes).ok_or("Это не шрифт: нужен WOFF2, WOFF, TTF или OTF")?;
        if !valid_weight(&face.weight) {
            return Err("Неверная жирность шрифта".into());
        }
        total += bytes.len();
        files.push((ext, face.weight.clone(), bytes));
    }
    if total > FONT_MAX {
        return Err("Шрифт больше 4 МБ".into());
    }
    let clean = |raw: &str| raw.chars().filter(|c| !c.is_control()).take(60).collect::<String>().trim().to_string();
    let name = [clean(&req.name), clean(fallback)].into_iter().find(|n| !n.is_empty()).unwrap_or_else(|| "Свой шрифт".into());
    let fonts = list(data_dir);
    if let Some(same) = fonts.iter().find(|f| {
        f.name == name
            && f.faces.len() == files.len()
            && f.faces.iter().zip(&files).all(|(a, b)| a.weight == b.1 && fs::read(root(data_dir).join(&f.id).join(&a.file)).is_ok_and(|x| x == b.2))
    }) {
        return Ok(same.clone());
    }
    if fonts.len() >= FONTS_MAX {
        return Err("Своих шрифтов уже двадцать, сначала удалите ненужные".into());
    }
    let base = slugify_id(&name);
    let short: String = base.chars().take(28).collect();
    let id = std::iter::once(base.clone())
        .chain((2..100).map(|n| format!("{}-{n}", short.trim_end_matches('-'))))
        .find(|id| !matches!(id.as_str(), "active") && !root(data_dir).join(id).exists())
        .ok_or("Не удалось назвать шрифт")?;
    let dir = root(data_dir).join(&id);
    let stamp = rand_hex(3); // новое имя файла: старый шрифт мог остаться в памяти браузера
    let store = || -> Result<Font, String> {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut faces = Vec::new();
        for (n, (ext, weight, bytes)) in files.iter().enumerate() {
            let file = format!("{stamp}-{n}.{ext}");
            write_atomic(&dir.join(&file), bytes, 0o644).map_err(|e| e.to_string())?;
            faces.push(Face { file, weight: weight.clone() });
        }
        let font = Font { id: id.clone(), name, faces };
        let meta = serde_json::to_vec(&font).map_err(|e| e.to_string())?;
        write_atomic(&dir.join("font.json"), &meta, 0o644).map_err(|e| e.to_string())?;
        Ok(font)
    };
    store().inspect_err(|_| {
        let _ = fs::remove_dir_all(&dir);
    })
}

/// Свой шрифт темы для файла экспорта.
pub(super) fn embedded(data_dir: &FsPath, font: &str) -> Option<Value> {
    let own = read(data_dir, font.strip_prefix(OWN)?)?;
    let faces: Vec<_> = own
        .faces
        .iter()
        .filter_map(|f| {
            let bytes = fs::read(root(data_dir).join(&own.id).join(&f.file)).ok()?;
            Some(json!({ "weight": f.weight, "data": BASE64.encode(bytes) }))
        })
        .collect();
    Some(json!({ "name": own.name, "faces": faces }))
}

/// Шрифт из файла темы: свой файл сохраняет на колонке, название Google просто проверяет.
pub(super) fn install_embedded(data_dir: &FsPath, name: &str, file: &Value, theme: &str) -> Result<String, String> {
    if file.is_null() {
        return Ok(if google_name(name) { name.to_string() } else { String::new() });
    }
    let req: NewFont = serde_json::from_value(file.clone()).map_err(|_| "неверное описание".to_string())?;
    save(data_dir, &req, theme).map(|f| format!("{OWN}{}", f.id))
}

fn summary(font: &Font) -> Value {
    json!({ "id": font.id, "name": font.name, "weights": font.faces.iter().map(|f| &f.weight).collect::<Vec<_>>() })
}

/// Новый номер темы заставляет открытые панели перечитать стили.
fn choose(app: &App, font: &str) -> u64 {
    let mut rev = 0;
    let _ = app.store.update(|s| {
        s.panel.font = font.to_string();
        s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
        rev = s.panel.theme.revision;
        Ok::<(), std::io::Error>(())
    });
    rev
}

pub async fn fonts_list(State(app): State<App>) -> Response {
    let (choice, theme) = app.store.with(|s| (s.panel.font.clone(), s.panel.theme.active.clone()));
    let (name, font) = panel::theme_font(&app.data_dir, &theme);
    let fonts: Vec<_> = list(&app.data_dir).iter().map(summary).collect();
    reply(StatusCode::OK, json!({ "active": choice, "theme": { "name": name, "font": font }, "fonts": fonts }))
}

pub async fn font_add(State(app): State<App>, Tree(req): Tree<NewFont>) -> Response {
    match save(&app.data_dir, &req, "") {
        Ok(font) => {
            let revision = choose(&app, &format!("{OWN}{}", font.id));
            reply(StatusCode::OK, json!({ "ok": true, "font": summary(&font), "revision": revision }))
        }
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
pub struct ChooseReq {
    #[serde(default)]
    font: String,
}

pub async fn font_choose(State(app): State<App>, Tree(req): Tree<ChooseReq>) -> Response {
    if req.font != STANDARD && !valid(&app.data_dir, &req.font) {
        return bad("Шрифт не найден");
    }
    let revision = choose(&app, &req.font);
    reply(StatusCode::OK, json!({ "ok": true, "revision": revision }))
}

pub async fn font_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    if read(&app.data_dir, &id).is_none() {
        return bad("Шрифт не найден");
    }
    if let Err(e) = fs::remove_dir_all(root(&app.data_dir).join(&id)) {
        return bad(format!("Не удалось удалить шрифт: {e}"));
    }
    let choice = app.store.with(|s| s.panel.font.clone());
    let revision = choose(&app, if choice == format!("{OWN}{id}") { "" } else { &choice });
    reply(StatusCode::OK, json!({ "ok": true, "revision": revision }))
}

pub async fn font_file(State(app): State<App>, Path((id, file)): Path<(String, String)>) -> Response {
    let known = read(&app.data_dir, &id).is_some_and(|f| f.faces.iter().any(|x| x.file == file));
    let kind = file.rsplit('.').next().and_then(mime);
    let (true, Some(kind), Ok(bytes)) = (known, kind, fs::read(root(&app.data_dir).join(&id).join(&file))) else {
        return super::empty(StatusCode::NOT_FOUND);
    };
    Response::builder()
        .header(header::CONTENT_TYPE, kind)
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_font(name: &str, faces: &[(&str, &[u8])]) -> NewFont {
        NewFont {
            name: name.into(),
            faces: faces.iter().map(|(w, d)| NewFace { weight: w.to_string(), data: BASE64.encode(d) }).collect(),
        }
    }

    #[test]
    fn own_font_is_stored_served_and_exported() {
        let dir = std::env::temp_dir().join(format!("jarvis-fonts-{}", rand_hex(4)));
        let font = save(&dir, &new_font("Мой Шрифт", &[("400", b"wOF2regular"), ("700", b"\0\x01\0\0bold")]), "").unwrap();
        assert_eq!(font.faces.iter().map(|f| f.weight.as_str()).collect::<Vec<_>>(), ["400", "700"]);
        assert!(font.faces[0].file.ends_with(".woff2") && font.faces[1].file.ends_with(".ttf"));
        let choice = format!("file:{}", font.id);
        assert!(valid(&dir, &choice) && !valid(&dir, "file:../x") && !valid(&dir, "file:none"));
        let css = css(&dir, &choice);
        assert_eq!(css.matches("@font-face").count(), 2);
        assert!(css.contains("font-weight: 700") && css.contains(&format!("--sans: \"own-{}\", Manrope", font.id)));
        // Тот же шрифт из файла темы второй раз не сохраняем.
        let file = embedded(&dir, &choice).unwrap();
        assert_eq!(install_embedded(&dir, "", &file, "Тема").unwrap(), choice);
        assert_eq!(list(&dir).len(), 1);
        assert!(save(&dir, &new_font("x", &[("400", b"<html>")]), "").is_err());
        assert!(save(&dir, &new_font("x", &[("400; } body {", b"wOF2")]), "").is_err());
        assert!(save(&dir, &new_font("x", &[]), "").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn google_font_is_only_a_name() {
        let dir = std::env::temp_dir();
        let css = css(&dir, "Exo 2");
        assert!(css.contains("--sans: \"Exo 2\", Manrope") && css.contains("--google-font: Exo 2;") && !css.contains("url("));
        for bad in ["standard", "x", "Rubik\"; }", "url(x)", "2 Exo", "Шрифт"] {
            assert!(!valid(&dir, bad), "{bad}");
            assert_eq!(super::css(&dir, bad), "", "{bad}");
        }
        assert_eq!(install_embedded(&dir, "Rubik", &Value::Null, "").unwrap(), "Rubik");
        assert_eq!(install_embedded(&dir, "file:x", &Value::Null, "").unwrap(), "");
        assert_eq!((resolve("", "Rubik"), resolve("standard", "Rubik"), resolve("Inter", "Rubik")), ("Rubik", "", "Inter"));
    }
}
