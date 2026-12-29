//! Шифрование ключей и токенов на диске и очистка резервных копий.
//!
//! Ключ установки лежит рядом с настройками (`secrets.key`, 0600) и никогда не попадает
//! в резервную копию. Наружу (в память, плагинам, в панель) значения отдаются открытым текстом.
//!
//! Ядра до 0.11.9 шифра не понимают. Пока на колонке лежит прежняя сборка или ждёт установки другая,
//! файлы остаются открытыми: после отката ни один ключ не пропадёт.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub use jarvis_station::secrets::{
    is_public_section, is_secret_key, is_secret_payload, keep_local_backup_setting, keep_local_when_secrets_empty, preserve_secrets, redact_json,
};

pub const KEY_FILE: &str = "secrets.key";
const PREFIX: &str = "enc:v1:";
const TAG_LEN: usize = 16;

#[derive(Clone)]
pub struct SecretBox {
    key: [u8; 32],
    dir: PathBuf,
}

/// Может ли после этой записи запуститься другая сборка ядра.
fn other_core_may_start(data_dir: &Path) -> bool {
    [jarvis_station::PREVIOUS, jarvis_station::PENDING, jarvis_station::NEXT].iter().any(|name| data_dir.join(name).exists())
}

impl SecretBox {
    /// Открыть ключ установки или создать новый. Повреждённый ключ откладывается в сторону:
    /// старые шифры станут пустыми, но колонка продолжит работать.
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        let path = data_dir.join(KEY_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => {
                if let Some(key) = decode_key(text.trim()) {
                    return Ok(Self { key, dir: data_dir.into() });
                }
                let bad = data_dir.join(format!("{KEY_FILE}.bad-{}", crate::settings::rand_hex(4)));
                fs::rename(&path, &bad)?;
                log::warn!("секреты: повреждённый ключ отложен в {}", bad.display());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(io::Error::other)?;
        let text: String = key.iter().map(|b| format!("{b:02x}")).collect();
        fs::create_dir_all(data_dir)?;
        crate::settings::write_atomic(&path, text.as_bytes(), 0o600)?;
        Ok(Self { key, dir: data_dir.into() })
    }

    /// Прочитать существующий ключ без создания и переименования файлов.
    /// `None` — ключа нет; ошибка — ключ повреждён.
    pub fn open_existing(data_dir: &Path) -> io::Result<Option<Self>> {
        let path = data_dir.join(KEY_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => decode_key(text.trim())
                .map(|key| Some(Self { key, dir: data_dir.into() }))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "повреждён secrets.key")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn aead(&self) -> LessSafeKey {
        LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &self.key).expect("ключ 32 байта"))
    }

    pub fn encrypt(&self, plaintext: &str) -> io::Result<String> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(io::Error::other)?;
        let mut buf = plaintext.as_bytes().to_vec();
        self.aead()
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
            .map_err(|_| io::Error::other("шифрование секрета"))?;
        let mut raw = Vec::with_capacity(NONCE_LEN + buf.len());
        raw.extend_from_slice(&nonce);
        raw.extend_from_slice(&buf);
        Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(raw)))
    }

    fn decrypt(&self, stored: &str) -> Option<String> {
        let raw = URL_SAFE_NO_PAD.decode(stored.strip_prefix(PREFIX)?).ok()?;
        if raw.len() < NONCE_LEN + TAG_LEN {
            return None;
        }
        let (nonce, ciphertext) = raw.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce.try_into().ok()?;
        let mut buf = ciphertext.to_vec();
        let plain = self
            .aead()
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
            .ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }

    /// Зашифровать все строки под чувствительными ключами (и вложенные в них).
    pub fn encrypt_json(&self, value: &mut Value) {
        if !other_core_may_start(&self.dir) {
            encrypt_node(self, value, false);
        }
    }

    /// Расшифровать все значения `enc:v1:` на любой глубине. Нечитаемые значения заменяются
    /// пустой строкой; возвращается их число.
    pub fn decrypt_json(&self, value: &mut Value) -> usize {
        decrypt_node(self, value)
    }

    /// Есть ли в JSON открытые секреты.
    pub fn needs_encryption(value: &Value) -> bool {
        needs_encryption(value, false)
    }
}

/// Пора ли зашифровать открытые секреты этого файла.
pub fn to_seal(data_dir: &Path, value: &Value) -> bool {
    SecretBox::needs_encryption(value) && !other_core_may_start(data_dir)
}

fn decode_key(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

fn encrypt_node(sb: &SecretBox, value: &mut Value, inside: bool) {
    match value {
        Value::String(s) if inside && !s.is_empty() && !s.starts_with(PREFIX) => {
            if let Ok(encrypted) = sb.encrypt(s) {
                *s = encrypted;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| encrypt_node(sb, item, inside)),
        Value::Object(map) => {
            for (key, child) in map.iter_mut().filter(|(key, _)| !is_public_section(key)) {
                encrypt_node(sb, child, inside || is_secret_key(key));
            }
        }
        _ => {}
    }
}

fn decrypt_node(sb: &SecretBox, value: &mut Value) -> usize {
    match value {
        Value::String(s) if s.starts_with(PREFIX) => match sb.decrypt(s) {
            Some(plain) => {
                *s = plain;
                0
            }
            None => {
                s.clear();
                1
            }
        },
        Value::Array(items) => items.iter_mut().map(|item| decrypt_node(sb, item)).sum(),
        Value::Object(map) => map.values_mut().map(|child| decrypt_node(sb, child)).sum(),
        _ => 0,
    }
}

fn needs_encryption(value: &Value, inside: bool) -> bool {
    match value {
        Value::String(s) => inside && !s.is_empty() && !s.starts_with(PREFIX),
        Value::Array(items) => items.iter().any(|item| needs_encryption(item, inside)),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| !is_public_section(key))
            .any(|(key, child)| needs_encryption(child, inside || is_secret_key(key))),
        _ => false,
    }
}

/// Прочитать JSON с диска, расшифровав секреты. `None` — файла нет или он не JSON.
pub fn read_decrypted(data_dir: &Path, path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    let mut value: Value = serde_json::from_slice(&bytes).ok()?;
    match SecretBox::open_existing(data_dir) {
        Ok(Some(sb)) => {
            let failed = sb.decrypt_json(&mut value);
            if failed > 0 {
                log::warn!("секреты: {} значений не расшифровано в {}", failed, path.display());
            }
        }
        Ok(None) => {
            if has_encrypted(&value) {
                return None;
            }
        }
        Err(error) => {
            log::warn!("секреты: ключ не прочитан для {}: {error}", path.display());
            return None;
        }
    }
    Some(value)
}

pub fn has_encrypted(value: &Value) -> bool {
    match value {
        Value::String(s) => s.starts_with(PREFIX),
        Value::Array(items) => items.iter().any(has_encrypted),
        Value::Object(map) => map.values().any(has_encrypted),
        _ => false,
    }
}

/// Прочитать JSON и сразу зашифровать открытые секреты на диске (миграция после старых копий).
pub fn read_decrypted_migrating(data_dir: &Path, path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    let mut value: Value = serde_json::from_slice(&bytes).ok()?;
    let dirty = to_seal(data_dir, &value);
    let sb = SecretBox::open(data_dir).ok()?;
    let failed = sb.decrypt_json(&mut value);
    if failed > 0 {
        log::warn!("секреты: {} значений не расшифровано в {}", failed, path.display());
    }
    if dirty || failed > 0 {
        if let Err(error) = write_encrypted_with(&sb, path, &value, false) {
            log::warn!("секреты: не удалось перешифровать {}: {error}", path.display());
        }
    }
    Some(value)
}

/// Зашифровать открытые секреты в уже существующем файле, если они там остались.
pub fn migrate_file_if_plaintext(data_dir: &Path, path: &Path) {
    let Ok(bytes) = fs::read(path) else { return };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else { return };
    if !to_seal(data_dir, &value) {
        return;
    }
    if let Err(error) = write_encrypted(data_dir, path, &value, false) {
        log::warn!("секреты: не удалось зашифровать {}: {error}", path.display());
    }
}

/// Зашифровать JSON для записи на диск (настройки, plugins.json, хранилища плагинов).
pub fn encrypt_value(data_dir: &Path, value: &mut Value) -> io::Result<()> {
    SecretBox::open(data_dir)?.encrypt_json(value);
    Ok(())
}

/// Записать JSON с зашифрованными секретами атомарно.
pub fn write_encrypted(data_dir: &Path, path: &Path, value: &Value, compact: bool) -> io::Result<()> {
    let sb = SecretBox::open(data_dir)?;
    write_encrypted_with(&sb, path, value, compact)
}

fn write_encrypted_with(sb: &SecretBox, path: &Path, value: &Value, compact: bool) -> io::Result<()> {
    let mut value = value.clone();
    sb.encrypt_json(&mut value);
    let bytes = if compact {
        serde_json::to_vec(&value).map_err(io::Error::other)?
    } else {
        serde_json::to_vec_pretty(&value).map_err(io::Error::other)?
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::settings::write_atomic(path, &bytes, 0o600)
}

/// Файлы, в которых ядро шифрует ключи.
fn own_files(data_dir: &Path) -> Vec<PathBuf> {
    let mut files = vec![data_dir.join("settings.json"), data_dir.join("plugins.json")];
    let stores = fs::read_dir(data_dir.join("plugins-data")).into_iter().flatten().flatten().map(|entry| entry.path());
    files.extend(stores.filter(|path| path.extension().is_some_and(|ext| ext == "json")));
    files
}

/// Записать ключи открытым текстом: дальше может запуститься сборка, которая шифра не понимает.
/// Файл с нечитаемым шифром не трогаем, чтобы не стереть ключ совсем.
pub fn open_files(data_dir: &Path) -> io::Result<()> {
    let Some(sb) = SecretBox::open_existing(data_dir)? else { return Ok(()) };
    for path in own_files(data_dir) {
        let Some(mut value) = fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) else { continue };
        if has_encrypted(&value) && sb.decrypt_json(&mut value) == 0 {
            let bytes = serde_json::to_vec_pretty(&value).map_err(io::Error::other)?;
            crate::settings::write_atomic(&path, &bytes, 0o600)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jarvis-secrets-{tag}-{}", crate::settings::rand_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn encrypts_sensitive_fields_and_roundtrips() {
        let dir = temp_dir("rt");
        let sb = SecretBox::open(&dir).unwrap();
        let original = json!({
            "openai_key": "sk-secret",
            "gemini_keys": ["g-secret-1", "g-secret-2"],
            "profiles": [{"name": "Кухня", "wake_words": ["jarvis"]}],
            "chatgpt_accounts": [{"id": "a1", "auth": {"refresh": "r-secret", "email": "me@example.com"}}],
            "home_assistant": {"url": "http://ha", "token": "ha-secret"},
            "plugins": {"youtube": {"enabled": true, "settings": {"token": "yt-secret"}}}
        });
        let mut disk = original.clone();
        sb.encrypt_json(&mut disk);
        let text = serde_json::to_string(&disk).unwrap();
        for secret in ["sk-secret", "g-secret-1", "g-secret-2", "r-secret", "ha-secret", "yt-secret", "me@example.com"] {
            assert!(!text.contains(secret), "секрет остался на диске: {secret}");
        }
        assert!(disk["profiles"][0]["name"] == "Кухня");
        assert!(disk["home_assistant"]["url"] == "http://ha");
        assert!(disk["plugins"]["youtube"]["enabled"] == true);
        assert!(!SecretBox::needs_encryption(&disk));
        let mut back = disk.clone();
        assert_eq!(sb.decrypt_json(&mut back), 0);
        assert_eq!(back, original);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rollback_never_loses_a_key() {
        let dir = temp_dir("rollback");
        let settings = dir.join("settings.json");
        let raw = || fs::read_to_string(&settings).unwrap();
        let value = json!({"openai_key": "sk-secret"});
        write_encrypted(&dir, &settings, &value, false).unwrap();
        assert!(!raw().contains("sk-secret"));
        // Ставится другая сборка: ключи снова открыты, и новые записи их не прячут.
        fs::write(dir.join(jarvis_station::PENDING), "{}").unwrap();
        open_files(&dir).unwrap();
        assert!(raw().contains("sk-secret"));
        write_encrypted(&dir, &settings, &value, false).unwrap();
        assert!(raw().contains("sk-secret"));
        // Она запустилась, но прежняя ещё лежит рядом: откат возможен.
        fs::remove_file(dir.join(jarvis_station::PENDING)).unwrap();
        fs::write(dir.join(jarvis_station::PREVIOUS), "old").unwrap();
        assert_eq!(read_decrypted_migrating(&dir, &settings).unwrap(), value);
        assert!(raw().contains("sk-secret"));
        // Испытание закончилось.
        fs::remove_file(dir.join(jarvis_station::PREVIOUS)).unwrap();
        migrate_file_if_plaintext(&dir, &settings);
        assert!(!raw().contains("sk-secret"));
        assert_eq!(read_decrypted(&dir, &settings).unwrap(), value);
        // Нечитаемый шифр при открытии не стирается.
        fs::write(dir.join(KEY_FILE), "11".repeat(32)).unwrap();
        let before = raw();
        open_files(&dir).unwrap();
        assert_eq!(raw(), before);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn tampered_or_foreign_ciphertext_becomes_empty() {
        let a = temp_dir("a");
        let b = temp_dir("b");
        let sb = SecretBox::open(&a).unwrap();
        let mut value = json!({"openai_key": "sk-secret"});
        sb.encrypt_json(&mut value);
        let mut foreign = value.clone();
        let other = SecretBox::open(&b).unwrap();
        assert_eq!(other.decrypt_json(&mut foreign), 1);
        assert_eq!(foreign["openai_key"], "");
        let s = value["openai_key"].as_str().unwrap().to_string();
        let mut broken = json!({"openai_key": format!("{}x", &s[..s.len() - 1])});
        assert_eq!(sb.decrypt_json(&mut broken), 1);
        assert_eq!(broken["openai_key"], "");
        let _ = fs::remove_dir_all(a);
        let _ = fs::remove_dir_all(b);
    }

    #[test]
    fn backup_redaction_and_local_secret_preservation() {
        let local = json!({
            "theme": "old",
            "openai_key": "local-key",
            "chatgpt_accounts": [{"id": "a1", "email": "local@example.com", "auth": {"refresh": "local-refresh"}}],
            "plugins": {"telegram": {"enabled": true, "settings": {"bot_token": "local-bot"}}}
        });
        let mut backup = json!({
            "theme": "new",
            "openai_key": "backup-key",
            "chatgpt_accounts": [{"id": "a1", "email": "backup@example.com", "auth": {"refresh": "backup-refresh"}}],
            "plugins": {"telegram": {"enabled": false, "settings": {"bot_token": "backup-bot"}}, "new": {"enabled": true, "settings": {"token": "from-backup"}}}
        });
        redact_json(&mut backup);
        let text = serde_json::to_string(&backup).unwrap();
        for secret in ["backup-key", "backup-refresh", "backup-bot", "from-backup", "backup@example.com"] {
            assert!(!text.contains(secret), "секрет остался в бэкапе: {secret}");
        }
        preserve_secrets(&local, &mut backup);
        assert_eq!(backup["theme"], "new");
        assert_eq!(backup["openai_key"], "local-key");
        assert_eq!(backup["chatgpt_accounts"][0]["auth"]["refresh"], "local-refresh");
        assert_eq!(backup["chatgpt_accounts"][0]["email"], "local@example.com");
        assert_eq!(backup["plugins"]["telegram"]["enabled"], false);
        assert_eq!(backup["plugins"]["telegram"]["settings"]["bot_token"], "local-bot");
        assert_eq!(backup["plugins"]["new"]["settings"]["token"], "");
    }

    #[test]
    fn corrupt_key_is_quarantined_and_replaced() {
        let dir = temp_dir("key");
        fs::write(dir.join(KEY_FILE), b"not-a-key").unwrap();
        let sb = SecretBox::open(&dir).unwrap();
        let encrypted = sb.encrypt("hello").unwrap();
        assert_eq!(sb.decrypt(&encrypted).as_deref(), Some("hello"));
        let bad: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("secrets.key.bad-"))
            .collect();
        assert_eq!(bad.len(), 1);
        let _ = fs::remove_dir_all(dir);
    }
}
