//! Кастомные темы панели (JSON/CSS/ZIP + обои), раскладка виджетов главной, заметки и погода.
use super::{App, Tree, bad, fonts, icon_packs, reply, theme_style::ThemeStyle};
use crate::settings::{HomeLayoutSettings, rand_hex, read_tree, write_atomic};
use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Cursor, Read, Write},
    path::{Path as FsPath, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// С запасом на base64: обои до 3 МБ и шрифт до 4 МБ внутри `.json` занимают 9,4 МБ.
pub const THEME_ZIP_MAX: usize = 10 << 20;
pub const THEME_BG_MAX: usize = 3 << 20;
const CUSTOM_CSS_MAX: usize = 64 * 1024;
const NOTES_MAX: usize = 100;
const NOTES_TEXT_MAX: usize = 500;
const MAX_WIDGETS: usize = 32;
const MAX_WIDGET_ROW: u8 = 120;

pub const ALLOWED_VARS: &[&str] = &[
    "--bg0",
    "--bg",
    "--card",
    "--raise",
    "--raise2",
    "--line",
    "--line2",
    "--line3",
    "--soft-line",
    "--soft",
    "--fg",
    "--fg2",
    "--fg3",
    "--ink2",
    "--acc",
    "--acc-ink",
    "--acc-soft",
    "--on-acc",
    "--ok",
    "--ok-soft",
    "--warn",
    "--bad",
    "--bad-soft",
    "--radius",
    "--panel-blur",
    "--bg-opacity",
    "--bg-glow",
    "--side-bg",
    "--chat-bg",
];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeManifest {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author: String,
    pub scheme: String,
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub backdrop_blur: u8,
    #[serde(default = "default_bg_opacity")]
    pub bg_opacity: f32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bg_file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custom_css: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<String>,
    /// Набор иконок темы (`icon_packs.rs`); в файл темы при экспорте кладём сами иконки.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon_pack: String,
    /// Название шрифта Google Fonts или `file:<id>` своего (`fonts.rs`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub font: String,
    /// Рамки, тени, кнопки, фон (`theme_style.rs`).
    #[serde(skip_serializing_if = "is_plain_style")]
    pub style: ThemeStyle,
}

fn is_plain_style(style: &ThemeStyle) -> bool {
    *style == ThemeStyle::default()
}

/// Разобранный файл темы: сама тема, обои, её иконки и свой шрифт.
struct ThemeFile {
    manifest: ThemeManifest,
    bg: Option<(&'static str, Vec<u8>)>,
    icons: Value,
    font: Value,
}

fn default_bg_opacity() -> f32 {
    0.28
}

#[derive(Clone, Debug, Serialize)]
struct BuiltinTheme {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    scheme: &'static str,
    vars: &'static [(&'static str, &'static str)],
}

/// Четыре лёгкие темы прямо в ядре: стандартная, светлая, AMOLED и изумруд. Остальные ставятся из каталога.
const DEFAULT_THEME: BuiltinTheme = BuiltinTheme {
    id: "default",
    name: "Стандартная",
    description: "Стандартная тёмная тема панели YaJarvis.",
    scheme: "dark",
    vars: &[
        ("--bg0", "#121218"),
        ("--bg", "#14141a"),
        ("--card", "#1b1b22"),
        ("--raise", "#25252e"),
        ("--raise2", "#33333d"),
        ("--line", "#303039"),
        ("--line2", "#3a3a46"),
        ("--line3", "#4e4e5c"),
        ("--soft-line", "rgb(255 255 255 / 0.07)"),
        ("--soft", "#1c1c22"),
        ("--fg", "#f7f5f4"),
        ("--fg2", "#b0afb9"),
        ("--fg3", "#9898a5"),
        ("--ink2", "#cfcfd8"),
        ("--acc", "#ff8c43"),
        ("--acc-ink", "#ffb680"),
        ("--acc-soft", "#432d23"),
        ("--on-acc", "#211309"),
        ("--ok", "#4ccf86"),
        ("--ok-soft", "#1c3326"),
        ("--warn", "#e2a336"),
        ("--bad", "#ff8a80"),
        ("--bad-soft", "#3a1f1f"),
        ("--radius", "16px"),
        ("--bg-glow", "rgb(166 84 43 / 0.18)"),
        ("--side-bg", "#15151a"),
        ("--chat-bg", "#15151b"),
    ],
};

/// Встроенная светлая тема и основа для недостающих оттенков других светлых тем.
const LIGHT_BASE: BuiltinTheme = BuiltinTheme {
    id: "light",
    name: "Светлая",
    description: "Спокойная светлая панель с тёплым оранжевым акцентом.",
    scheme: "light",
    vars: &[
        ("--bg0", "#f3f3f5"),
        ("--bg", "#f6f6f8"),
        ("--card", "#ffffff"),
        ("--raise", "#ebebf0"),
        ("--raise2", "#e1e1e8"),
        ("--line", "#dcdce3"),
        ("--line2", "#cdcdd6"),
        ("--line3", "#b5b5c2"),
        ("--soft-line", "rgb(20 20 28 / 0.08)"),
        ("--soft", "#ffffff"),
        ("--fg", "#18181c"),
        ("--fg2", "#555562"),
        ("--fg3", "#636370"),
        ("--ink2", "#2d2d36"),
        ("--acc", "#c74f0e"),
        ("--acc-ink", "#a63f08"),
        ("--acc-soft", "#fff0e6"),
        ("--on-acc", "#ffffff"),
        ("--ok", "#157a3c"),
        ("--ok-soft", "#e6f6ec"),
        ("--warn", "#9c4b07"),
        ("--bad", "#c52222"),
        ("--bad-soft", "#feeceb"),
        ("--radius", "16px"),
        ("--bg-glow", "rgb(199 79 14 / 0.08)"),
        ("--side-bg", "#f6f6f8"),
        ("--chat-bg", "#f0f0f3"),
    ],
};

const OLED_THEME: BuiltinTheme = BuiltinTheme {
    id: "oled",
    name: "AMOLED",
    description: "Чистый чёрный фон: на экранах OLED пиксели полностью выключены.",
    scheme: "dark",
    vars: &[
        ("--bg0", "#000000"),
        ("--bg", "#000000"),
        ("--card", "#0e0e12"),
        ("--raise", "#17171f"),
        ("--raise2", "#22222d"),
        ("--line", "#23232e"),
        ("--line2", "#2f2f3d"),
        ("--line3", "#434357"),
        ("--soft-line", "rgb(255 255 255 / 0.09)"),
        ("--soft", "#0e0e12"),
        ("--fg", "#f5f5f8"),
        ("--fg2", "#a0a0ae"),
        ("--fg3", "#838393"),
        ("--ink2", "#d2d2dc"),
        ("--acc", "#ff8c43"),
        ("--acc-ink", "#ffb680"),
        ("--acc-soft", "#2e1d14"),
        ("--on-acc", "#211309"),
        ("--ok", "#4ccf86"),
        ("--ok-soft", "#13291d"),
        ("--warn", "#e2a336"),
        ("--bad", "#ff8a80"),
        ("--bad-soft", "#331818"),
        ("--radius", "16px"),
        ("--bg-glow", "transparent"),
        ("--side-bg", "#000000"),
        ("--chat-bg", "#050507"),
    ],
};

const EMERALD_THEME: BuiltinTheme = BuiltinTheme {
    id: "emerald",
    name: "Изумруд",
    description: "Графитово-хвойная тёмная панель с мягким изумрудным акцентом.",
    scheme: "dark",
    vars: &[
        ("--bg0", "#0f1412"),
        ("--bg", "#121816"),
        ("--card", "#18201d"),
        ("--raise", "#212c28"),
        ("--raise2", "#2b3833"),
        ("--line", "#2a3632"),
        ("--line2", "#35453f"),
        ("--line3", "#485d56"),
        ("--soft-line", "rgb(225 255 242 / 0.075)"),
        ("--soft", "#18201d"),
        ("--fg", "#f2f7f5"),
        ("--fg2", "#a3b3ad"),
        ("--fg3", "#8b9e97"),
        ("--ink2", "#d0ddd8"),
        ("--acc", "#2bbd7e"),
        ("--acc-ink", "#7ee3b4"),
        ("--acc-soft", "#163327"),
        ("--on-acc", "#061f14"),
        ("--ok", "#3cd48b"),
        ("--ok-soft", "#153325"),
        ("--warn", "#e2a83b"),
        ("--bad", "#ff867d"),
        ("--bad-soft", "#3a1f21"),
        ("--radius", "16px"),
        ("--bg-glow", "rgb(43 189 126 / 0.13)"),
        ("--side-bg", "#121816"),
        ("--chat-bg", "#131917"),
    ],
};

const BUILTIN_THEMES: &[BuiltinTheme] = &[DEFAULT_THEME, LIGHT_BASE, OLED_THEME, EMERALD_THEME];

fn themes_root(data_dir: &FsPath) -> PathBuf {
    data_dir.join("panel").join("themes")
}

fn notes_path(data_dir: &FsPath) -> PathBuf {
    data_dir.join("panel").join("notes.json")
}

pub(super) fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    (2..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub(super) fn is_builtin_id(id: &str) -> bool {
    BUILTIN_THEMES.iter().any(|t| t.id == id)
}

pub(super) fn slugify_id(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.to_lowercase().chars() {
        let mapped = match ch {
            'a'..='z' | '0'..='9' => Some(ch),
            'а' => Some('a'), 'б' => Some('b'), 'в' => Some('v'), 'г' => Some('g'),
            'д' => Some('d'), 'е' | 'ё' => Some('e'), 'ж' => Some('z'), 'з' => Some('z'),
            'и' | 'й' => Some('i'), 'к' => Some('k'), 'л' => Some('l'), 'м' => Some('m'),
            'н' => Some('n'), 'о' => Some('o'), 'п' => Some('p'), 'р' => Some('r'),
            'с' => Some('s'), 'т' => Some('t'), 'у' => Some('u'), 'ф' => Some('f'),
            'х' => Some('h'), 'ц' => Some('c'), 'ч' => Some('c'), 'ш' | 'щ' => Some('s'),
            'ы' => Some('y'), 'э' => Some('e'), 'ю' => Some('u'), 'я' => Some('y'),
            _ => None,
        };
        if let Some(c) = mapped {
            out.push(c);
            last_dash = false;
        } else if !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 26 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if valid_id(&trimmed) && !is_builtin_id(&trimmed) {
        trimmed
    } else {
        format!("theme-{}", rand_hex(3))
    }
}

pub fn valid_css_var_name(name: &str) -> bool {
    ALLOWED_VARS.contains(&name)
}

pub fn valid_css_var_value(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v.len() > 160 {
        return false;
    }
    let low = v.to_ascii_lowercase();
    if [";", "{", "}", "/*", "*/", "\\", "<", ">", "url(", "expression", "javascript:", "@import"]
        .iter()
        .any(|bad| low.contains(bad))
    {
        return false;
    }
    v.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '#' | ' ' | '.' | ',' | '(' | ')' | '%' | '/' | '-' | '+')
    })
}

pub fn sanitize_vars(raw: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
    let mut clean = BTreeMap::new();
    for (k, v) in raw {
        let key = k.trim();
        let val = v.trim();
        if !valid_css_var_name(key) {
            return Err(format!("Недопустимая переменная темы: {key}"));
        }
        if !valid_css_var_value(val) {
            return Err(format!("Недопустимое значение для {key}"));
        }
        clean.insert(key.to_string(), val.to_string());
    }
    Ok(clean)
}

/// Проверяет пользовательский CSS: запрещает внешние импорты, скрипты и внешние URL.
pub fn sanitize_custom_css(raw: &str) -> Result<String, String> {
    if raw.len() > CUSTOM_CSS_MAX {
        return Err("CSS темы превышает 64 КБ".into());
    }
    if raw.contains('\0') {
        return Err("В CSS обнаружен нулевой байт".into());
    }
    let low = raw.to_ascii_lowercase();
    // Обратная черта позволяет записать `url(` кодами символов, а `image-set("…")` и `src(…)` грузят файл без `url(`.
    for forbidden in ["\\", "@import", "@charset", "image-set(", "image(", "src(", "expression(", "behavior:", "-moz-binding", "javascript:", "vbscript:", "</style", "<script"] {
        if low.contains(forbidden) {
            return Err(format!("Запрещённая конструкция в CSS: {forbidden}"));
        }
    }
    // Проверяем все url(...): разрешаем только /api/panel/themes/... или data:image/ (без svg+xml)
    let mut rest = low.as_str();
    while let Some(idx) = rest.find("url(") {
        let after = &rest[idx + 4..];
        let Some(end) = after.find(')') else {
            return Err("Незакрытый url(...) в CSS".into());
        };
        let inner = after[..end].trim().trim_matches(|c| c == '\'' || c == '"').trim();
        let ok_local = inner.starts_with("/api/panel/themes/") && !inner.contains("..");
        let ok_data = inner.starts_with("data:image/png;")
            || inner.starts_with("data:image/jpeg;")
            || inner.starts_with("data:image/webp;");
        if !ok_local && !ok_data {
            return Err("В CSS разрешены только локальные url(/api/panel/themes/...) или data:image/(png|jpeg|webp)".into());
        }
        rest = &after[end + 1..];
    }
    Ok(raw.trim().to_string())
}

fn detect_image_ext(bytes: &[u8], hint_name: &str, hint_ct: &str) -> Result<&'static str, String> {
    if bytes.is_empty() || bytes.len() > THEME_BG_MAX {
        return Err("Размер изображения фона должен быть от 1 байта до 3 МБ".into());
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Ok("png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Ok("jpg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok("webp");
    }
    let looks_svg = hint_ct.contains("svg")
        || hint_name.to_ascii_lowercase().ends_with(".svg")
        || std::str::from_utf8(&bytes[..bytes.len().min(256)])
            .is_ok_and(|s| s.to_ascii_lowercase().contains("<svg"));
    if looks_svg {
        let text = std::str::from_utf8(bytes).map_err(|_| "Некорректный UTF-8 в SVG".to_string())?;
        let low = text.to_ascii_lowercase();
        if ["<script", "<foreignobject", "javascript:", "onload=", "onerror=", "onclick="]
            .iter()
            .any(|bad| low.contains(bad))
        {
            return Err("В SVG обнаружены запрещённые элементы".into());
        }
        return Ok("svg");
    }
    Err("Поддерживаются только PNG, JPEG, WebP и безопасный SVG".into())
}

fn bg_mime(file: &str) -> &'static str {
    match file.rsplit('.').next().unwrap_or("") {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// Свободный ID для новой темы: вторая «Моя тема» не должна затереть первую.
fn free_id(data_dir: &FsPath, name: &str) -> String {
    let base = slugify_id(name);
    if !themes_root(data_dir).join(&base).exists() {
        return base;
    }
    (2..100)
        .map(|n| format!("{}-{n}", base.chars().take(28).collect::<String>().trim_end_matches('-')))
        .find(|id| !themes_root(data_dir).join(id).exists())
        .unwrap_or_else(|| format!("theme-{}", rand_hex(3)))
}

/// Название из заголовка: панель шлёт его процентным кодом, заголовки кириллицу не переносят.
fn header_text(headers: &HeaderMap, name: &str) -> String {
    let raw = headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    percent_decode(raw).trim().to_string()
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == b'%')
            .then(|| raw.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn valid_bg_name(name: &str) -> bool {
    !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn read_custom_theme(dir: &FsPath) -> Option<ThemeManifest> {
    let raw = fs::read(dir.join("theme.json")).ok()?;
    let mut t: ThemeManifest = read_tree(&raw)?;
    if !valid_id(&t.id) || is_builtin_id(&t.id) {
        return None;
    }
    if t.scheme != "light" {
        t.scheme = "dark".into();
    }
    t.vars = sanitize_vars(&t.vars).unwrap_or_default();
    t.style.normalize();
    if let Ok(css) = fs::read_to_string(dir.join("custom.css")) {
        t.custom_css = sanitize_custom_css(&css).unwrap_or_default();
    }
    // Файл темы кладёт на диск и восстановление из копии: имя обоев не должно выводить из папки темы.
    if !t.bg_file.is_empty() && (!valid_bg_name(&t.bg_file) || !dir.join(&t.bg_file).is_file()) {
        t.bg_file.clear();
    }
    Some(t)
}

fn list_custom_themes(data_dir: &FsPath) -> Vec<ThemeManifest> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(themes_root(data_dir)) else {
        return out;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if let Some(t) = read_custom_theme(&entry.path()) {
            out.push(t);
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn find_theme(data_dir: &FsPath, id: &str) -> Option<(ThemeManifest, bool)> {
    if let Some(b) = BUILTIN_THEMES.iter().find(|t| t.id == id) {
        let vars = b.vars.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        return Some((
            ThemeManifest {
                id: b.id.to_string(),
                name: b.name.to_string(),
                author: "YaJarvis".into(),
                scheme: b.scheme.to_string(),
                vars,
                backdrop_blur: 0,
                bg_opacity: 0.28,
                bg_file: String::new(),
                custom_css: String::new(),
                screenshots: Vec::new(),
                icon_pack: String::new(),
                font: String::new(),
                style: ThemeStyle::default(),
            },
            true,
        ));
    }
    if !valid_id(id) {
        return None;
    }
    read_custom_theme(&themes_root(data_dir).join(id)).map(|t| (t, false))
}

fn save_custom_theme(
    data_dir: &FsPath,
    mut theme: ThemeManifest,
    bg: Option<(&'static str, &[u8])>,
) -> Result<ThemeManifest, String> {
    if !valid_id(&theme.id) || is_builtin_id(&theme.id) {
        return Err("Некорректный ID темы (2..32 символа, латиница, цифры, дефис, не имя встроенной)".into());
    }
    if theme.name.trim().is_empty() {
        theme.name = theme.id.clone();
    }
    theme.name = theme.name.trim().chars().take(60).collect();
    theme.author = theme.author.trim().chars().take(60).collect();
    theme.scheme = if theme.scheme == "light" { "light".into() } else { "dark".into() };
    theme.vars = sanitize_vars(&theme.vars)?;
    theme.style.normalize();
    theme.backdrop_blur = theme.backdrop_blur.min(40);
    theme.bg_opacity = theme.bg_opacity.clamp(0.05, 1.0);
    if !theme.custom_css.is_empty() {
        theme.custom_css = sanitize_custom_css(&theme.custom_css)?;
    }
    theme.screenshots = sanitize_screenshots(&theme.screenshots);

    let dir = themes_root(data_dir).join(&theme.id);
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать папку темы: {e}"))?;

    if let Some((ext, bytes)) = bg {
        for old in ["bg.png", "bg.jpg", "bg.jpeg", "bg.webp", "bg.svg"] {
            let _ = fs::remove_file(dir.join(old));
        }
        let fname = format!("bg.{ext}");
        write_atomic(&dir.join(&fname), bytes, 0o644).map_err(|e| e.to_string())?;
        theme.bg_file = fname;
    }

    let css_path = dir.join("custom.css");
    if theme.custom_css.is_empty() {
        let _ = fs::remove_file(&css_path);
    } else {
        write_atomic(&css_path, theme.custom_css.as_bytes(), 0o644).map_err(|e| e.to_string())?;
    }

    let mut meta = theme.clone();
    meta.custom_css.clear();
    let json_bytes = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    write_atomic(&dir.join("theme.json"), &json_bytes, 0o644).map_err(|e| e.to_string())?;
    Ok(theme)
}

/// Относительная яркость цвета `#rrggbb` (WCAG). Другие записи цвета не разбираем.
fn hex_luminance(color: &str) -> Option<f64> {
    let hex = color.trim().strip_prefix('#').filter(|h| h.len() == 6)?;
    let channel = |i: usize| {
        let v = f64::from(u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()?) / 255.0;
        Some(if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) })
    };
    Some(0.2126 * channel(0)? + 0.7152 * channel(2)? + 0.0722 * channel(4)?)
}

fn contrast(a: f64, b: f64) -> f64 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Оттенки, которых в теме нет, но которые обязаны следовать за её цветами: иначе у зелёной
/// темы подложки выделений остаются янтарными от стандартной.
fn derived_vars(vars: &BTreeMap<String, String>, is_light: bool) -> Vec<(&'static str, String)> {
    let has = |k: &str| vars.contains_key(k);
    let mix = |a: &str, share: u8, b: &str| format!("color-mix(in srgb, {a} {share}%, {b})");
    let mut out = Vec::new();
    if has("--card") || has("--fg") {
        for (name, share) in [("--raise", 7), ("--raise2", 14), ("--line", 13), ("--line2", 19), ("--line3", 30)] {
            out.push((name, mix("var(--fg)", share, "var(--card)")));
        }
    }
    if has("--fg") {
        out.push(("--soft-line", mix("var(--fg)", 9, "transparent")));
        out.push(("--ink2", mix("var(--fg)", 84, "var(--card)")));
    }
    if has("--fg2") {
        out.push(("--fg3", mix("var(--fg2)", 86, "var(--card)")));
    }
    if let Some(acc) = vars.get("--acc") {
        out.push(("--acc-soft", mix("var(--acc)", 20, "var(--card)")));
        out.push(("--acc-ink", mix("var(--acc)", 62, if is_light { "#000000" } else { "#ffffff" })));
        out.push(("--bg-glow", mix("var(--acc)", 16, "transparent")));
        if let Some(l) = hex_luminance(acc) {
            let dark = "#14100d";
            let on_dark = contrast(l, hex_luminance(dark).unwrap_or(0.0));
            out.push(("--on-acc", if on_dark >= contrast(l, 1.0) { dark } else { "#ffffff" }.to_string()));
        }
    }
    out.retain(|(name, _)| !has(name));
    out
}

fn build_theme_css(data_dir: &FsPath, active_id: &str, overrides: &BTreeMap<String, String>, rev: u64) -> String {
    let id = if active_id.is_empty() { "default" } else { active_id };
    let (mut theme, _) = find_theme(data_dir, id).unwrap_or_else(|| find_theme(data_dir, "default").unwrap());
    if let Ok(clean_ov) = sanitize_vars(overrides) {
        for (k, v) in clean_ov {
            theme.vars.insert(k, v);
        }
    }
    render_theme_css(&theme, rev)
}

fn render_theme_css(theme: &ThemeManifest, rev: u64) -> String {
    let is_light = theme.scheme == "light";
    let base = if is_light { &LIGHT_BASE } else { &DEFAULT_THEME };
    let mut resolved = BTreeMap::<String, String>::new();
    for (k, v) in base.vars {
        resolved.insert((*k).to_string(), (*v).to_string());
    }
    for (k, v) in derived_vars(&theme.vars, is_light) {
        resolved.insert(k.to_string(), v);
    }
    for (k, v) in &theme.vars {
        resolved.insert(k.clone(), v.clone());
    }
    if !theme.vars.contains_key("--side-bg") {
        if let Some(bg) = theme.vars.get("--bg").or_else(|| theme.vars.get("--bg0")) {
            resolved.insert("--side-bg".into(), bg.clone());
        }
    }
    if !theme.vars.contains_key("--chat-bg") {
        if let Some(bg) = theme.vars.get("--bg").or_else(|| theme.vars.get("--bg0")) {
            resolved.insert("--chat-bg".into(), bg.clone());
        }
    }
    if !theme.vars.contains_key("--soft") {
        if let Some(card) = theme.vars.get("--card") {
            resolved.insert("--soft".into(), card.clone());
        }
    }
    if !theme.vars.contains_key("--line2") {
        if let Some(line) = theme.vars.get("--line") {
            resolved.insert("--line2".into(), line.clone());
        }
    }

    let mut css = String::new();
    css.push_str("html:root {\n");
    css.push_str(&format!("  color-scheme: {};\n", theme.scheme));
    css.push_str(if is_light {
        // Группы и поля настроек на светлой странице белые, как карточки, а не темнее фона.
        "  --soft-hi: rgb(255 255 255 / 0.65);\n  --group-bg: var(--card);\n  --field-bg: var(--card);\n"
    } else {
        "  --soft-hi: rgb(255 255 255 / 0.04);\n"
    });
    for (k, v) in &resolved {
        css.push_str(&format!("  {k}: {v};\n"));
    }
    if theme.backdrop_blur > 0 {
        css.push_str(&format!("  --panel-blur: {}px;\n", theme.backdrop_blur));
    }
    css.push_str("}\n");

    if is_light {
        css.push_str(
            "html:root, body {\n  color-scheme: light;\n}\n\
             body::before { opacity: 1; }\n\
             .side .nav a:where(:not(.prof)):hover, .side .navbtn:hover, .side .prof:hover { background: rgb(20 20 28 / 0.05); color: var(--fg); }\n\
             .side .nav a.on { background: color-mix(in srgb, var(--acc) 13%, transparent); color: var(--acc-ink); }\n\
             .card, .sec, .np, .kpi, .tg, .dashboard :is(.card, .tg, .kpi), .view[data-route=speaker] .vol-card, .home-logs { background: var(--card); border-color: var(--soft-line); box-shadow: 0 1px 2px rgb(16 16 24 / 0.04), 0 4px 14px rgb(16 16 24 / 0.03); }\n\
             .device-status { background: var(--card); border-color: var(--soft-line); color: var(--ink2); box-shadow: 0 1px 2px rgb(16 16 24 / 0.04); }\n\
             .tile-icon { background: var(--raise); color: var(--ink2); }\n\
             .dashboard .tg-body, .tg-body { background-color: var(--chat-bg, var(--bg)); background-image: radial-gradient(rgb(15 23 42 / 0.06) 1px, transparent 1px); }\n\
             .b.him { background: var(--raise); color: var(--fg); }\n\
             .b.me { background: color-mix(in srgb, var(--acc) 14%, var(--card)); color: var(--fg); }\n\
             .svc { background: var(--raise); color: var(--fg2); }\n\
             .tg-f input[type=text], .np-form input, input[type=text], input[type=password], input[type=number], input[type=url], input[type=time], input[type=search], textarea { background: var(--card); border-color: var(--line); color: var(--fg); }\n\
             select { background-color: var(--card); border-color: var(--line2); color: var(--fg); }\n\
             select:hover { background-color: var(--raise); }\n\
             .seg, .app .section-pills { background: var(--raise); border-color: var(--soft-line); }\n\
             .seg button.on, .seg-pill, .app .section-pills button.on { background: var(--card); color: var(--fg); box-shadow: 0 1px 3px rgb(15 23 42 / 0.08); }\n\
             .settings-frame.overlay { background: var(--bg); box-shadow: 0 24px 80px rgb(15 23 42 / 0.18); }\n\
             .overlay .preferences { background: var(--bg); }\n\
             .overlay .pref-search { background: var(--card); box-shadow: 0 0 0 11px var(--bg), 0 -6px 0 10px var(--bg); }\n\
             .preferences a { color: var(--fg2); }\n\
             .preferences a.on { color: var(--fg); }\n\
             .panel-tip, .toast { background: var(--card); color: var(--fg); border-color: var(--line); box-shadow: 0 8px 24px rgb(15 23 42 / 0.14); }\n\
             .opt, .voice, .vpn, .nr, .upd, .bg-run, .play-led, .rvp { background: var(--raise); border-color: var(--soft-line); }\n\
             .ring .track { stroke: rgb(15 23 42 / 0.15); }\n",
        );
    }

    if !theme.bg_file.is_empty() {
        if !is_light {
            css.push_str("html:root { --group-bg: color-mix(in srgb, var(--card) 84%, transparent); }\n");
        }
        // Заголовки стоят прямо на обоях.
        css.push_str(".view :is(.ph, .sec-h) { text-shadow: 0 1px 2px var(--bg0), 0 0 12px var(--bg0); }\n");
        let opacity = theme.bg_opacity.clamp(0.05, 1.0);
        css.push_str(&format!(
            "body::before {{\n\
               background-image: url('/api/panel/themes/{}/bg?v={rev}');\n\
               background-position: center;\n\
               {}\n\
               opacity: {opacity:.2};\n\
             }}\n",
            theme.id, theme.style.wallpaper_css()
        ));
    }

    // Размытие видно, только если карточка полупрозрачная; боковое меню размываем только поверх обоев.
    let card_opacity = theme.style.card_opacity.unwrap_or(if theme.backdrop_blur > 0 { 72 } else { 100 });
    if theme.style.card_opacity.is_some() {
        css.push_str(&format!(
            "html:root {{ --group-bg: color-mix(in srgb, var(--card) {card_opacity}%, transparent); }}\n\
             .view :is(.card, .sec, .tg, .kpi, .np), .dashboard :is(.card, .tg, .kpi) {{ background: color-mix(in srgb, var(--card) {card_opacity}%, transparent); }}\n"
        ));
    }
    if theme.backdrop_blur > 0 {
        css.push_str(&format!(
            ".view :is(.card, .sec, .tg, .kpi, .np), .dashboard :is(.card, .tg, .kpi) {{ backdrop-filter: blur({0}px); -webkit-backdrop-filter: blur({0}px); background: color-mix(in srgb, var(--card) {card_opacity}%, transparent); }}\n\
             .dashboard .tg-body, .tg-body {{ background-color: color-mix(in srgb, var(--chat-bg) 45%, transparent); }}\n",
            theme.backdrop_blur
        ));
        if !theme.bg_file.is_empty() {
            css.push_str(&format!(
                ".app .side {{ backdrop-filter: blur({0}px); -webkit-backdrop-filter: blur({0}px); background: color-mix(in srgb, var(--side-bg) 78%, transparent); }}\n",
                theme.backdrop_blur
            ));
        }
    }

    // На главной и в окне настроек у панели свои размеры: без этого скругление темы видно не везде.
    if let Some(radius) = theme.vars.get("--radius").filter(|r| r.as_str() != "16px") {
        css.push_str(&format!(
            "html:root body .app .view[data-route=home], html:root body .settings-frame.overlay {{ --radius: {radius}; }}\n\
             #view#view.settings-list .sec > .sec-b:not(:has(.sec)):not(dialog *) {{ border-radius: min({radius}, 22px); }}\n\
             @media (min-width: 861px) {{ html:root body .settings-frame.overlay {{ border-radius: min(calc({radius} + 4px), 28px); }} }}\n"
        ));
    }
    css.push_str(&theme.style.css(!theme.bg_file.is_empty()));
    if !theme.custom_css.is_empty() {
        css.push('\n');
        css.push_str(&theme.custom_css);
        css.push('\n');
    }
    css
}

pub async fn theme_css(State(app): State<App>) -> Response {
    let (active, overrides, rev, font) = app.store.with(|s| {
        (
            s.panel.theme.active.clone(),
            s.panel.theme.overrides.clone(),
            s.panel.theme.revision,
            s.panel.font.clone(),
        )
    });
    let mut css = build_theme_css(&app.data_dir, &active, &overrides, rev);
    let theme_font = theme_font(&app.data_dir, &active).1;
    css.push_str(&fonts::css(&app.data_dir, fonts::resolve(&font, &theme_font)));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/css; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(css))
        .unwrap()
}

pub async fn theme_bg(State(app): State<App>, Path(id): Path<String>) -> Response {
    if !valid_id(&id) {
        return super::empty(StatusCode::NOT_FOUND);
    }
    let Some((theme, builtin)) = find_theme(&app.data_dir, &id) else {
        return super::empty(StatusCode::NOT_FOUND);
    };
    if builtin || theme.bg_file.is_empty() {
        return super::empty(StatusCode::NOT_FOUND);
    }
    let path = themes_root(&app.data_dir).join(&theme.id).join(&theme.bg_file);
    let Ok(bytes) = fs::read(&path) else {
        return super::empty(StatusCode::NOT_FOUND);
    };
    let mime = bg_mime(&theme.bg_file);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "public, max-age=300");
    if mime == "image/svg+xml" {
        builder = builder.header("content-security-policy", "sandbox");
    }
    builder.body(Body::from(bytes)).unwrap()
}

pub fn sanitize_screenshots(raw: &[String]) -> Vec<String> {
    raw.iter()
        .map(|s| s.trim())
        .filter(|s| {
            s.starts_with("https://")
                && s.len() <= 512
                && !s.contains(' ')
                && !s.contains('"')
                && !s.contains('\'')
                && !s.contains('<')
                && !s.contains('>')
        })
        .take(8)
        .map(str::to_string)
        .collect()
}

fn theme_summary(t: &ThemeManifest, builtin: bool) -> Value {
    let mut v = json!({
        "id": t.id,
        "name": t.name,
        "author": t.author,
        "scheme": t.scheme,
        "builtin": builtin,
        "vars": t.vars,
        "backdrop_blur": t.backdrop_blur,
        "bg_opacity": t.bg_opacity,
        "has_bg": !t.bg_file.is_empty(),
        "bg_url": if t.bg_file.is_empty() { Value::Null } else { json!(format!("/api/panel/themes/{}/bg", t.id)) },
        "has_custom_css": !t.custom_css.is_empty(),
        "custom_css": t.custom_css,
        "screenshots": t.screenshots,
        "icon_pack": t.icon_pack,
        "font": t.font,
        "style": t.style,
    });
    if builtin && let Some(b) = BUILTIN_THEMES.iter().find(|b| b.id == t.id) {
        v["description"] = json!(b.description);
    }
    v
}

/// Название темы и её набор иконок (пусто — стандартные).
pub(super) fn theme_icon_pack(data_dir: &FsPath, id: &str) -> (String, String) {
    find_theme(data_dir, if id.is_empty() { "default" } else { id })
        .map(|(t, _)| (t.name, t.icon_pack))
        .unwrap_or_default()
}

/// Название темы и её шрифт (пусто — стандартный).
pub(super) fn theme_font(data_dir: &FsPath, id: &str) -> (String, String) {
    find_theme(data_dir, if id.is_empty() { "default" } else { id })
        .map(|(t, _)| (t.name, t.font))
        .unwrap_or_default()
}

pub async fn themes_list(State(app): State<App>) -> Response {
    let (active, overrides, revision) = app.store.with(|s| {
        (
            if s.panel.theme.active.is_empty() { "default".into() } else { s.panel.theme.active.clone() },
            s.panel.theme.overrides.clone(),
            s.panel.theme.revision,
        )
    });
    let mut themes = Vec::new();
    for b in BUILTIN_THEMES {
        if let Some((t, _)) = find_theme(&app.data_dir, b.id) {
            themes.push(theme_summary(&t, true));
        }
    }
    for t in list_custom_themes(&app.data_dir) {
        themes.push(theme_summary(&t, false));
    }
    reply(
        StatusCode::OK,
        json!({
            "active": active,
            "revision": revision,
            "overrides": overrides,
            "themes": themes,
        }),
    )
}

#[derive(Deserialize)]
pub struct ActivateThemeReq {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub overrides: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub reset_overrides: bool,
}

pub async fn theme_activate(State(app): State<App>, Tree(req): Tree<ActivateThemeReq>) -> Response {
    if let Some(id) = &req.id {
        if !valid_id(id) || find_theme(&app.data_dir, id).is_none() {
            return bad("Тема не найдена");
        }
    }
    let clean_ov = match &req.overrides {
        Some(ov) => match sanitize_vars(ov) {
            Ok(v) => Some(v),
            Err(e) => return bad(e),
        },
        None => None,
    };
    let mut saved_theme = None;
    let res = app.store.update(|s| {
        if let Some(id) = &req.id {
            s.panel.theme.active = id.clone();
        }
        if req.reset_overrides {
            s.panel.theme.overrides.clear();
        }
        if let Some(ov) = &clean_ov {
            s.panel.theme.overrides = ov.clone();
        }
        s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
        saved_theme = Some(s.panel.theme.clone());
        Ok::<(), std::io::Error>(())
    });
    match res {
        Ok::<(), std::io::Error>(()) => reply(StatusCode::OK, json!({ "ok": true, "theme": saved_theme })),
        Err(e) => bad(e.to_string()),
    }
}

#[derive(Deserialize)]
pub struct SaveThemeReq {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default = "default_dark")]
    pub scheme: String,
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub backdrop_blur: u8,
    #[serde(default = "default_bg_opacity")]
    pub bg_opacity: f32,
    #[serde(default)]
    pub custom_css: String,
    #[serde(default)]
    pub icon_pack: String,
    #[serde(default)]
    pub font: String,
    /// Нет — оставить прежнее: старая вкладка о нём не знает.
    #[serde(default)]
    pub style: Option<ThemeStyle>,
    #[serde(default = "default_true_val")]
    pub activate: bool,
}

fn default_dark() -> String { "dark".into() }
fn default_true_val() -> bool { true }

pub async fn theme_save(State(app): State<App>, Tree(req): Tree<SaveThemeReq>) -> Response {
    let id = if req.id.trim().is_empty() || is_builtin_id(req.id.trim()) {
        free_id(&app.data_dir, &req.name)
    } else {
        req.id.trim().to_string()
    };
    if !req.icon_pack.is_empty() && !icon_packs::exists(&app.data_dir, &req.icon_pack) {
        return bad("Набор иконок не найден");
    }
    if !fonts::valid(&app.data_dir, &req.font) {
        return bad("Шрифт не найден");
    }
    let prev_theme = find_theme(&app.data_dir, &id)
        .filter(|(_, builtin)| !*builtin)
        .map(|(t, _)| t);
    let prev_bg = prev_theme.as_ref().map(|t| t.bg_file.clone()).unwrap_or_default();
    let (prev_shots, prev_author, prev_style) = prev_theme.map(|t| (t.screenshots, t.author, t.style)).unwrap_or_default();

    let manifest = ThemeManifest {
        id: id.clone(),
        name: req.name,
        author: prev_author,
        scheme: req.scheme,
        vars: req.vars,
        backdrop_blur: req.backdrop_blur,
        bg_opacity: req.bg_opacity,
        bg_file: prev_bg,
        custom_css: req.custom_css,
        screenshots: prev_shots,
        icon_pack: req.icon_pack,
        font: req.font,
        style: req.style.unwrap_or(prev_style),
    };
    let saved = match save_custom_theme(&app.data_dir, manifest, None) {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    let mut revision = app.store.with(|s| s.panel.theme.revision);
    if req.activate {
        let _ = app.store.update(|s| {
            s.panel.theme.active = saved.id.clone();
            s.panel.theme.overrides.clear();
            s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
            revision = s.panel.theme.revision;
            Ok::<(), std::io::Error>(())
        });
    }
    reply(
        StatusCode::OK,
        json!({ "ok": true, "theme": theme_summary(&saved, false), "revision": revision }),
    )
}

/// Стили несохранённой темы: редактор примеряет их прямо на панели.
pub async fn theme_preview(State(app): State<App>, Tree(req): Tree<SaveThemeReq>) -> Response {
    let vars = match sanitize_vars(&req.vars) {
        Ok(vars) => vars,
        Err(e) => return bad(e),
    };
    let custom_css = match sanitize_custom_css(&req.custom_css) {
        Ok(css) => css,
        Err(e) => return bad(e),
    };
    let mut style = req.style.unwrap_or_default();
    style.normalize();
    let id = req.id.trim();
    let theme = ThemeManifest {
        id: id.to_string(),
        scheme: if req.scheme == "light" { "light".into() } else { "dark".into() },
        vars,
        backdrop_blur: req.backdrop_blur.min(40),
        bg_opacity: req.bg_opacity,
        bg_file: find_theme(&app.data_dir, id).map(|(t, _)| t.bg_file).unwrap_or_default(),
        custom_css,
        style,
        ..Default::default()
    };
    let (rev, own_font) = app.store.with(|s| (s.panel.theme.revision, s.panel.font.clone()));
    let mut css = render_theme_css(&theme, rev);
    if fonts::valid(&app.data_dir, &req.font) {
        css.push_str(&fonts::css(&app.data_dir, fonts::resolve(&own_font, &req.font)));
    }
    reply(StatusCode::OK, json!({ "css": css }))
}

pub(super) fn valid_theme_id(id: &str) -> bool {
    valid_id(id)
}

pub(super) fn slugify_theme_id(raw: &str) -> String {
    slugify_id(raw)
}

/// Откуда взялась тема. Стили из чужого репозитория панель не подключает: они могут подменить надписи
/// и спрятать кнопки. Цвета, обои, шрифт и иконки от этого не страдают.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ThemeOrigin {
    Owner,
    Community,
}

fn drop_foreign_css(theme: &mut ThemeManifest, origin: ThemeOrigin) -> Option<String> {
    let foreign = origin == ThemeOrigin::Community && !theme.custom_css.is_empty();
    foreign.then(|| {
        theme.custom_css.clear();
        "Стили CSS из темы сообщества не подключены: цвета, обои, шрифт и иконки на месте".into()
    })
}

pub(super) fn install_theme_bytes(
    app: &App,
    bytes: &[u8],
    hint_name: &str,
    activate: bool,
    origin: ThemeOrigin,
) -> Result<Value, String> {
    if bytes.is_empty() || bytes.len() > THEME_ZIP_MAX {
        return Err("Файл темы пустой или больше 10 МБ".into());
    }
    let ThemeFile { mut manifest, bg, icons, font } = if bytes.starts_with(b"PK\x03\x04") {
        parse_theme_zip(bytes, hint_name)?
    } else if bytes.iter().copied().find(|b| !b.is_ascii_whitespace()) == Some(b'{') {
        parse_theme_json(bytes, hint_name)?
    } else {
        let css = std::str::from_utf8(bytes).map_err(|_| "Файл CSS должен быть в UTF-8".to_string())?;
        let clean = sanitize_custom_css(css)?;
        let scheme = if clean.to_ascii_lowercase().contains("color-scheme: light")
            || clean.to_ascii_lowercase().contains("color-scheme:light")
        {
            "light".into()
        } else {
            "dark".into()
        };
        let manifest = ThemeManifest {
            id: slugify_id(hint_name),
            name: hint_name.to_string(),
            scheme,
            bg_opacity: 0.28,
            custom_css: clean,
            ..Default::default()
        };
        ThemeFile { manifest, bg: None, icons: Value::Null, font: Value::Null }
    };
    // Плохие иконки или шрифт не повод отказываться от темы: ставим её без них и говорим почему.
    let mut warnings: Vec<String> = drop_foreign_css(&mut manifest, origin).into_iter().collect();
    let css_skipped = !warnings.is_empty();
    match icon_packs::install_embedded(&app.data_dir, &icons, &manifest.name) {
        Ok(id) => manifest.icon_pack = id,
        Err(e) => warnings.push(format!("Иконки темы не загрузились: {e}")),
    }
    let wanted = std::mem::take(&mut manifest.font);
    match fonts::install_embedded(&app.data_dir, &wanted, &font, &manifest.name) {
        Ok(font) => manifest.font = font,
        Err(e) => warnings.push(format!("Шрифт темы не загрузился: {e}")),
    }
    let bg_ref = bg.as_ref().map(|(ext, b)| (*ext, b.as_slice()));
    let saved = save_custom_theme(&app.data_dir, manifest, bg_ref)?;
    let mut revision = app.store.with(|s| s.panel.theme.revision);
    if activate {
        let _ = app.store.update(|s| {
            s.panel.theme.active = saved.id.clone();
            s.panel.theme.overrides.clear();
            s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
            revision = s.panel.theme.revision;
            Ok::<(), std::io::Error>(())
        });
    }
    Ok(json!({ "ok": true, "theme": theme_summary(&saved, false), "revision": revision, "warning": warnings.join(". "), "css_skipped": css_skipped }))
}

#[derive(Deserialize)]
pub struct ImportQuery {
    #[serde(default)]
    pub activate: Option<bool>,
}

pub async fn theme_import(
    State(app): State<App>,
    Query(query): Query<ImportQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.is_empty() || body.len() > THEME_ZIP_MAX {
        return bad("Файл темы пустой или больше 10 МБ");
    }
    let activate = query.activate.unwrap_or(true);
    let hint_name = Some(header_text(&headers, "x-theme-name"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Импортированная тема".into());

    match install_theme_bytes(&app, &body, &hint_name, activate, ThemeOrigin::Owner) {
        Ok(resp) => reply(StatusCode::OK, resp),
        Err(e) => bad(e),
    }
}

fn parse_theme_json(bytes: &[u8], fallback_name: &str) -> Result<ThemeFile, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| format!("Неверный JSON темы: {e}"))?;
    let name = v["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();
    let raw_id = v["id"].as_str().map(str::trim).unwrap_or("");
    let id = if valid_id(raw_id) && !is_builtin_id(raw_id) {
        raw_id.to_string()
    } else {
        slugify_id(&name)
    };
    let vars: BTreeMap<String, String> = if v["vars"].is_object() {
        serde_json::from_value(v["vars"].clone()).map_err(|e| format!("Неверные vars: {e}"))?
    } else {
        BTreeMap::new()
    };
    let bg = if let Some(b64) = v["bg_base64"].as_str().filter(|s| !s.is_empty()) {
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|_| "Неверный base64 фона".to_string())?;
        let ext = detect_image_ext(&decoded, v["bg_file"].as_str().unwrap_or(""), "")?;
        Some((ext, decoded))
    } else {
        None
    };
    let manifest = ThemeManifest {
        id,
        name,
        author: v["author"].as_str().unwrap_or("").to_string(),
        scheme: v["scheme"].as_str().unwrap_or("dark").to_string(),
        vars,
        backdrop_blur: v["backdrop_blur"].as_u64().unwrap_or(0).min(40) as u8,
        bg_opacity: v["bg_opacity"].as_f64().unwrap_or(0.28) as f32,
        bg_file: String::new(),
        custom_css: v["custom_css"].as_str().unwrap_or("").to_string(),
        screenshots: v["screenshots"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        icon_pack: String::new(),
        font: v["font"].as_str().unwrap_or("").to_string(),
        style: ThemeStyle::from_json(&v["style"]),
    };
    Ok(ThemeFile { manifest, bg, icons: v["icons"].clone(), font: v["font_file"].clone() })
}

fn parse_theme_zip(bytes: &[u8], fallback_name: &str) -> Result<ThemeFile, String> {
    let mut zr = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("Неверный ZIP-архив: {e}"))?;
    if zr.len() > 32 {
        return Err("В архиве темы слишком много файлов".into());
    }
    let mut json_bytes: Option<Vec<u8>> = None;
    let mut css_bytes: Option<Vec<u8>> = None;
    let mut bg_bytes: Option<(&'static str, Vec<u8>)> = None;
    let mut icons = Value::Null;
    let mut font = Value::Null;
    let mut left = THEME_ZIP_MAX;

    for i in 0..zr.len() {
        let mut f = zr.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().replace('\\', "/");
        if f.is_dir() || name.starts_with("__MACOSX") || name.contains("/__MACOSX/") {
            continue;
        }
        if f.is_symlink() || !f.is_file() || name.starts_with('/') || name.split('/').any(|p| p == ".." || p.is_empty() || p == ".") {
            return Err(format!("Недопустимый путь в архиве: {name}"));
        }
        // Размеру из заголовка верить нельзя: крошечный архив может развернуться в гигабайты.
        let mut buf = Vec::new();
        f.by_ref().take(left as u64 + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        left = left.checked_sub(buf.len()).ok_or_else(|| format!("Файл {name} слишком большой"))?;
        let base = name.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        if base == "theme.json" {
            json_bytes = Some(buf);
        } else if base == "theme.css" || base == "custom.css" {
            css_bytes = Some(buf);
        } else if base == "icons.json" {
            icons = serde_json::from_slice(&buf).map_err(|e| format!("Неверный icons.json: {e}"))?;
        } else if base == "font.json" {
            font = serde_json::from_slice(&buf).map_err(|e| format!("Неверный font.json: {e}"))?;
        } else if base.starts_with("background.") || base.starts_with("bg.") {
            let ext = detect_image_ext(&buf, &base, "")?;
            bg_bytes = Some((ext, buf));
        }
    }

    if json_bytes.is_none() && css_bytes.is_none() {
        return Err("В архиве нужен theme.json или theme.css".into());
    }

    let mut manifest = if let Some(jb) = json_bytes {
        let file = parse_theme_json(&jb, fallback_name)?;
        if bg_bytes.is_none() {
            bg_bytes = file.bg;
        }
        if icons.is_null() {
            icons = file.icons;
        }
        if font.is_null() {
            font = file.font;
        }
        file.manifest
    } else {
        ThemeManifest {
            id: slugify_id(fallback_name),
            name: fallback_name.to_string(),
            scheme: "dark".into(),
            ..Default::default()
        }
    };

    if let Some(cb) = css_bytes {
        let s = std::str::from_utf8(&cb).map_err(|_| "theme.css должен быть в UTF-8".to_string())?;
        manifest.custom_css = sanitize_custom_css(s)?;
    }

    Ok(ThemeFile { manifest, bg: bg_bytes, icons, font })
}

#[derive(Deserialize)]
pub struct ExportQuery {
    #[serde(default)]
    pub format: String,
}

/// Тема одним файлом `.json`: вместе с CSS, обоями, иконками и шрифтом — импорт понимает всё это.
fn theme_json(theme: &ThemeManifest, bg: Option<&[u8]>, icons: Option<Value>, font: Option<Value>) -> Vec<u8> {
    let mut out = json!({
        "id": theme.id,
        "name": theme.name,
        "author": theme.author,
        "scheme": theme.scheme,
        "vars": theme.vars,
        "backdrop_blur": theme.backdrop_blur,
        "bg_opacity": theme.bg_opacity,
    });
    if !theme.custom_css.is_empty() {
        out["custom_css"] = theme.custom_css.clone().into();
    }
    if !theme.screenshots.is_empty() {
        out["screenshots"] = json!(theme.screenshots);
    }
    if !is_plain_style(&theme.style) {
        out["style"] = json!(theme.style);
    }
    if let Some(icons) = icons {
        out["icons"] = icons;
    }
    if let Some(font) = font {
        out["font_file"] = font;
    } else if !theme.font.is_empty() {
        out["font"] = theme.font.clone().into();
    }
    if let Some(bytes) = bg {
        use base64::Engine as _;
        out["bg_file"] = theme.bg_file.clone().into();
        out["bg_base64"] = base64::engine::general_purpose::STANDARD.encode(bytes).into();
    }
    serde_json::to_vec_pretty(&out).unwrap_or_default()
}

pub async fn theme_export(
    State(app): State<App>,
    Path(id): Path<String>,
    Query(query): Query<ExportQuery>,
) -> Response {
    let Some((mut theme, builtin)) = find_theme(&app.data_dir, &id) else {
        return bad("Тема не найдена");
    };
    let bg_data = if !builtin && !theme.bg_file.is_empty() {
        fs::read(themes_root(&app.data_dir).join(&theme.id).join(&theme.bg_file)).ok()
    } else {
        None
    };
    let icons = icon_packs::embedded(&app.data_dir, &theme.icon_pack);
    let font = fonts::embedded(&app.data_dir, &theme.font);
    // Номера набора и своего шрифта имеют смысл только на этой колонке, в файл идут они сами.
    theme.icon_pack.clear();
    if theme.font.starts_with("file:") {
        theme.font.clear();
    }
    let as_zip = match query.format.as_str() {
        "zip" => true,
        "json" => false,
        _ => bg_data.is_some() || !theme.custom_css.is_empty(),
    };
    if !as_zip {
        let json = theme_json(&theme, bg_data.as_deref(), icons, font);
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}.theme.json\"", theme.id),
            )
            .body(Body::from(json))
            .unwrap();
    }

    let custom_css = std::mem::take(&mut theme.custom_css);
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let _ = zw.start_file("theme.json", opts);
        let _ = zw.write_all(&serde_json::to_vec_pretty(&theme).unwrap());
        if !custom_css.is_empty() {
            let _ = zw.start_file("theme.css", opts);
            let _ = zw.write_all(custom_css.as_bytes());
        }
        if let Some(icons) = &icons {
            let _ = zw.start_file("icons.json", opts);
            let _ = zw.write_all(&serde_json::to_vec_pretty(icons).unwrap_or_default());
        }
        if let Some(font) = &font {
            let _ = zw.start_file("font.json", opts);
            let _ = zw.write_all(&serde_json::to_vec(font).unwrap_or_default());
        }
        if let Some(bytes) = bg_data {
            let ext = theme.bg_file.rsplit('.').next().unwrap_or("png");
            let _ = zw.start_file(format!("background.{ext}"), opts);
            let _ = zw.write_all(&bytes);
        }
        let _ = zw.finish();
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}.theme.zip\"", theme.id),
        )
        .body(Body::from(buf.into_inner()))
        .unwrap()
}

pub async fn theme_wallpaper_upload(
    State(app): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some((theme, builtin)) = find_theme(&app.data_dir, &id) else {
        return bad("Тема не найдена");
    };
    if builtin {
        return bad("Сначала сохраните копию встроенной темы");
    }
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let name = header_text(&headers, "x-file-name");
    let ext = match detect_image_ext(&body, &name, ct) {
        Ok(e) => e,
        Err(e) => return bad(e),
    };
    let saved = match save_custom_theme(&app.data_dir, theme, Some((ext, &body))) {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    let mut rev = 0u64;
    let _ = app.store.update(|s| {
        s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
        rev = s.panel.theme.revision;
        Ok::<(), std::io::Error>(())
    });
    reply(StatusCode::OK, json!({ "ok": true, "theme": theme_summary(&saved, false), "revision": rev }))
}

pub async fn theme_wallpaper_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    let Some((mut theme, builtin)) = find_theme(&app.data_dir, &id) else {
        return bad("Тема не найдена");
    };
    if builtin {
        return bad("Встроенную тему нельзя изменить");
    }
    let dir = themes_root(&app.data_dir).join(&theme.id);
    if !theme.bg_file.is_empty() {
        let _ = fs::remove_file(dir.join(&theme.bg_file));
        theme.bg_file.clear();
    }
    let saved = match save_custom_theme(&app.data_dir, theme, None) {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    let mut rev = 0u64;
    let _ = app.store.update(|s| {
        s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
        rev = s.panel.theme.revision;
        Ok::<(), std::io::Error>(())
    });
    reply(StatusCode::OK, json!({ "ok": true, "theme": theme_summary(&saved, false), "revision": rev }))
}

pub async fn theme_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    if !valid_id(&id) || is_builtin_id(&id) {
        return bad("Встроенную тему удалить нельзя");
    }
    let dir = themes_root(&app.data_dir).join(&id);
    if !dir.is_dir() {
        return bad("Тема не найдена");
    }
    if let Err(e) = fs::remove_dir_all(&dir) {
        return bad(format!("Не удалось удалить тему: {e}"));
    }
    let mut rev = 0u64;
    let _ = app.store.update(|s| {
        if s.panel.theme.active == id {
            s.panel.theme.active = "default".into();
            s.panel.theme.overrides.clear();
            s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
        }
        rev = s.panel.theme.revision;
        Ok::<(), std::io::Error>(())
    });
    reply(StatusCode::OK, json!({ "ok": true, "revision": rev }))
}

/// Отключить свой CSS темы: цвета, обои, шрифт и иконки остаются.
pub async fn theme_css_off(State(app): State<App>, Path(id): Path<String>) -> Response {
    if let Err(e) = remove_theme_css(&app.data_dir, &id) {
        return bad(e);
    }
    let mut rev = 0u64;
    let saved = app.store.update(|s| {
        s.panel.theme.revision = s.panel.theme.revision.saturating_add(1);
        rev = s.panel.theme.revision;
        Ok::<(), std::io::Error>(())
    });
    match saved {
        Ok::<(), std::io::Error>(()) => reply(StatusCode::OK, json!({ "ok": true, "revision": rev })),
        Err(e) => bad(e.to_string()),
    }
}

fn remove_theme_css(data_dir: &FsPath, id: &str) -> Result<(), String> {
    if !valid_id(id) || is_builtin_id(id) {
        return Err("У встроенной темы нет своих стилей".into());
    }
    match fs::remove_file(themes_root(data_dir).join(id).join("custom.css")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Не удалось отключить стили темы: {e}")),
        _ => Ok(()),
    }
}

pub async fn home_get(State(app): State<App>) -> Response {
    let home = app.store.with(|s| s.panel.home.clone());
    reply(StatusCode::OK, json!(home))
}

fn validate_home_widgets(widgets: &mut Vec<crate::settings::HomeWidgetPlacement>) -> Result<(), String> {
    if widgets.len() > MAX_WIDGETS {
        return Err("Слишком много виджетов на главной".into());
    }
    let mut seen = HashSet::new();
    for w in widgets.iter_mut() {
        w.id = w.id.trim().to_string();
        if w.id.is_empty() || w.id.len() > 64 || !w.id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':')) {
            return Err(format!("Некорректный ID виджета: {}", w.id));
        }
        if !seen.insert(w.id.clone()) {
            return Err(format!("Повторяющийся виджет: {}", w.id));
        }
        if !matches!(w.kind.as_str(), "builtin" | "plugin") {
            return Err(format!("Неизвестный тип виджета: {}", w.kind));
        }
        if w.kind == "plugin" && !valid_id(&w.plugin_id) {
            return Err(format!("Некорректный plugin_id у виджета {}", w.id));
        }
        if !matches!(w.size.as_str(), "sm" | "md" | "lg" | "full") {
            w.size = "md".into();
        }
        if !matches!(w.height.as_str(), "" | "sm" | "md" | "lg" | "xl") {
            w.height.clear();
        }
        if w.w > 0 {
            w.w = w.w.clamp(3, 12);
        }
        if w.col > 0 {
            let span = if w.w > 0 { w.w } else { 6 };
            w.col = w.col.clamp(1, 13 - span);
        }
        w.row = w.row.min(MAX_WIDGET_ROW);
        if w.h > 10 {
            w.h = 10;
        }
    }
    Ok(())
}

/// Чего в запросе нет, то не меняется: телефон сохраняет свою раскладку и не откатывает раскладку ПК.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct HomePatch {
    columns: Option<u8>,
    widgets: Option<Vec<crate::settings::HomeWidgetPlacement>>,
    mobile_widgets: Option<Vec<crate::settings::HomeWidgetPlacement>>,
}

pub async fn home_put(State(app): State<App>, Tree(mut patch): Tree<HomePatch>) -> Response {
    if patch.columns.is_some_and(|n| !matches!(n, 0 | 2 | 3)) {
        return bad("columns должен быть 0, 2 или 3");
    }
    for widgets in patch.widgets.iter_mut().chain(patch.mobile_widgets.iter_mut()) {
        if let Err(e) = validate_home_widgets(widgets) {
            return bad(e);
        }
    }
    let mut saved_home = None;
    match app.store.update(|s| {
        let home = &mut s.panel.home;
        home.columns = patch.columns.unwrap_or(home.columns);
        if let Some(widgets) = patch.widgets.take() {
            home.widgets = widgets;
        }
        if let Some(widgets) = patch.mobile_widgets.take() {
            home.mobile_widgets = widgets;
        }
        saved_home = Some(s.panel.home.clone());
        Ok::<(), std::io::Error>(())
    }) {
        Ok::<(), std::io::Error>(()) => reply(StatusCode::OK, json!({ "ok": true, "home": saved_home })),
        Err(e) => bad(e.to_string()),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteItem {
    pub id: String,
    pub text: String,
    pub done: bool,
    pub updated_at: u64,
}

static NOTES_LOCK: Mutex<()> = Mutex::new(());

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn read_notes(data_dir: &FsPath) -> Vec<NoteItem> {
    let path = notes_path(data_dir);
    fs::read(&path)
        .ok()
        .and_then(|b| read_tree::<Vec<NoteItem>>(&b))
        .unwrap_or_default()
}

fn save_notes(data_dir: &FsPath, notes: &[NoteItem]) -> Result<(), String> {
    let path = notes_path(data_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec(notes).map_err(|e| e.to_string())?;
    write_atomic(&path, &bytes, 0o600).map_err(|e| e.to_string())
}

pub async fn notes_list(State(app): State<App>) -> Response {
    let _g = NOTES_LOCK.lock().unwrap();
    reply(StatusCode::OK, json!({ "items": read_notes(&app.data_dir) }))
}

#[derive(Deserialize)]
pub struct CreateNoteReq {
    pub text: String,
}

pub async fn notes_create(State(app): State<App>, Tree(req): Tree<CreateNoteReq>) -> Response {
    let text: String = req.text.trim().chars().take(NOTES_TEXT_MAX).collect();
    if text.is_empty() {
        return bad("Текст заметки пуст");
    }
    let _g = NOTES_LOCK.lock().unwrap();
    let mut notes = read_notes(&app.data_dir);
    if notes.len() >= NOTES_MAX {
        return bad("Достигнут предел заметок (100)");
    }
    let item = NoteItem {
        id: rand_hex(6),
        text,
        done: false,
        updated_at: now_unix(),
    };
    notes.insert(0, item.clone());
    if let Err(e) = save_notes(&app.data_dir, &notes) {
        return bad(e);
    }
    reply(StatusCode::OK, json!({ "ok": true, "item": item, "items": notes }))
}

#[derive(Deserialize)]
pub struct UpdateNoteReq {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub done: Option<bool>,
}

pub async fn notes_update(
    State(app): State<App>,
    Path(id): Path<String>,
    Tree(req): Tree<UpdateNoteReq>,
) -> Response {
    let _g = NOTES_LOCK.lock().unwrap();
    let mut notes = read_notes(&app.data_dir);
    let Some(item) = notes.iter_mut().find(|n| n.id == id) else {
        return bad("Заметка не найдена");
    };
    if let Some(t) = req.text {
        let trimmed: String = t.trim().chars().take(NOTES_TEXT_MAX).collect();
        if trimmed.is_empty() {
            return bad("Текст заметки пуст");
        }
        item.text = trimmed;
    }
    if let Some(done) = req.done {
        item.done = done;
    }
    item.updated_at = now_unix();
    let updated = item.clone();
    if let Err(e) = save_notes(&app.data_dir, &notes) {
        return bad(e);
    }
    reply(StatusCode::OK, json!({ "ok": true, "item": updated, "items": notes }))
}

pub async fn notes_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    let _g = NOTES_LOCK.lock().unwrap();
    let mut notes = read_notes(&app.data_dir);
    let before = notes.len();
    notes.retain(|n| n.id != id);
    if notes.len() == before {
        return bad("Заметка не найдена");
    }
    if let Err(e) = save_notes(&app.data_dir, &notes) {
        return bad(e);
    }
    reply(StatusCode::OK, json!({ "ok": true, "items": notes }))
}

#[derive(Clone)]
struct CachedWeather {
    city: String,
    at: Instant,
    payload: Value,
}

static WEATHER_CACHE: OnceLock<Mutex<Option<CachedWeather>>> = OnceLock::new();

#[derive(Deserialize)]
pub struct WeatherQuery {
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub fresh: bool,
}

pub async fn weather_get(State(app): State<App>, Query(query): Query<WeatherQuery>) -> Response {
    let city = {
        let q = query.city.trim();
        if !q.is_empty() {
            q.to_string()
        } else {
            app.store.with(|s| s.city.trim().to_string())
        }
    };
    if city.is_empty() {
        return reply(StatusCode::OK, json!({ "configured": false }));
    }
    let cache = WEATHER_CACHE.get_or_init(|| Mutex::new(None));
    if !query.fresh {
        let g = cache.lock().unwrap();
        if let Some(c) = g.as_ref()
            && c.city.eq_ignore_ascii_case(&city)
            && c.at.elapsed() < Duration::from_secs(900)
        {
            return reply(StatusCode::OK, c.payload.clone());
        }
    }

    let client = crate::net::direct();
    let geo: Value = match client
        .get("https://geocoding-api.open-meteo.com/v1/search")
        .query(&[("name", city.as_str()), ("count", "1"), ("language", "ru")])
        .timeout(Duration::from_secs(6))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or(Value::Null),
        Ok(r) => return bad(format!("Open-Meteo geo HTTP {}", r.status())),
        Err(e) => return bad(format!("Не удалось получить координаты города: {e}")),
    };
    let Some(place) = geo["results"].as_array().and_then(|a| a.first()) else {
        return bad(format!("Город «{city}» не найден"));
    };
    let lat = place["latitude"].as_f64().unwrap_or(0.0);
    let lon = place["longitude"].as_f64().unwrap_or(0.0);
    let resolved_name = place["name"].as_str().unwrap_or(&city).to_string();

    let forecast: Value = match client
        .get("https://api.open-meteo.com/v1/forecast")
        .query(&[
            ("latitude", lat.to_string()),
            ("longitude", lon.to_string()),
            ("current", "temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,precipitation".into()),
            ("hourly", "temperature_2m,weather_code,precipitation_probability".into()),
            ("daily", "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,wind_speed_10m_max".into()),
            ("wind_speed_unit", "ms".into()),
            ("forecast_days", "7".into()),
            ("timezone", "auto".into()),
        ])
        .timeout(Duration::from_secs(6))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or(Value::Null),
        Ok(r) => return bad(format!("Open-Meteo HTTP {}", r.status())),
        Err(e) => return bad(format!("Не удалось загрузить погоду: {e}")),
    };

    let payload = json!({
        "configured": true,
        "city": resolved_name,
        "current": forecast["current"],
        "hourly": forecast["hourly"],
        "daily": forecast["daily"],
    });
    *cache.lock().unwrap() = Some(CachedWeather {
        city,
        at: Instant::now(),
        payload: payload.clone(),
    });
    reply(StatusCode::OK, payload)
}

pub async fn widgets_list(State(app): State<App>) -> Response {
    let home = app.store.with(|s| s.panel.home.clone());
    let plugin_widgets = app.plugins.list_widgets();
    reply(
        StatusCode::OK,
        json!({
            "home": home,
            "plugin_widgets": plugin_widgets,
        }),
    )
}

#[derive(Deserialize)]
pub struct WidgetRenderQuery {
    #[serde(default)]
    pub fresh: bool,
}

pub async fn widget_render(
    State(app): State<App>,
    Path((plugin_id, widget_id)): Path<(String, String)>,
    Query(q): Query<WidgetRenderQuery>,
) -> Response {
    let config = app.store.with(|s| {
        let full_id = format!("plugin:{plugin_id}:{widget_id}");
        s.panel
            .home
            .widgets
            .iter()
            .find(|w| w.id == full_id)
            .map(|w| w.config.clone())
            .unwrap_or(Value::Null)
    });
    match app.plugins.render_widget(&plugin_id, &widget_id, config, q.fresh).await {
        Ok(view) => reply(StatusCode::OK, view),
        Err(e) => bad(e),
    }
}

#[derive(Deserialize)]
pub struct WidgetActionReq {
    pub action: String,
    #[serde(default)]
    pub payload: Value,
}

pub async fn widget_action(
    State(app): State<App>,
    Path((plugin_id, widget_id)): Path<(String, String)>,
    Tree(req): Tree<WidgetActionReq>,
) -> Response {
    match app
        .plugins
        .widget_action(&plugin_id, &widget_id, &req.action, req.payload)
        .await
    {
        Ok(res) => reply(StatusCode::OK, res),
        Err(e) => bad(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_vars_and_rejects_unsafe_css() {
        assert!(valid_css_var_value("#ff8c43"));
        assert!(valid_css_var_value("rgb(255 255 255 / 0.1)"));
        assert!(!valid_css_var_value("red; background: url(https://evil.test)"));
        assert!(!valid_css_var_value("expression(alert(1))"));

        assert!(sanitize_custom_css(":root { --acc: #123456; } body::before { background: url('/api/panel/themes/my/bg'); }").is_ok());
        assert!(sanitize_custom_css("@import url('https://evil.test/x.css');").is_err());
        assert!(sanitize_custom_css("body { background: url(https://evil.test/x.png); }").is_err());
        assert!(sanitize_custom_css("body { behavior: url(x.htc); }").is_err());
        for sneaky in [
            "body { background: \\75rl(https://evil.test/x.png); }",
            "body { background: image-set(\"https://evil.test/x.png\" 1x); }",
            "body { background: -webkit-image-set('https://evil.test/x.png' 1x); }",
            "@font-face { font-family: x; src: src(\"https://evil.test/x.woff2\"); }",
            "body { background: url(/api/panel/themes/../../logout); }",
        ] {
            assert!(sanitize_custom_css(sneaky).is_err(), "{sneaky}");
        }
    }

    #[test]
    fn background_name_stays_inside_the_theme_folder() {
        let dir = std::env::temp_dir().join(format!("jarvis-theme-bg-{}", rand_hex(6)));
        let theme = dir.join("ocean");
        fs::create_dir_all(&theme).unwrap();
        fs::write(dir.join("settings.json"), "секрет").unwrap();
        fs::write(theme.join("bg.png"), "png").unwrap();
        for (name, kept) in [("bg.png", true), ("../settings.json", false), ("..", false), ("..\\settings.json", false)] {
            fs::write(theme.join("theme.json"), json!({"id": "ocean", "name": "Ocean", "bg_file": name}).to_string()).unwrap();
            assert_eq!(!read_custom_theme(&theme).unwrap().bg_file.is_empty(), kept, "{name}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn community_theme_comes_without_its_css() {
        let theme = || ThemeManifest { custom_css: ".card { display: none; }".into(), ..Default::default() };
        let (mut own, mut foreign) = (theme(), theme());
        assert!(drop_foreign_css(&mut own, ThemeOrigin::Owner).is_none());
        assert!(!own.custom_css.is_empty());
        assert!(drop_foreign_css(&mut foreign, ThemeOrigin::Community).unwrap().contains("CSS"));
        assert!(foreign.custom_css.is_empty());
    }

    #[test]
    fn style_survives_saving_and_export() {
        let dir = temp_dir("style");
        let source = br##"{"id":"retro","name":"Retro","scheme":"light","style":{"border":2,"shadow":"bevel","headers":"plate","background":"dots","laser":1}}"##;
        let theme = parse_theme_json(source, "x").unwrap().manifest;
        save_custom_theme(&dir, theme, None).unwrap();
        let saved = find_theme(&dir, "retro").unwrap().0;
        assert_eq!((saved.style.border, saved.style.shadow.as_str()), (Some(2), "bevel"));
        let again = parse_theme_json(&theme_json(&saved, None, None, None), "x").unwrap().manifest;
        assert_eq!(again.style, saved.style);
        let css = build_theme_css(&dir, "retro", &BTreeMap::new(), 1);
        assert!(css.contains("border-width: 2px") && css.contains("radial-gradient"), "{css}");
        // Свой CSS сильнее готовых вариантов: он идёт последним.
        let own = render_theme_css(&ThemeManifest { custom_css: ".card { color: red; }".into(), ..saved }, 1);
        assert!(own.trim_end().ends_with(".card { color: red; }"));
        let round = render_theme_css(&ThemeManifest { vars: BTreeMap::from([("--radius".to_string(), "4px".to_string())]), ..Default::default() }, 1);
        assert!(round.contains("[data-route=home]") && round.contains("min(4px, 22px)"), "скругление темы видно на главной и в настройках");
        // У стандартной темы ничего не меняется.
        assert!(!build_theme_css(&dir, "default", &BTreeMap::new(), 1).contains("settings-list"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn theme_css_can_be_switched_off_alone() {
        let dir = temp_dir("css-off");
        let theme = ThemeManifest {
            id: "retro".into(), name: "Ретро".into(), custom_css: ".card { display: none; }".into(),
            vars: BTreeMap::from([("--acc".to_string(), "#123456".to_string())]), ..Default::default()
        };
        save_custom_theme(&dir, theme, None).unwrap();
        assert!(!find_theme(&dir, "retro").unwrap().0.custom_css.is_empty());
        remove_theme_css(&dir, "retro").unwrap();
        let left = find_theme(&dir, "retro").unwrap().0;
        assert!(left.custom_css.is_empty() && left.vars["--acc"] == "#123456");
        assert!(remove_theme_css(&dir, "retro").is_ok(), "повторно — не ошибка");
        assert!(remove_theme_css(&dir, "default").is_err() && remove_theme_css(&dir, "../x").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn builtin_themes_contain_four_standard_themes() {
        let ids: Vec<&str> = BUILTIN_THEMES.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec!["default", "light", "oled", "emerald"]);
        let dir = temp_dir("builtin4");
        let (light, is_builtin) = find_theme(&dir, "light").unwrap();
        assert!(is_builtin);
        assert_eq!(light.scheme, "light");
        assert!(theme_summary(&light, true)["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert!(find_theme(&dir, "oled").is_some_and(|(_, b)| b));
        assert!(find_theme(&dir, "emerald").is_some_and(|(_, b)| b));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn light_theme_css_generates_light_color_scheme() {
        let dir = std::env::temp_dir().join(format!("jarvis-panel-test-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let css = build_theme_css(&dir, "light", &BTreeMap::new(), 1);
        assert!(css.contains("color-scheme: light;"));
        assert!(css.contains("--card: #ffffff;"));
        assert!(css.contains("select { background-color: var(--card);"));
        let _ = fs::remove_dir_all(dir);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-panel-{name}-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundled_themes_are_readable() {
        let catalog: Value = serde_json::from_str(include_str!("../../../../themes/index.json")).unwrap();
        let mut themes: Vec<(String, BTreeMap<String, String>)> = BUILTIN_THEMES
            .iter()
            .map(|t| (t.id.to_string(), t.vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()))
            .collect();
        for t in catalog["themes"].as_array().unwrap() {
            themes.push((t["id"].as_str().unwrap().into(), serde_json::from_value(t["vars"].clone()).unwrap()));
        }
        assert!(themes.len() >= 10);
        for (id, vars) in themes {
            let l = |name: &str| hex_luminance(&vars[name]).unwrap_or_else(|| panic!("{id}: {name}"));
            for (text, backgrounds) in [
                ("--fg", ["--card", "--bg0", "--raise2"]),
                ("--fg2", ["--card", "--raise", "--side-bg"]),
                ("--fg3", ["--card", "--chat-bg", "--side-bg"]),
                ("--acc-ink", ["--card", "--acc-soft", "--raise"]),
                ("--ok", ["--card", "--ok-soft", "--raise"]),
                ("--warn", ["--card", "--raise", "--raise"]),
                ("--bad", ["--card", "--bad-soft", "--raise"]),
                ("--on-acc", ["--acc", "--acc", "--acc"]),
            ] {
                for bg in backgrounds {
                    let k = contrast(l(text), l(bg));
                    assert!(k >= 4.5, "{id}: {text} на {bg} — {k:.2}");
                }
            }
        }
    }

    #[test]
    fn theme_shades_follow_its_own_colours() {
        let dir = temp_dir("derive");
        let theme = |id: &str, scheme: &str, vars: &[(&str, &str)]| ThemeManifest {
            id: id.into(),
            name: id.into(),
            scheme: scheme.into(),
            vars: vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            backdrop_blur: 12,
            ..Default::default()
        };
        save_custom_theme(&dir, theme("green", "dark", &[("--acc", "#3ccf7a"), ("--card", "#16221e"), ("--fg", "#edf7f3")]), None).unwrap();
        let css = build_theme_css(&dir, "green", &BTreeMap::new(), 1);
        assert!(!css.contains("#432d23") && !css.contains("#25252e"), "остались оттенки стандартной темы");
        assert!(css.contains("--acc-soft: color-mix(in srgb, var(--acc) 20%, var(--card));"));
        assert!(css.contains("--on-acc: #14100d;"));
        // Размытие без прозрачной карточки не видно.
        assert!(css.contains("blur(12px)") && css.contains("color-mix(in srgb, var(--card) 72%, transparent)"));
        // Боковая панель прозрачна во всех темах без обоев; размывается только поверх обоев.
        assert!(!css.contains(".app .side { background:"));
        save_custom_theme(&dir, theme("wall", "dark", &[("--side-bg", "#0d1321")]), Some(("png", b"\x89PNG\r\n\x1a\n"))).unwrap();
        let wall_css = build_theme_css(&dir, "wall", &BTreeMap::new(), 1);
        assert!(wall_css.contains(".app .side { backdrop-filter: blur(12px);"));
        assert!(wall_css.contains("color-mix(in srgb, var(--side-bg) 78%, transparent)"));
        save_custom_theme(&dir, ThemeManifest { backdrop_blur: 0, ..theme("sea", "dark", &[("--side-bg", "#0d1321")]) }, None).unwrap();
        assert!(!build_theme_css(&dir, "sea", &BTreeMap::new(), 1).contains(".app .side { background:"));
        assert!(!build_theme_css(&dir, "default", &BTreeMap::new(), 1).contains(".app .side { background:"));
        save_custom_theme(&dir, theme("navy", "light", &[("--acc", "#1d3fbb"), ("--acc-soft", "#dde4ff")]), None).unwrap();
        let css = build_theme_css(&dir, "navy", &BTreeMap::new(), 1);
        assert!(css.contains("--on-acc: #ffffff;") && css.contains("--acc-soft: #dde4ff;"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn new_theme_with_a_taken_name_gets_its_own_id() {
        let dir = temp_dir("ids");
        let first = free_id(&dir, "Моя тема");
        assert_eq!(first, slugify_id("Моя тема"));
        for n in 2..5 {
            let id = free_id(&dir, "Моя тема");
            assert!(valid_id(&id));
            save_custom_theme(&dir, ThemeManifest { id, name: "Моя тема".into(), ..Default::default() }, None).unwrap();
            assert_eq!(list_custom_themes(&dir).len(), n - 1);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn json_export_keeps_wallpaper_and_css() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
        let theme = ThemeManifest {
            id: "full".into(),
            name: "Полная".into(),
            author: "Автор".into(),
            scheme: "light".into(),
            bg_file: "bg.png".into(),
            custom_css: ".card { border-width: 2px; }".into(),
            ..Default::default()
        };
        let icons = json!({ "name": "Мои", "icons": { "home": "<svg/>" } });
        let ThemeFile { manifest: back, bg, icons: icons_back, font } = parse_theme_json(&theme_json(&theme, Some(&png), Some(icons.clone()), Some(json!({ "faces": [] }))), "x").unwrap();
        assert_eq!(font["faces"], json!([]));
        assert_eq!(icons_back, icons);
        assert_eq!((back.name.as_str(), back.author.as_str(), back.scheme.as_str()), ("Полная", "Автор", "light"));
        assert_eq!(back.custom_css, theme.custom_css);
        assert_eq!(bg.unwrap(), ("png", png.to_vec()));
    }

    #[test]
    fn theme_name_header_is_decoded() {
        assert_eq!(percent_decode("%D0%9C%D0%BE%D1%80%D0%B5%201"), "Море 1");
        assert_eq!(percent_decode("100% plain %zz"), "100% plain %zz");
        assert_eq!(percent_decode("%"), "%");
    }

    #[test]
    fn minimal_light_theme_derives_light_sidebar_and_borders() {
        let dir = std::env::temp_dir().join(format!("jarvis-panel-minlight-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let mut vars = BTreeMap::new();
        vars.insert("--bg0".into(), "#fbf5f7".into());
        vars.insert("--bg".into(), "#fffafb".into());
        vars.insert("--card".into(), "#ffffff".into());
        vars.insert("--line".into(), "#e6d2da".into());
        vars.insert("--acc".into(), "#d94f7a".into());
        let m = ThemeManifest {
            id: "sakura-test".into(),
            name: "Сакура".into(),
            scheme: "light".into(),
            vars,
            ..Default::default()
        };
        save_custom_theme(&dir, m, None).unwrap();
        let css = build_theme_css(&dir, "sakura-test", &BTreeMap::new(), 1);
        assert!(css.contains("--side-bg: #fffafb;"));
        assert!(css.contains("--chat-bg: #fffafb;"));
        assert!(css.contains("--line2: #e6d2da;"));
        assert!(css.contains("--soft-line: rgb(20 20 28 / 0.08);"));
        let _ = fs::remove_dir_all(dir);
    }

    /// Блок кода из документации, помеченный «проверяется тестом: <имя>».
    fn documented<'a>(doc: &'a str, name: &str) -> &'a str {
        let from = doc.find(&format!("<!-- проверяется тестом: {name} -->")).expect("пометка в документации");
        let block = &doc[from..];
        let start = block.find("```").unwrap();
        let body = start + block[start..].find('\n').unwrap() + 1;
        &block[body..body + block[body..].find("\n```").unwrap()]
    }

    #[test]
    fn examples_from_the_docs_work() {
        let theme = documented(include_str!("../../../../docs/THEMES.md"), "theme");
        let ThemeFile { manifest, .. } = parse_theme_json(theme.as_bytes(), "x").unwrap();
        assert_eq!((manifest.id.as_str(), manifest.font.as_str()), ("forest-night", "Nunito"));
        assert!(fonts::valid(FsPath::new("."), &manifest.font));
        let dir = std::env::temp_dir().join(format!("jarvis-doc-theme-{}", rand_hex(6)));
        let saved = save_custom_theme(&dir, manifest, None).unwrap();
        let css = build_theme_css(&dir, &saved.id, &BTreeMap::new(), 1);
        assert!(css.contains("--acc: #6fcf97;") && css.contains("--on-acc: #14100d;") && css.contains("border-width: 2px"));
        let _ = fs::remove_dir_all(dir);

        let home = documented(include_str!("../../../../docs/WIDGETS.md"), "home");
        let mut patch: HomePatch = serde_json::from_str(home).unwrap();
        let widgets = patch.widgets.as_mut().unwrap();
        validate_home_widgets(widgets).unwrap();
        assert_eq!(widgets.len(), 3);

        // В таблице цветов описаны все допустимые имена.
        let doc = include_str!("../../../../docs/THEMES.md");
        for name in ALLOWED_VARS {
            assert!(doc.contains(&format!("`{name}`")), "{name} нет в документации");
        }
    }

    #[test]
    fn theme_that_unpacks_into_gigabytes_is_refused() {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let packed = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("theme.json", packed).unwrap();
        zip.write_all(br#"{"name":"Bomb","vars":{}}"#).unwrap();
        zip.start_file("bg.png", packed).unwrap();
        for _ in 0..12 { zip.write_all(&vec![0; 1 << 20]).unwrap(); }
        let mut bytes = zip.finish().unwrap().into_inner();
        assert!(bytes.len() < 100_000);
        assert!(parse_theme_zip(&bytes, "x").is_err_and(|e| e.contains("слишком большой")));
        // Заголовок может и соврать: 1 байт вместо 12 МБ.
        let size = (12u32 << 20).to_le_bytes();
        while let Some(at) = bytes.windows(4).position(|w| w == size) { bytes[at..at + 4].copy_from_slice(&1u32.to_le_bytes()); }
        assert!(parse_theme_zip(&bytes, "x").is_err());
    }

    #[test]
    fn zip_theme_import_roundtrips_and_notes_work() {
        let dir = std::env::temp_dir().join(format!("jarvis-panel-zip-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();

        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("theme.json", opts).unwrap();
            zw.write_all(br##"{"id":"ocean-test","name":"Ocean","scheme":"dark","vars":{"--acc":"#00bcd4"}}"##).unwrap();
            zw.start_file("theme.css", opts).unwrap();
            zw.write_all(b".card { border-radius: 20px; }").unwrap();
            zw.start_file("background.png", opts).unwrap();
            zw.write_all(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]).unwrap();
            zw.finish().unwrap();
        }
        let ThemeFile { manifest: m, bg, icons, .. } = parse_theme_zip(&buf.into_inner(), "Ocean").unwrap();
        assert!(icons.is_null());
        let bg_ref = bg.as_ref().map(|(e, b)| (*e, b.as_slice()));
        let saved = save_custom_theme(&dir, m, bg_ref).unwrap();
        assert_eq!(saved.id, "ocean-test");
        assert_eq!(saved.bg_file, "bg.png");
        let css = build_theme_css(&dir, "ocean-test", &BTreeMap::new(), 42);
        assert!(css.contains("--acc: #00bcd4;"));
        assert!(css.contains("/api/panel/themes/ocean-test/bg?v=42"));
        assert!(css.contains(".card { border-radius: 20px; }"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn custom_theme_delete_removes_directory_and_hides_from_list() {
        let dir = std::env::temp_dir().join(format!("jarvis-panel-del-{}", rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let m = ThemeManifest {
            id: "del-me".into(),
            name: "Удаляемая".into(),
            scheme: "light".into(),
            ..Default::default()
        };
        save_custom_theme(&dir, m, None).unwrap();
        assert_eq!(list_custom_themes(&dir).len(), 1);
        fs::remove_dir_all(themes_root(&dir).join("del-me")).unwrap();
        assert!(list_custom_themes(&dir).is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn desktop_and_mobile_home_layouts_are_independent() {
        let mut layout = HomeLayoutSettings {
            columns: 2,
            widgets: vec![crate::settings::HomeWidgetPlacement {
                id: "chat".into(),
                kind: "builtin".into(),
                size: "lg".into(),
                col: 1,
                row: 1,
                w: 8,
                h: 7,
                ..Default::default()
            }],
            mobile_widgets: vec![crate::settings::HomeWidgetPlacement {
                id: "clock".into(),
                kind: "builtin".into(),
                size: "full".into(),
                col: 1,
                row: 1,
                w: 12,
                h: 3,
                ..Default::default()
            }],
        };
        assert!(validate_home_widgets(&mut layout.widgets).is_ok());
        assert!(validate_home_widgets(&mut layout.mobile_widgets).is_ok());
        let raw = serde_json::to_string(&layout).unwrap();
        let parsed: HomeLayoutSettings = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.widgets.len(), 1);
        assert_eq!(parsed.widgets[0].id, "chat");
        assert_eq!(parsed.mobile_widgets.len(), 1);
        assert_eq!(parsed.mobile_widgets[0].id, "clock");
    }
}
