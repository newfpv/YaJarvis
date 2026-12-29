//! Помощники Lua без особых прав: местное время, кодирование и подписи, файлы и модули самого плагина.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use hmac::{Hmac, Mac};
use jiff::{Timestamp, ToSpan, civil, tz::TimeZone};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const FILE_MAX: usize = 1024 * 1024;
/// Весь код плагина вместе с модулями.
const CODE_MAX: usize = 512 * 1024;

fn fail(error: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::external(error.to_string())
}

fn timezone(host: &Weak<Host>) -> TimeZone {
    host.upgrade()
        .and_then(|h| TimeZone::get((h.hooks.info)()["timezone"].as_str()?).ok())
        .unwrap_or(TimeZone::UTC)
}

fn date(ms: i64, tz: TimeZone) -> Result<Value, String> {
    let at = Timestamp::from_millisecond(ms).map_err(|e| e.to_string())?.to_zoned(tz);
    Ok(json!({
        "year": at.year(), "month": at.month(), "day": at.day(),
        "hour": at.hour(), "min": at.minute(), "sec": at.second(),
        "wday": at.weekday().to_monday_one_offset(), "yday": at.day_of_year(),
        "offset": at.offset().seconds() / 60,
        "iso": at.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(),
    }))
}

/// Поля можно выводить за границы, как в os.time: `day = day + 1` это завтра, даже в конце месяца.
fn time(t: &Value, tz: TimeZone) -> Result<i64, String> {
    let get = |name: &str, default: Option<i64>| match t.get(name).filter(|v| !v.is_null()) {
        Some(v) => v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).filter(|n| n.abs() < 1_000_000)
            .ok_or_else(|| format!("{name}: нужно целое число")),
        None => default.ok_or_else(|| format!("не задано поле {name}")),
    };
    let year = get("year", None)?;
    let start = civil::date(i16::try_from(year).ok().filter(|y| (1..9000).contains(y)).ok_or("неверный год")?, 1, 1);
    let local = start
        .at(0, 0, 0, 0)
        .checked_add((get("month", Some(1))? - 1).months())
        .and_then(|d| d.checked_add((get("day", Some(1)).unwrap_or(1) - 1).days()))
        .map_err(|e| e.to_string())?;
    let (hour, min, sec) = (get("hour", Some(0))?, get("min", Some(0))?, get("sec", Some(0))?);
    get("day", Some(1))?;
    let local = local.checked_add(hour.hours().minutes(min).seconds(sec)).map_err(|e| e.to_string())?;
    Ok(local.to_zoned(tz).map_err(|e| e.to_string())?.timestamp().as_millisecond())
}

fn encoded(lua: &Lua, bytes: &[u8], encoding: Option<String>) -> mlua::Result<mlua::String> {
    match encoding.as_deref().unwrap_or("hex") {
        "hex" => lua.create_string(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        "base64" => lua.create_string(B64.encode(bytes)),
        "raw" => lua.create_string(bytes),
        _ => Err(fail("кодировка: hex, base64 или raw")),
    }
}

/// Файл из папки плагина. `None`, если такого нет; выйти за пределы папки нельзя.
pub fn read(root: &Path, name: &str, max: usize) -> mlua::Result<Option<Vec<u8>>> {
    let inside = !name.is_empty() && name.len() <= 200 && !name.contains(['\\', ':', '\0'])
        && name.split('/').all(|part| !matches!(part, "" | "." | ".."));
    if !inside {
        return Err(fail("неверное имя файла"));
    }
    let Ok(path) = root.join(name).canonicalize() else { return Ok(None) };
    if !path.starts_with(root) {
        return Err(fail("файл вне папки плагина"));
    }
    match std::fs::metadata(&path) {
        Ok(m) if !m.is_file() => return Ok(None),
        Ok(m) if m.len() > max as u64 => return Err(fail(format!("файл {name} больше {} КБ", max / 1024))),
        Ok(_) => {}
        Err(e) => return Err(fail(e)),
    }
    std::fs::read(&path).map(Some).map_err(fail)
}

pub fn install(lua: &Lua, api: &Table, host: &Weak<Host>, root: PathBuf, main_len: usize) -> mlua::Result<()> {
    api.set("version", crate::version())?;
    let h = host.clone();
    api.set("date", lua.create_function(move |lua, ms: Option<f64>| {
        let ms = ms.map_or_else(|| Timestamp::now().as_millisecond(), |ms| ms as i64);
        lua.to_value(&date(ms, timezone(&h)).map_err(fail)?)
    })?)?;
    let h = host.clone();
    api.set("time", lua.create_function(move |lua, t: Table| {
        time(&lua.from_value(mlua::Value::Table(t))?, timezone(&h)).map_err(fail)
    })?)?;
    let base64 = lua.create_table()?;
    base64.set("encode", lua.create_function(|_, data: mlua::String| Ok(B64.encode(data.as_bytes())))?)?;
    base64.set("decode", lua.create_function(|lua, text: String| {
        // Подходит и вариант для адресов (- и _), и запись без знаков равенства.
        let text: String = text.chars().filter(|c| !c.is_whitespace() && *c != '=')
            .map(|c| match c { '-' => '+', '_' => '/', c => c }).collect();
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(text).map_err(|_| fail("неверный base64"))?;
        lua.create_string(bytes)
    })?)?;
    api.set("base64", base64)?;
    api.set("sha256", lua.create_function(|lua, (data, encoding): (mlua::String, Option<String>)| {
        encoded(lua, &Sha256::digest(data.as_bytes()), encoding)
    })?)?;
    api.set("hmac_sha256", lua.create_function(|lua, (key, data, encoding): (mlua::String, mlua::String, Option<String>)| {
        let mut mac = Hmac::<Sha256>::new_from_slice(&key.as_bytes()).map_err(fail)?;
        mac.update(&data.as_bytes());
        encoded(lua, &mac.finalize().into_bytes(), encoding)
    })?)?;
    let dir = root.clone();
    api.set("file", lua.create_function(move |lua, name: String| {
        read(&dir, &name, FILE_MAX)?.map(|bytes| lua.create_string(bytes)).transpose()
    })?)?;

    let loaded = lua.create_table()?;
    let left = Mutex::new(CODE_MAX.saturating_sub(main_len));
    lua.globals().set("require", lua.create_function(move |lua, name: String| {
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)) {
            return Err(fail("имя модуля: латинские буквы, цифры, _, - и точка между папками"));
        }
        match loaded.get::<mlua::Value>(name.as_str())? {
            mlua::Value::Nil => {}
            mlua::Value::LightUserData(_) => return Err(fail(format!("модули ждут друг друга: {name}"))),
            ready => return Ok(ready),
        }
        let file = format!("{}.lua", name.replace('.', "/"));
        let source = read(&root, &file, CODE_MAX)?.ok_or_else(|| fail(format!("в плагине нет файла {file}")))?;
        {
            let mut left = left.lock().unwrap();
            *left = left.checked_sub(source.len()).ok_or_else(|| fail("код плагина больше 512 КБ"))?;
        }
        loaded.set(name.as_str(), mlua::Value::LightUserData(mlua::LightUserData(std::ptr::null_mut())))?;
        let result = lua.load(&source).set_name(&file).set_mode(mlua::ChunkMode::Text).eval::<mlua::Value>();
        let value = match result {
            Ok(mlua::Value::Nil) => mlua::Value::Boolean(true),
            Ok(value) => value,
            Err(e) => {
                loaded.set(name.as_str(), mlua::Value::Nil)?;
                return Err(e);
            }
        };
        loaded.set(name.as_str(), value.clone())?;
        Ok(value)
    })?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_survives_month_ends_and_clock_changes() {
        let moscow = || TimeZone::get("Europe/Moscow").unwrap();
        let d = date(1_798_476_249_000, moscow()).unwrap();
        assert_eq!((d["iso"].as_str(), d["wday"].as_i64(), d["offset"].as_i64()), (Some("2026-12-28T19:44:09+03:00"), Some(1), Some(180)));
        assert_eq!(time(&d, moscow()).unwrap(), 1_798_476_249_000);
        // «Завтра в восемь» 31 декабря — это уже следующий год.
        let next = time(&json!({"year": 2026, "month": 12, "day": 32, "hour": 8}), moscow()).unwrap();
        assert_eq!(date(next, moscow()).unwrap()["iso"], "2027-01-01T08:00:00+03:00");
        // Часы перевели ночью, а восемь утра остались восемью.
        let berlin = || TimeZone::get("Europe/Berlin").unwrap();
        let summer = time(&json!({"year": 2027, "month": 3, "day": 28, "hour": 8}), berlin()).unwrap();
        assert_eq!(date(summer, berlin()).unwrap()["iso"], "2027-03-28T08:00:00+02:00");
        for bad in [json!({}), json!({"year": 0}), json!({"year": 2026, "day": "x"}), json!({"year": 2026, "hour": 1e12})] {
            assert!(time(&bad, TimeZone::UTC).is_err(), "{bad}");
        }
    }

    #[test]
    fn files_stay_inside_the_plugin() {
        let dir = std::env::temp_dir().join(format!("jarvis-lua-file-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(dir.join("me/data")).unwrap();
        std::fs::write(dir.join("secret"), "x").unwrap();
        std::fs::write(dir.join("me/data/a.txt"), "привет").unwrap();
        let root = dir.join("me").canonicalize().unwrap();
        assert_eq!(read(&root, "data/a.txt", 100).unwrap().unwrap(), "привет".as_bytes());
        assert!(read(&root, "data/none", 100).unwrap().is_none() && read(&root, "data", 100).unwrap().is_none());
        assert!(read(&root, "data/a.txt", 3).is_err());
        for bad in ["../secret", "/etc/passwd", "data/../../secret", "", "C:/x", "a\\b", "data//a.txt"] {
            assert!(read(&root, bad, 100).is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("secret"), root.join("link")).unwrap();
            assert!(read(&root, "link", 100).is_err());
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
