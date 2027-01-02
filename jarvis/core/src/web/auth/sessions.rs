use crate::settings::rand_hex;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, RwLock},
};

pub(super) const LIFETIME: i64 = 30 * 24 * 3600;
const RENEW_AFTER: i64 = 24 * 3600;
const MAX_SESSIONS: usize = 128;
pub(crate) const FILE_NAME: &str = "panel-sessions.json";

#[derive(Clone, Default, Deserialize, Serialize)]
struct Records {
    generation: String,
    expires: BTreeMap<String, i64>,
}

pub(crate) struct Sessions {
    path: PathBuf,
    records: RwLock<Records>,
    writer: Mutex<()>,
    changed: tokio::sync::watch::Sender<()>,
}

fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

fn mac(key: &str, payload: &str, secure: bool) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("hmac");
    mac.update(b"YaJarvis panel session v1\0");
    mac.update(&[u8::from(secure)]);
    mac.update(payload.as_bytes());
    mac
}

fn credential(key: &str, id: &str, expiry: i64, secure: bool) -> String {
    let payload = format!("{expiry}.{id}");
    let tag = hex::encode(mac(key, &payload, secure).finalize().into_bytes());
    format!("{payload}.{tag}")
}

fn verify_credential<'a>(key: &str, token: &'a str, now: i64, secure: bool) -> Option<(&'a str, i64)> {
    let (payload, tag) = token.rsplit_once('.')?;
    let (expiry, id) = payload.split_once('.')?;
    if expiry.len() > 19 || id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let expiry = expiry.parse().ok()?;
    if now > expiry {
        return None;
    }
    let mut bytes = [0; 32];
    hex::decode_to_slice(tag, &mut bytes).ok()?;
    mac(key, payload, secure).verify_slice(&bytes).ok()?;
    Some((id, expiry))
}

impl Sessions {
    pub(crate) fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let records = match fs::read(&path) {
            Ok(raw) => serde_json::from_slice::<Records>(&raw)
                .ok()
                .filter(|records| records.expires.len() <= MAX_SESSIONS)
                .unwrap_or_else(|| {
                    log::warn!("панель: файл входов повреждён, потребуется повторный вход");
                    Records::default()
                }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Records::default(),
            Err(e) => {
                log::warn!("панель: не удалось прочитать файл входов: {e}");
                Records::default()
            }
        };
        Self { path, records: RwLock::new(records), writer: Mutex::new(()), changed: tokio::sync::watch::channel(()).0 }
    }

    pub(crate) fn changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.changed.subscribe()
    }

    // Держим блокировку writer, но оставляем чтение действующих входов доступным во время записи.
    fn save(&self, records: Records) -> io::Result<()> {
        jarvis_station::atomic(&self.path, &serde_json::to_vec(&records)?)?;
        *self.records.write().unwrap() = records;
        self.changed.send_replace(());
        Ok(())
    }

    pub(super) fn issue(
        &self,
        now: i64,
        presented: &[&str],
        secure: bool,
        current_key: impl FnOnce() -> Option<String>,
    ) -> io::Result<Option<String>> {
        let _writer = self.writer.lock().unwrap();
        let Some(key) = current_key() else { return Ok(None) };
        let generation = digest(&key);
        let mut next = self.records.read().unwrap().clone();
        if next.generation != generation {
            next = Records { generation, expires: BTreeMap::new() };
        }
        next.expires.retain(|_, expiry| *expiry >= now);
        for (id, _) in presented.iter().filter_map(|token| verify_credential(&key, token, now, secure)) {
            next.expires.remove(&digest(id));
        }
        if next.expires.len() >= MAX_SESSIONS
            && let Some(oldest) = next.expires.iter().min_by_key(|(_, expiry)| *expiry).map(|(id, _)| id.clone())
        {
            next.expires.remove(&oldest);
        }
        let id = rand_hex(32);
        let expiry = now + LIFETIME;
        next.expires.insert(digest(&id), expiry);
        self.save(next)?;
        Ok(Some(credential(&key, &id, expiry, secure)))
    }

    /// Проверить cookie против текущего ключа и реестра активных сессий; возвращает срок действия (`Some(expiry)`).
    pub(super) fn authorize(&self, key: &str, token: &str, now: i64, secure: bool) -> Option<i64> {
        let (id, expiry) = verify_credential(key, token, now, secure)?;
        let current = self.records.read().unwrap();
        if current.generation != digest(key) || *current.expires.get(&digest(id))? < expiry {
            return None;
        }
        Some(expiry)
    }

    pub(super) fn renew(&self, key: &str, token: &str, now: i64, secure: bool) -> io::Result<Option<String>> {
        let Some((id, expiry)) = verify_credential(key, token, now, secure) else { return Ok(None) };
        if !renewal_due(expiry, now) {
            return Ok(None);
        }
        let _writer = self.writer.lock().unwrap();
        let mut next = self.records.read().unwrap().clone();
        if next.generation != digest(key) {
            return Ok(None);
        }
        let Some(saved) = next.expires.get_mut(&digest(id)) else { return Ok(None) };
        if *saved < expiry {
            return Ok(None);
        }
        let new_expiry = now + LIFETIME;
        if *saved < new_expiry && renewal_due(*saved, now) {
            *saved = new_expiry;
            self.save(next)?;
            return Ok(Some(credential(key, id, new_expiry, secure)));
        }
        // Параллельный запрос уже продлил этот вход. Возвращаем тот же срок без новой записи.
        Ok(Some(credential(key, id, *saved, secure)))
    }

    pub(super) fn revoke(&self, key: &str, tokens: &[(&str, bool)], now: i64) -> io::Result<()> {
        let _writer = self.writer.lock().unwrap();
        let mut next = self.records.read().unwrap().clone();
        if next.generation != digest(key) {
            return Ok(());
        }
        let before = next.expires.len();
        for (token, secure) in tokens {
            if let Some((id, _)) = verify_credential(key, token, now, *secure) {
                next.expires.remove(&digest(id));
            }
        }
        if next.expires.len() != before {
            self.save(next)?;
        }
        Ok(())
    }
}

pub(super) fn renewal_due(expiry: i64, now: i64) -> bool {
    expiry - now < LIFETIME - RENEW_AFTER
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;
    const KEY: &str = "test-generation";

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("jarvis-panel-sessions-{}", rand_hex(6)));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn open(&self) -> Sessions {
            Sessions::open(&self.0)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn issue(store: &Sessions, now: i64, previous: Option<&str>) -> String {
        store.issue(now, &previous.into_iter().collect::<Vec<_>>(), false, || Some(KEY.into())).unwrap().unwrap()
    }

    #[test]
    fn logout_revokes_all_credentials_for_one_session_across_restart() {
        let dir = TestDir::new();
        let store = dir.open();
        let first = issue(&store, NOW, None);
        let second = issue(&store, NOW, None);
        assert_ne!(first, second);

        let later = NOW + RENEW_AFTER + 1;
        let renewed = store.renew(KEY, &first, later, false).unwrap().unwrap();
        assert_ne!(first, renewed);
        store.revoke(KEY, &[(&first, false)], later).unwrap();
        store.revoke(KEY, &[(&first, false)], later).unwrap();
        assert_eq!(store.renew(KEY, &renewed, later, false).unwrap(), None);
        drop(store);

        let store = dir.open();
        assert_eq!(store.authorize(KEY, &first, later, false), None);
        assert_eq!(store.authorize(KEY, &renewed, later, false), None);
        assert!(store.authorize(KEY, &second, later, false).is_some());
        let path = dir.0.join(FILE_NAME);
        let raw = fs::read_to_string(&path).unwrap();
        let (id, _) = verify_credential(KEY, &second, later, false).unwrap();
        assert!(!raw.contains(id));
        assert!(!raw.contains(KEY));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[test]
    fn renewal_keeps_each_cookie_bound_to_its_original_expiry() {
        let dir = TestDir::new();
        let store = dir.open();
        let active = issue(&store, NOW, None);
        let idle = issue(&store, NOW, None);

        assert_eq!(store.renew(KEY, &active, NOW + RENEW_AFTER - 1, false).unwrap(), None);
        let later = NOW + 29 * RENEW_AFTER;
        assert_eq!(store.authorize(KEY, &idle, later, false), Some(NOW + LIFETIME));
        let renewed = store.renew(KEY, &active, later, false).unwrap().unwrap();
        assert_ne!(active, renewed);
        assert_eq!(store.renew(KEY, &active, later + 1, false).unwrap().as_deref(), Some(renewed.as_str()));
        assert_eq!(store.authorize(KEY, &active, later, false), Some(NOW + LIFETIME));
        assert_eq!(store.authorize(KEY, &renewed, later, false), Some(later + LIFETIME));
        drop(store);

        let store = dir.open();
        let old_expiry = NOW + LIFETIME + 1;
        assert_eq!(store.authorize(KEY, &idle, old_expiry, false), None);
        assert_eq!(store.authorize(KEY, &active, old_expiry, false), None);
        assert_eq!(store.renew(KEY, &active, old_expiry, false).unwrap(), None);
        assert_eq!(store.authorize(KEY, &renewed, old_expiry, false), Some(later + LIFETIME));
    }

    #[test]
    fn login_replaces_only_the_session_presented_by_that_client() {
        let dir = TestDir::new();
        let store = dir.open();
        let first = issue(&store, NOW, None);
        let other = issue(&store, NOW, None);
        let old_id = verify_credential(KEY, &first, NOW, false).unwrap().0;

        let replacement = issue(&store, NOW, Some(&first));
        let new_id = verify_credential(KEY, &replacement, NOW, false).unwrap().0;
        assert_ne!(old_id, new_id);
        assert_eq!(store.authorize(KEY, &first, NOW, false), None);
        assert_eq!(store.authorize(KEY, &replacement, NOW, false), Some(NOW + LIFETIME));
        assert_eq!(store.authorize(KEY, &other, NOW, false), Some(NOW + LIFETIME));
    }

    #[test]
    fn http_and_https_logins_are_independent() {
        let dir = TestDir::new();
        let store = dir.open();
        let http = issue(&store, NOW, None);
        let https = store.issue(NOW, &[], true, || Some(KEY.into())).unwrap().unwrap();
        assert_eq!(store.authorize(KEY, &http, NOW, true), None);
        assert_eq!(store.authorize(KEY, &https, NOW, false), None);
        let replacement = store.issue(NOW, &[&https], true, || Some(KEY.into())).unwrap().unwrap();

        assert_eq!(store.authorize(KEY, &https, NOW, true), None);
        assert!(store.authorize(KEY, &replacement, NOW, true).is_some());
        assert!(store.authorize(KEY, &http, NOW, false).is_some());

        store.revoke(KEY, &[(&http, false)], NOW).unwrap();
        assert_eq!(store.authorize(KEY, &http, NOW, false), None);
        assert!(store.authorize(KEY, &replacement, NOW, true).is_some());
        store.revoke(KEY, &[(&replacement, true)], NOW).unwrap();
        assert_eq!(store.authorize(KEY, &replacement, NOW, true), None);
    }

    #[test]
    fn key_rotation_invalidates_existing_sessions() {
        let dir = TestDir::new();
        let store = dir.open();
        let first = issue(&store, NOW, None);
        let second = issue(&store, NOW, None);
        let new_key = "new-generation";
        assert_eq!(store.authorize(new_key, &first, NOW, false), None);
        assert_eq!(store.authorize(new_key, &second, NOW, false), None);

        let current = store.issue(NOW, &[], false, || Some(new_key.into())).unwrap().unwrap();
        drop(store);
        let store = dir.open();
        assert_eq!(store.authorize(KEY, &first, NOW, false), None);
        assert_eq!(store.authorize(new_key, &current, NOW, false), Some(NOW + LIFETIME));
    }

    #[test]
    fn unknown_and_legacy_cookie_values_do_not_authorize() {
        let dir = TestDir::new();
        let store = dir.open();
        issue(&store, NOW, None);
        assert_eq!(store.authorize(KEY, &rand_hex(32), NOW, false), None);
        assert_eq!(store.authorize(KEY, "1700000000.old-format", NOW, false), None);
    }

    #[test]
    fn failed_logout_is_reported_and_can_be_retried() {
        let dir = TestDir::new();
        let store = dir.open();
        let token = issue(&store, NOW, None);
        let temporary = dir.0.join(FILE_NAME).with_extension("write");
        fs::create_dir(&temporary).unwrap();

        assert!(store.revoke(KEY, &[(&token, false)], NOW).is_err());
        assert_eq!(store.authorize(KEY, &token, NOW, false), Some(NOW + LIFETIME));
        assert_eq!(dir.open().authorize(KEY, &token, NOW, false), Some(NOW + LIFETIME));
        fs::remove_dir(temporary).unwrap();
        store.revoke(KEY, &[(&token, false)], NOW).unwrap();
        assert_eq!(dir.open().authorize(KEY, &token, NOW, false), None);
    }
}
