//! Свои наборы иконок панели и порядок меню настроек.
//!
//! Картинки попадают прямо в разметку панели, поэтому файл пользователя не вставляем как есть:
//! из SVG собираем новую разметку, где есть только простые фигуры и проверенные значения.
use super::{App, Tree, bad, panel::{self, slugify_id, valid_id}, reply};
use crate::settings::{MenuGroup, PanelMenuSettings, read_tree, write_atomic};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path as FsPath, PathBuf},
};

/// Панель присылает только подошедшие иконки, поэтому с запасом хватает и для подробных рисунков.
pub const PACK_MAX: usize = 2 << 20;
const PACKS_MAX: usize = 20;
const ICONS_MAX: usize = 200;
const SVG_MAX: usize = 32 * 1024;
const NAME_MAX: usize = 60;
/// Иконки для строки набора: по ним видно характер рисунка.
const PREVIEW: &[&str] = &["home", "music", "grid", "tune", "mic", "speaker", "sun", "cloud", "clock", "heart", "shield", "bolt"];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IconPack {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author: String,
    /// Имя иконки панели → фигуры в сетке 24×24.
    pub icons: BTreeMap<String, String>,
}

fn packs_root(data_dir: &FsPath) -> PathBuf {
    data_dir.join("panel").join("icons")
}

fn pack_path(data_dir: &FsPath, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| packs_root(data_dir).join(format!("{id}.json")))
}

fn read_pack(data_dir: &FsPath, id: &str) -> Option<IconPack> {
    let bytes = fs::read(pack_path(data_dir, id)?).ok()?;
    let mut pack: IconPack = read_tree(&bytes)?;
    pack.id = id.to_string();
    Some(pack)
}

fn list_packs(data_dir: &FsPath) -> Vec<IconPack> {
    let Ok(entries) = fs::read_dir(packs_root(data_dir)) else { return Vec::new() };
    let mut packs: Vec<_> = entries
        .flatten()
        .filter_map(|e| read_pack(data_dir, e.file_name().to_str()?.strip_suffix(".json")?))
        .collect();
    packs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    packs
}

/// Выбор «всегда стандартные»; пустой выбор значит «как в теме».
const STANDARD: &str = "standard";
const RESERVED: &[&str] = &[STANDARD, "active", "current"];

fn free_pack_id(data_dir: &FsPath, name: &str) -> String {
    let mut base = slugify_id(name);
    if RESERVED.contains(&base.as_str()) {
        base = "my-icons".into();
    }
    let short: String = base.chars().take(28).collect();
    std::iter::once(base.clone())
        .chain((2..100).map(|n| format!("{}-{n}", short.trim_end_matches('-'))))
        .find(|id| pack_path(data_dir, id).is_some_and(|p| !p.exists()))
        .unwrap_or(base)
}

fn summary(pack: &IconPack) -> Value {
    let preview: BTreeMap<_, _> = PREVIEW.iter().filter_map(|n| Some((*n, pack.icons.get(*n)?))).collect();
    json!({ "id": pack.id, "name": pack.name, "author": pack.author, "count": pack.icons.len(), "preview": preview })
}

// ——— Разбор SVG ———

type Attrs = Vec<(String, String)>;

enum Tag {
    Open { name: String, attrs: Attrs, closed: bool },
    Close(String),
    Style(String),
}

/// Разбирает теги; текст, комментарии и служебные записи пропускает.
fn tags(src: &str) -> Result<Vec<Tag>, String> {
    let broken = || "Файл SVG повреждён".to_string();
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        for (start, end) in [("!--", "-->"), ("![CDATA[", "]]>"), ("?", "?>"), ("!", ">")] {
            if let Some(body) = rest.strip_prefix(start) {
                rest = &body[body.find(end).ok_or_else(broken)? + end.len()..];
                break;
            }
        }
        if src.len() - rest.len() == 0 || !src[..src.len() - rest.len()].ends_with('<') {
            continue;
        }
        if let Some(body) = rest.strip_prefix('/') {
            let end = body.find('>').ok_or_else(broken)?;
            out.push(Tag::Close(local_name(body[..end].trim())));
            rest = &body[end + 1..];
            continue;
        }
        let end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/').ok_or_else(broken)?;
        let name = local_name(&rest[..end]);
        rest = &rest[end..];
        let mut attrs = Attrs::new();
        let closed = loop {
            rest = rest.trim_start();
            if let Some(tail) = rest.strip_prefix('>') {
                rest = tail;
                break false;
            }
            if let Some(tail) = rest.strip_prefix('/') {
                rest = tail.trim_start().strip_prefix('>').ok_or_else(broken)?;
                break true;
            }
            let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '=' | '>' | '/')).ok_or_else(broken)?;
            let key = rest[..end].to_ascii_lowercase();
            rest = rest[end..].trim_start();
            let Some(value) = rest.strip_prefix('=') else {
                if key.is_empty() {
                    return Err(broken());
                }
                continue;
            };
            let value = value.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\'')).ok_or_else(broken)?;
            let value = &value[1..];
            let end = value.find(quote).ok_or_else(broken)?;
            attrs.push((key, value[..end].to_string()));
            rest = &value[end + 1..];
        };
        if name == "style" && !closed {
            let end = rest.find("</").ok_or_else(broken)?;
            out.push(Tag::Style(rest[..end].replace("<![CDATA[", "").replace("]]>", "")));
            rest = &rest[end + rest[end..].find('>').ok_or_else(broken)? + 1..];
            continue;
        }
        out.push(Tag::Open { name, attrs, closed });
    }
    Ok(out)
}

fn local_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_ascii_lowercase()
}

const SHAPES: &[&str] = &["path", "circle", "ellipse", "rect", "line", "polyline", "polygon"];

/// Значение свойства, если оно безопасно; остальное выбрасываем.
fn clean_attr(key: &str, value: &str) -> Option<String> {
    let v = value.trim();
    let only = |extra: &str| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || extra.contains(c));
    let ok = match key {
        "d" | "points" => only("MmLlHhVvCcSsQqTtAaZzeE+-., \t\r\n"),
        "transform" => only("abcdefghijklmnopqrstuvwxyzXYE()+-., \t\r\n"),
        "cx" | "cy" | "r" | "x" | "y" | "width" | "height" | "rx" | "ry" | "x1" | "x2" | "y1" | "y2" | "opacity"
        | "fill-opacity" | "stroke-opacity" | "stroke-width" | "stroke-miterlimit" | "stroke-dashoffset" => {
            only("eE+-.%px")
        }
        "stroke-dasharray" => v == "none" || only("eE+-., "),
        "stroke-linecap" => matches!(v, "butt" | "round" | "square"),
        "stroke-linejoin" => matches!(v, "miter" | "round" | "bevel"),
        "fill-rule" | "clip-rule" => matches!(v, "nonzero" | "evenodd"),
        "fill" | "stroke" => return clean_color(v),
        _ => false,
    };
    ok.then(|| v.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn clean_color(raw: &str) -> Option<String> {
    let v = raw.to_ascii_lowercase();
    let hex = v.strip_prefix('#');
    Some(match v.as_str() {
        "none" | "transparent" => "none".into(),
        "inherit" | "" => return None,
        "currentcolor" | "black" => "currentColor".into(),
        _ if v.starts_with("url(") || v.starts_with("var(") => "currentColor".into(),
        _ if hex.is_some_and(|h| matches!(h.len(), 3 | 4 | 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit())) => {
            if matches!(v.as_str(), "#000" | "#000000" | "#000f" | "#000000ff") { "currentColor".into() } else { v }
        }
        _ if v.len() <= 20 && v.bytes().all(|b| b.is_ascii_lowercase()) => v,
        _ if v.len() <= 40
            && v.starts_with("rgb")
            && v.ends_with(')')
            && v[3..].bytes().all(|b| b.is_ascii_digit() || b"a(),.% /".contains(&b)) =>
        {
            v
        }
        _ => return None,
    })
}

/// Свойства фигуры: атрибуты, затем классы из `<style>`, затем `style="…"` — сильнее то, что позже.
fn clean_attrs(attrs: &Attrs, classes: &HashMap<String, Attrs>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut put = |key: &str, value: &str| {
        if let Some(v) = clean_attr(key, value) {
            out.insert(key.to_string(), v);
        }
    };
    let find = |name: &str| attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    for (key, value) in attrs {
        put(key, value);
    }
    for class in find("class").unwrap_or("").split_whitespace() {
        for (key, value) in classes.get(class).into_iter().flatten() {
            put(key, value);
        }
    }
    for (key, value) in declarations(find("style").unwrap_or("")) {
        put(&key, &value);
    }
    out
}

fn declarations(css: &str) -> Attrs {
    css.split(';')
        .filter_map(|d| d.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.replace("!important", "").trim().to_string()))
        .collect()
}

/// Illustrator выносит цвета в `<style>.cls-1{…}</style>`: читаем только такие простые правила.
fn class_rules(css: &str, out: &mut HashMap<String, Attrs>) {
    for rule in css.split('}') {
        let Some((selectors, body)) = rule.split_once('{') else { continue };
        for class in selectors.split(',').filter_map(|s| s.trim().strip_prefix('.')) {
            out.entry(class.to_string()).or_default().extend(declarations(body));
        }
    }
}

fn view_box(attrs: &Attrs) -> Result<[f64; 4], String> {
    let find = |name: &str| attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let number = |s: &str| s.trim().trim_end_matches("px").parse::<f64>().ok().filter(|n| n.is_finite());
    let view: Vec<f64> = find("viewbox")
        .unwrap_or("")
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(number)
        .collect();
    let view = match view[..] {
        [x, y, w, h] => [x, y, w, h],
        _ => {
            let size = |name| find(name).and_then(number).unwrap_or(24.0);
            [0.0, 0.0, size("width"), size("height")]
        }
    };
    if view[2] <= 0.0 || view[3] <= 0.0 || view.iter().any(|n| n.abs() > 10_000.0) {
        return Err("У SVG неверный размер".into());
    }
    Ok(view)
}

fn short(n: f64) -> String {
    let s = format!("{n:.5}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

/// SVG из файла → фигуры в сетке 24×24, которые панель вставляет в свой значок.
/// Одноцветная иконка красится цветом текста, у многоцветной остаются свои цвета.
pub fn clean_svg(src: &str) -> Result<String, String> {
    if src.len() > SVG_MAX {
        return Err("Иконка больше 32 КБ".into());
    }
    let tags = tags(src)?;
    let mut classes = HashMap::new();
    for tag in &tags {
        if let Tag::Style(css) = tag {
            class_rules(css, &mut classes);
        }
    }
    let mut root = None;
    let mut nodes: Vec<(String, BTreeMap<String, String>, bool)> = Vec::new();
    let mut groups = 0usize;
    let mut skip = 0usize; // глубина внутри выброшенного тега: defs, clipPath, mask, text…
    let mut shapes = 0usize;
    for tag in &tags {
        match tag {
            Tag::Style(_) => {}
            Tag::Open { closed, .. } if skip > 0 => skip += usize::from(!closed),
            Tag::Close(_) if skip > 0 => skip -= 1,
            Tag::Open { name, attrs, .. } if name == "svg" && root.is_none() => {
                root = Some((view_box(attrs)?, clean_attrs(attrs, &classes)));
            }
            Tag::Open { .. } if root.is_none() => return Err("Это не SVG".into()),
            Tag::Open { name, attrs, closed } if name == "g" => {
                if !closed {
                    nodes.push((name.clone(), clean_attrs(attrs, &classes), true));
                    groups += 1;
                }
            }
            Tag::Open { name, attrs, closed } if SHAPES.contains(&name.as_str()) => {
                nodes.push((name.clone(), clean_attrs(attrs, &classes), false));
                shapes += 1;
                // <path …><title>…</title></path>: содержимое фигуры не нужно.
                skip += usize::from(!closed);
            }
            Tag::Open { closed, .. } => skip += usize::from(!closed),
            Tag::Close(name) if name == "g" && groups > 0 => {
                nodes.push(("/g".into(), BTreeMap::new(), false));
                groups -= 1;
            }
            Tag::Close(_) => {}
        }
    }
    let ([x, y, w, h], mut base) = root.ok_or("Это не SVG")?;
    if shapes == 0 {
        return Err("В SVG нет фигур".into());
    }

    let paints = ["fill", "stroke"];
    let own: BTreeSet<String> = nodes
        .iter()
        .map(|(_, a, _)| a)
        .chain([&base])
        .flat_map(|a| paints.iter().filter_map(|p| a.get(*p)))
        .filter(|c| !matches!(c.as_str(), "none" | "currentColor"))
        .cloned()
        .collect();
    let mono = |attrs: &mut BTreeMap<String, String>| {
        if own.len() == 1 {
            for p in paints {
                if let Some(c) = attrs.get_mut(p).filter(|c| own.contains(*c)) {
                    *c = "currentColor".into();
                }
            }
        }
    };

    // Уже наша разметка (набор скачали и загрузили обратно): лишнюю обёртку не наращиваем.
    if let Some(shape) = own_shape(&base, &nodes, &tags) {
        return Ok(shape);
    }

    // Значок панели задаёт свои fill и stroke, поэтому обычные значения SVG пишем явно.
    // Пустую заливку не пишем: «лайк» и «играть» панель закрашивает сама.
    base.retain(|k, _| k.starts_with("fill") || k.starts_with("stroke") || k == "opacity");
    for (key, value) in [("fill", "currentColor"), ("stroke", "none"), ("stroke-width", "1"), ("stroke-linecap", "butt"), ("stroke-linejoin", "miter")] {
        base.entry(key.into()).or_insert_with(|| value.into());
    }
    mono(&mut base);
    if base["fill"] == "none" {
        base.remove("fill");
    }
    let side = w.max(h);
    let (scale, dx, dy) = (24.0 / side, (side - w) / 2.0 - x, (side - h) / 2.0 - y);
    if (scale - 1.0).abs() > 1e-6 || dx.abs() > 1e-6 || dy.abs() > 1e-6 {
        base.insert("transform".into(), format!("scale({}) translate({} {})", short(scale), short(dx), short(dy)));
    }

    let mut out = String::new();
    write_tag(&mut out, "g", &base, true);
    for (name, mut attrs, open) in nodes {
        if name == "/g" {
            out.push_str("</g>");
            continue;
        }
        mono(&mut attrs);
        write_tag(&mut out, &name, &attrs, open);
    }
    out.push_str(&"</g>".repeat(groups + 1));
    Ok(out)
}

/// Набор, скачанный из панели, при загрузке обратно не меняется: внутри корня без своих цветов
/// одна группа, где уже заданы все свойства линий.
fn own_shape(base: &BTreeMap<String, String>, nodes: &[(String, BTreeMap<String, String>, bool)], tags: &[Tag]) -> Option<String> {
    let line = ["stroke", "stroke-width", "stroke-linecap", "stroke-linejoin"];
    let (name, group, true) = nodes.first()? else { return None };
    if name != "g" || base.len() != 1 || base.get("fill")? != "none" || !line.iter().all(|k| group.contains_key(*k)) {
        return None;
    }
    if !tags.iter().any(|t| matches!(t, Tag::Open { name, attrs, .. } if name == "svg" && attrs.iter().any(|(k, v)| k == "viewbox" && v == "0 0 24 24"))) {
        return None;
    }
    // Группа закрывается последней: рядом с ней в корне ничего нет.
    let mut depth = 0i32;
    let mut out = String::new();
    for (i, (name, attrs, open)) in nodes.iter().enumerate() {
        if name == "/g" {
            out.push_str("</g>");
            depth -= 1;
            if depth == 0 && i + 1 != nodes.len() {
                return None;
            }
        } else {
            write_tag(&mut out, name, attrs, *open);
            depth += i32::from(*open);
        }
    }
    (depth == 0).then_some(out)
}

fn write_tag(out: &mut String, name: &str, attrs: &BTreeMap<String, String>, open: bool) {
    out.push('<');
    out.push_str(name);
    for (k, v) in attrs {
        out.push_str(&format!(" {k}=\"{v}\""));
    }
    out.push_str(if open { ">" } else { "/>" });
}

// ——— Набор внутри темы ———

/// Наша фигура в файле: корень `<svg viewBox="0 0 24 24" fill="none">`, а в нём одна группа со всеми свойствами линий.
fn wrap_shape(shape: &str) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none">{shape}</svg>"#)
}

pub(super) fn exists(data_dir: &FsPath, id: &str) -> bool {
    pack_path(data_dir, id).is_some_and(|p| p.is_file())
}

/// Иконки набора для файла темы.
pub(super) fn embedded(data_dir: &FsPath, id: &str) -> Option<Value> {
    let pack = read_pack(data_dir, id)?;
    let icons: BTreeMap<_, _> = pack.icons.iter().map(|(name, shape)| (name, wrap_shape(shape))).collect();
    Some(json!({ "name": pack.name, "author": pack.author, "icons": icons }))
}

/// Ставит набор из файла темы и возвращает его номер. Такой же набор второй раз не заводит.
pub(super) fn install_embedded(data_dir: &FsPath, icons: &Value, theme: &str) -> Result<String, String> {
    if icons.is_null() {
        return Ok(String::new());
    }
    let mut req: ImportReq = serde_json::from_value(icons.clone()).map_err(|_| "в файле неверный список icons".to_string())?;
    if req.name.trim().is_empty() {
        req.name = theme.to_string();
    }
    let (pack, _) = build_pack(&req)?;
    if let Some(same) = list_packs(data_dir).into_iter().find(|p| p.icons == pack.icons) {
        return Ok(same.id);
    }
    save_pack(data_dir, pack).map(|p| p.id)
}

fn save_pack(data_dir: &FsPath, mut pack: IconPack) -> Result<IconPack, String> {
    if list_packs(data_dir).len() >= PACKS_MAX {
        return Err("наборов уже двадцать, сначала удалите ненужные".into());
    }
    pack.id = free_pack_id(data_dir, &pack.name);
    let path = pack_path(data_dir, &pack.id).ok_or("неверное имя набора")?;
    fs::create_dir_all(packs_root(data_dir)).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(&pack).map_err(|e| e.to_string())?;
    write_atomic(&path, &bytes, 0o644).map_err(|e| e.to_string())?;
    Ok(pack)
}

// ——— Запросы ———

pub async fn packs_list(State(app): State<App>) -> Response {
    let (icons, theme) = app.store.with(|s| (s.panel.icons.clone(), s.panel.theme.active.clone()));
    let packs: Vec<_> = list_packs(&app.data_dir).iter().map(summary).collect();
    let (theme_name, theme_pack) = panel::theme_icon_pack(&app.data_dir, &theme);
    reply(
        StatusCode::OK,
        json!({
            "active": icons.active,
            "revision": icons.revision,
            "packs": packs,
            "theme": { "name": theme_name, "icon_pack": theme_pack },
        }),
    )
}

/// Иконки, которые панель рисует сейчас: свой выбор важнее темы. Пустой ответ — стандартные.
pub async fn pack_current(State(app): State<App>) -> Response {
    let (choice, theme) = app.store.with(|s| (s.panel.icons.active.clone(), s.panel.theme.active.clone()));
    let id = match choice.as_str() {
        STANDARD => String::new(),
        "" => panel::theme_icon_pack(&app.data_dir, &theme).1,
        _ => choice,
    };
    let pack = read_pack(&app.data_dir, &id).unwrap_or_default();
    reply(StatusCode::OK, json!({ "id": pack.id, "icons": pack.icons }))
}

pub async fn pack_get(State(app): State<App>, Path(id): Path<String>) -> Response {
    match read_pack(&app.data_dir, &id) {
        Some(pack) => reply(StatusCode::OK, json!(pack)),
        None => bad("Набор иконок не найден"),
    }
}

#[derive(Deserialize)]
pub struct ImportReq {
    #[serde(default)]
    name: String,
    #[serde(default)]
    author: String,
    icons: BTreeMap<String, String>,
    #[serde(default)]
    activate: bool,
}

fn label(raw: &str, fallback: &str) -> String {
    let clean: String = raw.chars().filter(|c| !c.is_control()).take(NAME_MAX).collect();
    if clean.trim().is_empty() { fallback.into() } else { clean.trim().into() }
}

/// Проверенный набор и имена иконок, которые не удалось прочитать.
fn build_pack(req: &ImportReq) -> Result<(IconPack, Vec<String>), String> {
    if req.icons.len() > ICONS_MAX {
        return Err("Слишком много иконок в наборе".into());
    }
    let mut icons = BTreeMap::new();
    let mut skipped = Vec::new();
    let mut reason = String::new();
    for (name, svg) in &req.icons {
        let valid = (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        match if valid { clean_svg(svg) } else { Err("Неверное имя иконки".into()) } {
            Ok(shape) => {
                icons.insert(name.clone(), shape);
            }
            Err(e) => {
                skipped.push(name.chars().take(32).collect());
                reason = e;
            }
        }
    }
    if icons.is_empty() {
        return Err(if reason.is_empty() { "В наборе нет подходящих иконок".into() } else { reason });
    }
    let pack = IconPack { name: label(&req.name, "Свои иконки"), author: label(&req.author, ""), icons, ..Default::default() };
    Ok((pack, skipped))
}

fn activate(app: &App, id: &str) -> u64 {
    let mut rev = 0;
    let _ = app.store.update(|s| {
        s.panel.icons.active = id.to_string();
        s.panel.icons.revision = s.panel.icons.revision.saturating_add(1);
        rev = s.panel.icons.revision;
        Ok::<(), std::io::Error>(())
    });
    rev
}

pub async fn pack_import(State(app): State<App>, Tree(req): Tree<ImportReq>) -> Response {
    let (pack, skipped) = match build_pack(&req) {
        Ok(v) => v,
        Err(e) => return bad(e),
    };
    let pack = match save_pack(&app.data_dir, pack) {
        Ok(p) => p,
        Err(e) => return bad(format!("Не удалось сохранить набор: {e}")),
    };
    let revision = if req.activate { activate(&app, &pack.id) } else { app.store.with(|s| s.panel.icons.revision) };
    reply(StatusCode::OK, json!({ "ok": true, "pack": summary(&pack), "skipped": skipped, "revision": revision }))
}

#[derive(Deserialize)]
pub struct ActivateReq {
    #[serde(default)]
    id: String,
}

/// `id` набора, `standard` — всегда стандартные, пусто — как в теме.
pub async fn pack_activate(State(app): State<App>, Tree(req): Tree<ActivateReq>) -> Response {
    if !matches!(req.id.as_str(), "" | STANDARD) && read_pack(&app.data_dir, &req.id).is_none() {
        return bad("Набор иконок не найден");
    }
    let revision = activate(&app, &req.id);
    reply(StatusCode::OK, json!({ "ok": true, "active": req.id, "revision": revision }))
}

pub async fn pack_delete(State(app): State<App>, Path(id): Path<String>) -> Response {
    let Some(path) = pack_path(&app.data_dir, &id).filter(|p| p.is_file()) else {
        return bad("Набор иконок не найден");
    };
    if let Err(e) = fs::remove_file(path) {
        return bad(format!("Не удалось удалить набор: {e}"));
    }
    // Набор мог быть и у темы: новый номер изменений заставит панель перечитать иконки.
    let choice = app.store.with(|s| s.panel.icons.active.clone());
    activate(&app, if choice == id { "" } else { &choice });
    reply(StatusCode::OK, json!({ "ok": true }))
}

// ——— Меню настроек ———

fn clean_menu(menu: PanelMenuSettings) -> Result<PanelMenuSettings, String> {
    if menu.groups.len() > 30 || menu.hidden.len() > 200 || menu.groups.iter().map(|g| g.items.len()).sum::<usize>() > 200 {
        return Err("Слишком много пунктов в меню".into());
    }
    let mut seen = BTreeSet::new();
    let mut url = |u: &String| {
        let ok = u.len() <= 120 && u.starts_with('/') && u.bytes().all(|b| b.is_ascii_alphanumeric() || b"/#-_.%".contains(&b));
        if ok && seen.insert(u.clone()) { Ok(u.clone()) } else { Err(format!("Неверный пункт меню: {}", u.chars().take(60).collect::<String>())) }
    };
    let mut keys = BTreeSet::new();
    let mut groups = Vec::new();
    for g in &menu.groups {
        let key = label(&g.key, "");
        if key.is_empty() || !keys.insert(key.clone()) {
            return Err("Неверный раздел меню".into());
        }
        groups.push(MenuGroup { title: label(&g.title, &key), key, items: g.items.iter().map(&mut url).collect::<Result<_, _>>()? });
    }
    let hidden = menu.hidden.into_iter().filter(|u| seen.contains(u)).collect::<BTreeSet<_>>().into_iter().collect();
    Ok(PanelMenuSettings { groups, hidden })
}

pub async fn menu_put(State(app): State<App>, Tree(menu): Tree<PanelMenuSettings>) -> Response {
    let menu = match clean_menu(menu) {
        Ok(m) => m,
        Err(e) => return bad(e),
    };
    match app.store.update(|s| {
        s.panel.menu = menu.clone();
        Ok::<(), std::io::Error>(())
    }) {
        Ok::<(), std::io::Error>(()) => reply(StatusCode::OK, json!({ "ok": true, "menu": menu })),
        Err(e) => bad(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_colour_icons_follow_the_text_colour() {
        // Material: чёрная заливка по умолчанию.
        let material = clean_svg(r#"<svg xmlns="http://www.w3.org/2000/svg" height="24" viewBox="0 0 24 24" width="24"><path d="M0 0h24v24H0z" fill="none"/><path d="M10 20v-6h4v6"/></svg>"#).unwrap();
        assert_eq!(
            material,
            r#"<g fill="currentColor" stroke="none" stroke-linecap="butt" stroke-linejoin="miter" stroke-width="1"><path d="M0 0h24v24H0z" fill="none"/><path d="M10 20v-6h4v6"/></g>"#
        );
        // Lucide: линии; пустую заливку не пишем, чтобы панель могла закрасить «лайк».
        let lucide = clean_svg(r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/></svg>"#).unwrap();
        assert!(lucide.starts_with(r#"<g stroke="currentColor" stroke-linecap="round""#), "{lucide}");
        // Один свой цвет заменяем цветом текста: иначе на тёмной теме его не видно.
        let solar = clean_svg(r##"<svg viewBox="0 0 24 24" fill="none"><path d="M1 1" stroke="#1C274C"/><path opacity=".5" d="M2 2" stroke="#1c274c"/></svg>"##).unwrap();
        assert!(!solar.contains("1c274c") && solar.matches("currentColor").count() == 2 && solar.contains(r#"opacity=".5""#));
        // Многоцветная остаётся цветной, чёрный контур следует за текстом.
        let color = clean_svg(r##"<svg viewBox="0 0 24 24"><path fill="#f00" d="M1 1"/><path fill="#0f0" d="M2 2"/><path fill="#000" d="M3 3"/></svg>"##).unwrap();
        assert!(color.contains("#f00") && color.contains("#0f0") && color.contains(r#"fill="currentColor"/>"#));
    }

    #[test]
    fn any_canvas_fits_the_icon_grid() {
        let phosphor = clean_svg(r#"<svg viewBox="0 0 256 256" fill="currentColor"><path d="M1 1"/></svg>"#).unwrap();
        assert!(phosphor.contains(r#"transform="scale(0.09375) translate(0 0)""#), "{phosphor}");
        let wide = clean_svg(r#"<svg viewBox="10 0 512 384"><path d="M1 1"/></svg>"#).unwrap();
        assert!(wide.contains("translate(-10 64)"), "{wide}");
        assert!(clean_svg(r#"<svg viewBox="0 0 0 24"><path d="M1 1"/></svg>"#).is_err());
        let sized = clean_svg(r#"<svg width="48px" height="48px"><path d="M1 1"/></svg>"#).unwrap();
        assert!(sized.contains("scale(0.5)"));
    }

    #[test]
    fn nothing_active_survives_cleaning() {
        let evil = r##"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY x "y">]><svg viewBox="0 0 24 24" onload="alert(1)">
            <!-- <script> --><script>alert(1)</script><style>.a{fill:none;stroke:#123456;background:url(http://x)}</style>
            <defs><path id="p" d="M9 9"/></defs><foreignObject><img src="x" onerror="alert(1)"/></foreignObject>
            <a href="javascript:alert(1)"><path d="M8 8"/></a><use href="#p"/><image href="http://x/y.png"/>
            <g class="a" clip-path="url(#c)" onclick="alert(1)"><path d="M1 1&quot;/><script>" /><path d='M2 2' style="stroke:url(javascript:1);fill:#fff;opacity:.4"/><title>t</title></g>
            <text>hi</text></svg>"##;
        let clean = clean_svg(evil).unwrap();
        for bad in ["script", "alert", "href", "http", "url(", "on", "&", "<title", "image", "M8 8", "M9 9", "hi"] {
            let hay = clean.replace("nonzero", "").replace("none", "").replace("currentColor", "");
            assert!(!hay.contains(bad), "{bad}: {clean}");
        }
        assert!(clean.contains("M2 2") && clean.contains(r#"opacity=".4""#));
        assert_eq!(clean.matches("<g").count(), clean.matches("</g>").count());
        for broken in ["", "<html></html>", "<svg", "<svg viewBox=\"0 0 24 24\"></svg>", "<svg><path d=\"M1 1", "<svg><path d=M1></svg>"] {
            assert!(clean_svg(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn illustrator_classes_are_applied_and_groups_stay_balanced() {
        let ai = clean_svg(r##"<svg id="L" viewBox="0 0 24 24"><defs><style>.cls-1,.cls-2{fill:none;stroke:#231f20;}.cls-2{stroke-width:2px}</style></defs><g><path class="cls-2" d="M1 1"/></g></g><g><line x1="1" x2="2" y1="3" y2="4" class="cls-1"/></svg>"##).unwrap();
        assert!(ai.contains(r#"<path d="M1 1" fill="none" stroke="currentColor" stroke-width="2px"/>"#), "{ai}");
        assert_eq!(ai.matches("<g").count(), ai.matches("</g>").count());
    }

    #[test]
    fn packs_are_stored_and_bad_icons_are_reported() {
        let dir = std::env::temp_dir().join(format!("jarvis-icons-{}", crate::settings::rand_hex(4)));
        let svg = r#"<svg viewBox="0 0 24 24"><path d="M1 1"/></svg>"#;
        let req = |icons: &[(&str, &str)]| ImportReq {
            name: "Мой набор".into(),
            author: String::new(),
            icons: icons.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            activate: true,
        };
        let (mut pack, skipped) = build_pack(&req(&[("home", svg), ("bad", "<b>"), ("../x", svg)])).unwrap();
        assert_eq!((pack.icons.len(), skipped.len()), (1, 2));
        assert!(build_pack(&req(&[("home", "<b></b>")])).is_err());
        fs::create_dir_all(packs_root(&dir)).unwrap();
        for n in 1..4 {
            pack.id = free_pack_id(&dir, &pack.name);
            write_atomic(&pack_path(&dir, &pack.id).unwrap(), &serde_json::to_vec(&pack).unwrap(), 0o644).unwrap();
            assert_eq!(list_packs(&dir).len(), n);
        }
        assert_eq!(read_pack(&dir, &pack.id).unwrap(), pack);
        assert!(read_pack(&dir, "../settings").is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn exported_icons_come_back_unchanged() {
        for src in [
            r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="1" cy="1" r="1"/></svg>"#,
            r##"<svg viewBox="0 0 256 256"><g fill="#f00"><path d="M1 1"/></g><path fill="#0f0" d="M2 2"/></svg>"##,
        ] {
            let shape = clean_svg(src).unwrap();
            assert_eq!(clean_svg(&wrap_shape(&shape)).unwrap(), shape);
        }
    }

    #[test]
    fn theme_carries_its_icons_and_installs_them_once() {
        let dir = std::env::temp_dir().join(format!("jarvis-theme-icons-{}", crate::settings::rand_hex(4)));
        let icons = json!({ "icons": { "home": r##"<svg viewBox="0 0 24 24" fill="none" stroke="#fff"><path d="M1 1"/></svg>"## } });
        assert_eq!(install_embedded(&dir, &Value::Null, "Тема").unwrap(), "");
        let id = install_embedded(&dir, &icons, "Стандарт").unwrap();
        assert!(exists(&dir, &id) && !exists(&dir, "../x"));
        assert_eq!(read_pack(&dir, &id).unwrap().name, "Стандарт");
        // Экспорт и повторный импорт не плодят копии.
        let file = embedded(&dir, &id).unwrap();
        assert_eq!(install_embedded(&dir, &file, "Другая").unwrap(), id);
        assert_eq!(list_packs(&dir).len(), 1);
        assert!(install_embedded(&dir, &json!({ "icons": { "home": "<b/>" } }), "x").is_err());
        assert!(!RESERVED.contains(&free_pack_id(&dir, "standard").as_str()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn menu_rejects_foreign_links_and_duplicates() {
        let menu = |items: &[&str], hidden: &[&str]| PanelMenuSettings {
            groups: vec![MenuGroup { key: "Колонка".into(), title: "  ".into(), items: items.iter().map(|s| s.to_string()).collect() }],
            hidden: hidden.iter().map(|s| s.to_string()).collect(),
        };
        let ok = clean_menu(menu(&["/speaker#audio", "/plugins/smart-life"], &["/plugins/smart-life", "/gone"])).unwrap();
        assert_eq!(ok.groups[0].title, "Колонка");
        assert_eq!(ok.hidden, ["/plugins/smart-life"]);
        for bad in [&["https://x"][..], &["/a", "/a"], &["/a b"], &["/\"onclick"]] {
            assert!(clean_menu(menu(bad, &[])).is_err(), "{bad:?}");
        }
        assert_eq!(clean_menu(PanelMenuSettings::default()).unwrap(), PanelMenuSettings::default());
    }
}
