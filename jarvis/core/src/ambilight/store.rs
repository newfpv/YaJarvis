//! The presence of settings.json commits migration. Preset names are JSON keys, never paths.
use super::engine::Settings;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const LIMIT: u64 = 65536;
const ID: &str = "orion-ambilight";
const SETTINGS: &str = "settings.json";
const PRESETS: &str = "presets.json";

// Pin each directory while opening its children, including the plugin-controlled data/.
fn fd_path(file: &File) -> PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}
fn directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}
fn read(path: &Path, limit: u64) -> io::Result<Option<Value>> {
    Ok(read_pinned(path, limit)?.map(|(_, value)| value))
}
// Inspect before reading: even a device node must never be opened for I/O.
fn read_pinned(path: &Path, limit: u64) -> io::Result<Option<(File, Value)>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_PATH)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > limit {
        return Err(io::Error::other("Недопустимый файл подсветки"));
    }
    let mut bytes = Vec::new();
    File::open(fd_path(&file))?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("Файл слишком велик"));
    }
    Ok(Some((file, serde_json::from_slice(&bytes)?)))
}

pub(super) struct Store(File);
impl Store {
    pub fn open(root: &Path) -> Result<(Self, Settings), String> {
        let path = root.join("ambilight");
        match fs::create_dir(&path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.to_string()),
            _ => {}
        }
        let store = Self(directory(&path).map_err(|e| e.to_string())?);
        let settings = match read(&store.path(SETTINGS), LIMIT).map_err(|e| e.to_string())? {
            Some(v) => Settings::parse(&v)?,
            None => store.import(root)?,
        };
        Ok((store, settings))
    }
    fn path(&self, name: &str) -> PathBuf {
        fd_path(&self.0).join(name)
    }
    fn import(&self, root: &Path) -> Result<Settings, String> {
        let path = root.join("plugins.json");
        let state = match read_pinned(&path, 8 << 20).map_err(|e| e.to_string())? {
            Some((file, v)) if crate::secrets::has_encrypted(&v[ID]) => {
                // Decrypt the checked inode, not a path that could have changed since validation.
                crate::secrets::read_decrypted_migrating(root, &fd_path(&file))
                    .ok_or("Настройки плагина недоступны")?
            }
            Some((_, v)) => v,
            None => Value::Null,
        };
        let plugin = &state[ID];
        let mut settings = Settings::parse(plugin.get("settings").unwrap_or(&json!({})))?;
        let mut presets = json!({});
        let legacy = directory(&root.join("plugins"))
            .and_then(|d| directory(&fd_path(&d).join(ID)))
            .and_then(|d| directory(&fd_path(&d).join("data")));
        if let Ok(dir) = legacy {
            let path = fd_path(&dir);
            if let Ok(Some(v)) = read(&path.join("selection.json"), LIMIT)
                && let Ok(base) = Settings::parse(&v["base"])
                && json!(base) == json!(settings)
                && let Ok(selected) = Settings::parse(&v["selected"])
            {
                settings = selected;
            }
            if let Ok(Some(Value::Object(mut map))) = read(&path.join(PRESETS), LIMIT) {
                map.retain(|name, v| {
                    super::api::preset_name(&json!(name)).is_ok()
                        && super::api::merge(&settings, v, true).is_ok()
                });
                presets = Value::Object(map);
            }
        }
        if read(&self.path(PRESETS), LIMIT)
            .map_err(|e| e.to_string())?
            .is_none()
        {
            self.save_presets(&presets)?;
        }
        if !plugin.is_object() || plugin["enabled"] == false || plugin["removed"] == true {
            settings.enabled = false;
        }
        self.save(&settings)?;
        Ok(settings)
    }
    pub fn presets(&self) -> Result<Value, String> {
        read(&self.path(PRESETS), LIMIT)
            .map_err(|e| e.to_string())
            .map(|v| v.unwrap_or_else(|| json!({})))
    }
    pub fn save_presets(&self, v: &Value) -> Result<(), String> {
        self.write(PRESETS, v).map_err(|e| e.to_string())
    }
    pub fn save(&self, s: &Settings) -> Result<(), String> {
        self.write(SETTINGS, &json!(s)).map_err(|e| e.to_string())
    }
    fn write(&self, name: &str, value: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec(value)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::Error::other("Слишком много пресетов"));
        }
        let tmp = self.path(&format!(".{}.tmp", crate::settings::rand_hex(12)));
        let mut f = OpenOptions::new()
            .write(true)
            .mode(0o600)
            .create_new(true)
            .open(&tmp)?;
        let result = f
            .write_all(&bytes)
            .and_then(|_| f.sync_all())
            .and_then(|_| fs::rename(&tmp, self.path(name)));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        } else if let Err(e) = self.0.sync_all() {
            log::warn!("ambilight sync: {e}");
        }
        result
    }
}
