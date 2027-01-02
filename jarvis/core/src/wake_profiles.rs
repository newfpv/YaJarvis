//! Named wake models stored separately from the built-in detector.
use crate::{
    fastcmd::norm_text,
    settings::{Store, write_atomic},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

pub const DEFAULT_PHRASE: &str = "Джарвис";
// Panel updates replace only jarvisd. Never depend on the age of the station bundle.
pub const BUILTIN_JARVIS: &[u8] = include_bytes!("../../../models/wake.bin");
/// Подстраховка для «Джарвис». Файл рядом с ядром на давно установленных колонках бывает старым.
pub const BACKUP_JARVIS: &[u8] = include_bytes!("../../../models/wake_oww.bin");
pub const TUNED_MODEL: &str = "plugins/training/data/wake.bin.tuned";
pub const TUNED_PREV: &str = "plugins/training/data/wake.bin.tuned.prev";
pub const MAX_MODEL: usize = 4 << 20;
const MAGIC: &[u8; 4] = b"JWP1";

/// Keep the training plugin's export in sync without replacing a user's own file.
pub fn sync_builtin(data: &Path) -> std::io::Result<()> {
    // Прежние штатные модели: 0.10.11 и 0.11.x.
    const PREVIOUS_STOCK: [&str; 2] = [
        "a6cc039f96f9c3c743ff8c2f3cda7fcbb6bc68ba3228f1c1b7c0c3a8cf9c3f7b",
        "73bf75ddb47993b7c7e75f959454f4f2ecc17ab7217b15280c208ed7cba5a8cf",
    ];
    let path = data.join("wake.bin");
    match fs::read(&path) {
        Ok(bytes) if bytes == BUILTIN_JARVIS || !PREVIOUS_STOCK.contains(&format!("{:x}", Sha256::digest(&bytes)).as_str()) => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    write_atomic(&path, BUILTIN_JARVIS, 0o644)
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub phrase: String,
}

fn dir(data: &Path) -> PathBuf {
    data.join("plugins/training/data/wake-profiles")
}

pub fn phrase(input: &str) -> Result<String, String> {
    let value = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.chars().count() > 48
        || !value.chars().any(char::is_alphabetic)
        || !value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '’'))
    {
        return Err("Введите слово или короткую фразу до 48 символов".into());
    }
    Ok(value)
}

fn model_id(phrase: &str, bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(norm_text(phrase));
    digest.update([0]);
    digest.update(bytes);
    hex::encode(&digest.finalize()[..16])
}

pub fn is_valid_profile_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

pub fn validate_wake_word(data: &Path, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    match trimmed {
        "" | "jarvis" | "alice" | "yandex" => Ok(trimmed.into()),
        _ => {
            if let Some(id) = trimmed.strip_prefix("profile:") {
                if !is_valid_profile_id(id) {
                    return Err("Неверный идентификатор слова активации".into());
                }
                get(data, id).map_err(|_| "Модель выбранного слова не найдена".to_string())?;
                Ok(trimmed.into())
            } else {
                Err("Некорректное слово активации".into())
            }
        }
    }
}

pub fn validate_wake_words(data: &Path, raw: &[String]) -> Result<Vec<String>, String> {
    let mut clean = Vec::with_capacity(raw.len());
    for item in raw {
        let valid = validate_wake_word(data, item)?;
        if !valid.is_empty() && !clean.iter().any(|x| x == &valid) {
            clean.push(valid);
        }
    }
    Ok(clean)
}

pub fn phrase_for_wake_word(data: &Path, wake_word: &str) -> Option<String> {
    match wake_word.trim() {
        "jarvis" => Some(DEFAULT_PHRASE.into()),
        "alice" => Some("Алиса".into()),
        "yandex" => Some("Яндекс".into()),
        other => other
            .strip_prefix("profile:")
            .filter(|id| is_valid_profile_id(id))
            .and_then(|id| get(data, id).ok().map(|(name, _)| name)),
    }
}

fn path(data: &Path, id: &str) -> Result<PathBuf, String> {
    if !is_valid_profile_id(id) {
        return Err("Неверный ID фразы".into());
    }
    Ok(dir(data).join(format!("{id}.bin")))
}

fn header(file: &mut fs::File) -> Result<String, String> {
    let err = |_| "Повреждён профиль активации".to_string();
    let mut meta = [0u8; 6];
    file.read_exact(&mut meta).map_err(err)?;
    let length = u16::from_le_bytes([meta[4], meta[5]]) as usize;
    if &meta[..4] != MAGIC || !(1..=192).contains(&length) {
        return Err("Повреждён профиль активации".into());
    }
    let mut name = vec![0; length];
    file.read_exact(&mut name).map_err(err)?;
    let name = String::from_utf8(name).map_err(|_| "Неверное имя фразы")?;
    if phrase(&name)? != name {
        return Err("Неверное имя фразы".into());
    }
    Ok(name)
}

pub fn get(data: &Path, id: &str) -> Result<(String, Vec<u8>), String> {
    let mut file = fs::File::open(path(data, id)?).map_err(|_| "Модель этой фразы не найдена")?;
    let name = header(&mut file)?;
    let mut model = Vec::new();
    file.take((MAX_MODEL + 1) as u64)
        .read_to_end(&mut model)
        .map_err(|e| e.to_string())?;
    if model.is_empty() || model.len() > MAX_MODEL {
        return Err("Модель фразы неправильного размера".into());
    }
    Ok((name, model))
}

pub fn list(data: &Path) -> Vec<Profile> {
    let mut items = Vec::new();
    if let Ok(entries) = fs::read_dir(dir(data)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file())
                || path.extension().and_then(|e| e.to_str()) != Some("bin")
            {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if let Ok(name) = fs::File::open(&path)
                .map_err(|e| e.to_string())
                .and_then(|mut f| header(&mut f))
            {
                items.push(Profile {
                    id: id.into(),
                    phrase: name,
                });
            }
        }
    }
    items.sort_by(|a, b| a.phrase.cmp(&b.phrase).then_with(|| a.id.cmp(&b.id)));
    items.insert(
        0,
        Profile {
            id: String::new(),
            phrase: DEFAULT_PHRASE.into(),
        },
    );
    items
}

pub fn model(
    data: &Path,
    bytes: &[u8],
    store: &Store,
) -> Result<Box<dyn jarvis_dsp::Wake>, String> {
    let store = store.clone();
    let sensitivity = Box::new(move || store.wake_sensitivity());
    if bytes.starts_with(b"OWWH") || bytes.starts_with(b"OWH2") {
        let features = features(data)?;
        return jarvis_dsp::oww::Oww::load(&features, bytes, sensitivity)
            .map(|d| Box::new(d) as Box<dyn jarvis_dsp::Wake>);
    }
    jarvis_dsp::kws::Kws::load(bytes, sensitivity).map(|d| Box::new(d) as Box<dyn jarvis_dsp::Wake>)
}

pub fn features(data: &Path) -> Result<Vec<u8>, String> {
    let features = fs::File::open(data.join("oww.bin"))
        .map_err(|_| "На колонке нет слоя признаков openWakeWord")?;
    let mut bytes = Vec::new();
    features
        .take((MAX_MODEL + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_MODEL {
        return Err("Файл признаков openWakeWord слишком большой".into());
    }
    Ok(bytes)
}

pub fn save(data: &Path, name: &str, bytes: &[u8], store: &Store) -> Result<Profile, String> {
    let name = phrase(name)?;
    if bytes.is_empty() || bytes.len() > MAX_MODEL {
        return Err("Модель фразы неправильного размера".into());
    }
    model(data, bytes, store)?;
    let id = model_id(&name, bytes);
    fs::create_dir_all(dir(data)).map_err(|e| e.to_string())?;
    let mut profile = Vec::with_capacity(6 + name.len() + bytes.len());
    profile.extend_from_slice(MAGIC);
    profile.extend_from_slice(&(name.len() as u16).to_le_bytes());
    profile.extend_from_slice(name.as_bytes());
    profile.extend_from_slice(bytes);
    write_atomic(&path(data, &id)?, &profile, 0o600).map_err(|e| e.to_string())?;
    Ok(Profile { id, phrase: name })
}

pub fn select(data: &Path, id: &str, store: &Store) -> Result<(), String> {
    if !id.is_empty() {
        let (_, bytes) = get(data, id)?;
        model(data, &bytes, store)?;
    }
    let own = own_phrase(data, id);
    store
        .update(|s| -> std::io::Result<()> {
            let before = std::mem::replace(&mut s.wake_profile, id.into());
            if before != id {
                // Прежнюю «активную фразу» новая заменяет. Слова, которые человек добавил сам, не трогаем.
                let (owner, key) = (std::mem::take(&mut s.wake_profile_owner), format!("profile:{before}"));
                if let Some(p) = s.profiles.iter_mut().find(|p| p.id == owner) {
                    p.wake_words.retain(|w| *w != key);
                }
            }
            bind(s, own);
            Ok(())
        })
        .map_err(|e| e.to_string())
}

fn active(s: &mut crate::settings::Settings) -> Option<&mut crate::settings::Profile> {
    let id = s.active.clone();
    s.profiles.iter_mut().find(|p| p.id == id)
}

/// Ключ своего слова. «Джарвис», обученный заново, остаётся словом «jarvis».
fn own_phrase(data: &Path, id: &str) -> Option<String> {
    let (phrase, _) = get(data, id).ok()?;
    (crate::fastcmd::norm_text(&phrase) != crate::fastcmd::norm_text(DEFAULT_PHRASE)).then(|| format!("profile:{id}"))
}

/// Своё слово принадлежит ассистенту, как и остальные: его видно в настройках, и там же его выключают.
fn bind(s: &mut crate::settings::Settings, own: Option<String>) {
    s.wake_profile_bound = true;
    if let Some(key) = own.filter(|key| !s.has_profile_wake(key))
        && let Some(p) = active(s)
    {
        p.wake_words.push(key);
        s.wake_profile_owner = s.active.clone();
    }
}

/// Один раз для старых настроек: слово, выбранное только в «Обучении слова», отдаём текущему ассистенту.
pub fn bind_selected(data: &Path, store: &Store) -> std::io::Result<()> {
    let (id, bound) = store.with(|s| (s.wake_profile.clone(), s.wake_profile_bound));
    if bound || id.is_empty() {
        return Ok(());
    }
    let own = own_phrase(data, &id);
    store.update(|s| {
        bind(s, own);
        Ok(())
    })
}

pub fn remove(data: &Path, id: &str, store: &Store) -> Result<(), String> {
    let file = path(data, id)?;
    let key = format!("profile:{id}");
    // Держим блокировку чтения Store на время проверки и удаления файла, чтобы
    // параллельный Store::update() (bind_wake_word / save_profile) не успел привязать удаляемую модель.
    store.with(|s| {
        if s.wake_profile == id {
            return Err("Сначала выберите другое слово активации".into());
        }
        if let Some(owner) = s
            .profiles
            .iter()
            .find(|p| p.wake_words.iter().any(|w| w == &key))
            .map(|p| p.name.clone())
        {
            return Err(format!(
                "Это слово назначено ассистенту «{owner}». Сначала уберите его в настройках ассистента."
            ));
        }
        match fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Err("Модель этой фразы не найдена".into()),
            Err(e) => Err(e.to_string()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrase_validation_accepts_allowed_and_rejects_punctuation() {
        assert_eq!(phrase("  Эй   Оскар  ").as_deref(), Ok("Эй Оскар"));
        assert_eq!(phrase("Эй-Оскар").as_deref(), Ok("Эй-Оскар"));
        assert_eq!(phrase("O'Connor").as_deref(), Ok("O'Connor"));
        assert_eq!(phrase("О’Коннор 2").as_deref(), Ok("О’Коннор 2"));
        assert!(phrase("Эй, Оскар").is_err());
        assert!(phrase("Оскар!").is_err());
        assert!(phrase("12345").is_err());
        assert!(phrase("---").is_err());
        assert!(phrase(&"а".repeat(49)).is_err());
    }

    #[test]
    fn concurrent_bind_and_remove_never_leaves_dangling_profile_binding() {
        let root = std::env::temp_dir().join(format!(
            "jarvis-wake-race-{}",
            crate::settings::rand_hex(8)
        ));
        fs::create_dir_all(&root).unwrap();
        let store = std::sync::Arc::new(Store::open(root.join("settings.json")).unwrap());
        let builtin = include_bytes!("../../../models/wake.bin");

        for iter in 0..25 {
            let phrase_name = format!("Тест Орион {iter}");
            let saved = save(&root, &phrase_name, builtin, &store).unwrap();
            let key = format!("profile:{}", saved.id);
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

            let (bind_res, remove_res) = std::thread::scope(|scope| {
                let s1 = store.clone();
                let b1 = barrier.clone();
                let root1 = root.clone();
                let key1 = key.clone();
                let t1 = scope.spawn(move || {
                    b1.wait();
                    s1.update(|st| -> Result<(), std::io::Error> {
                        validate_wake_word(&root1, &key1)
                            .map_err(|e| std::io::Error::new(ErrorKind::InvalidInput, e))?;
                        st.profiles[0].wake_words.push(key1.clone());
                        Ok(())
                    })
                });

                let s2 = store.clone();
                let b2 = barrier.clone();
                let root2 = root.clone();
                let id2 = saved.id.clone();
                let t2 = scope.spawn(move || {
                    b2.wait();
                    remove(&root2, &id2, &s2)
                });

                (t1.join().unwrap(), t2.join().unwrap())
            });

            let is_bound = store.with(|st| st.profiles[0].wake_words.contains(&key));
            let file_exists = get(&root, &saved.id).is_ok();
            // Инвариант: нельзя получить привязку в настройках на уже удалённый файл.
            assert!(!(is_bound && !file_exists), "dangling binding on iter {iter}: bind={bind_res:?}, remove={remove_res:?}");
            assert!(!(bind_res.is_ok() && remove_res.is_ok()), "both succeeded on iter {iter}");

            // Очистка для следующей итерации
            if is_bound {
                store.update(|st| -> std::io::Result<()> {
                    st.profiles[0].wake_words.retain(|w| w != &key);
                    Ok(())
                }).unwrap();
            }
            let _ = remove(&root, &saved.id, &store);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn named_model_can_be_loaded_and_rolled_back_without_touching_builtin() {
        let root = std::env::temp_dir().join(format!(
            "jarvis-wake-profile-{}",
            crate::settings::rand_hex(8)
        ));
        fs::create_dir_all(&root).unwrap();
        let store = Store::open(root.join("settings.json")).unwrap();
        let builtin = include_bytes!("../../../models/wake.bin");
        fs::write(root.join("wake.bin"), builtin).unwrap();

        let first = save(&root, " Привет   Орион ", builtin, &store).unwrap();
        assert!(save(&root, "Привет Орион", b"bad model", &store).is_err());
        assert!(select(&root, "../wake", &store).is_err());
        assert_eq!(validate_wake_word(&root, "alice").as_deref(), Ok("alice"));
        assert_eq!(validate_wake_word(&root, "yandex").as_deref(), Ok("yandex"));
        assert!(validate_wake_word(&root, "unknown").is_err());
        assert!(validate_wake_word(&root, "profile:deadbeef").is_err());
        let bound_key = format!("profile:{}", first.id);
        assert_eq!(validate_wake_word(&root, &bound_key).as_deref(), Ok(bound_key.as_str()));
        assert_eq!(phrase_for_wake_word(&root, &bound_key).as_deref(), Some("Привет Орион"));

        let (listener, _) = crate::wake::Listener::new(&root, &store, false);
        assert_eq!(listener.phrase(), DEFAULT_PHRASE);
        select(&root, &first.id, &store).unwrap();
        let (after_restart, _) = crate::wake::Listener::new(&root, &store, false);
        assert_eq!(after_restart.phrase(), DEFAULT_PHRASE);
        assert!(listener.take_reload(&root, &store, true).is_some());
        assert_eq!(listener.phrase(), "Привет Орион");
        assert!(listener.take_reload(&root, &store, false).is_some());
        assert_eq!(listener.phrase(), DEFAULT_PHRASE);
        assert!(listener.take_reload(&root, &store, true).is_some());
        assert_eq!(listener.phrase(), "Привет Орион");
        assert!(remove(&root, &first.id, &store).is_err());
        // Слово видно у ассистента. Выключили там — колонка на него не отзывается (#375).
        assert!(store.with(|s| s.profiles[0].wake_words.contains(&bound_key)));
        store.update(|s| {
            s.profiles[0].wake_words.retain(|w| *w != bound_key);
            Ok::<(), std::io::Error>(())
        }).unwrap();
        bind_selected(&root, &store).unwrap();
        listener.request_reload();
        assert!(listener.take_reload(&root, &store, true).is_some());
        assert_eq!(listener.phrases(), vec![DEFAULT_PHRASE.to_string()]);
        // Старые настройки: слово выбрано в плагине, а у ассистентов его нет.
        store.update(|s| {
            s.wake_profile_bound = false;
            Ok::<(), std::io::Error>(())
        }).unwrap();
        bind_selected(&root, &store).unwrap();
        listener.request_reload();
        assert!(listener.take_reload(&root, &store, true).is_some());
        assert!(listener.phrases().contains(&"Привет Орион".to_string()));
        select(&root, "", &store).unwrap();
        assert!(!store.with(|s| s.has_profile_wake(&bound_key)));
        listener.request_reload();
        assert!(listener.take_reload(&root, &store, true).is_some());
        assert_eq!(listener.phrase(), DEFAULT_PHRASE);

        // Слово, которое человек добавил ассистенту сам, смена «активной фразы» не убирает.
        store.update(|s| {
            s.profiles[0].wake_words.push(bound_key.clone());
            Ok::<(), std::io::Error>(())
        }).unwrap();
        select(&root, &first.id, &store).unwrap();
        select(&root, "", &store).unwrap();
        assert!(store.with(|s| s.profiles[0].wake_words.contains(&bound_key)));

        assert_eq!(validate_wake_words(&root, &[" alice ".into(), bound_key.clone(), "alice".into()]).unwrap(), vec!["alice", bound_key.as_str()]);
        store.update(|s| {
            s.profiles[0].wake_words = vec![bound_key.clone()];
            Ok::<(), std::io::Error>(())
        }).unwrap();
        assert!(remove(&root, &first.id, &store).is_err());
        store.update(|s| {
            s.profiles[0].wake_words.clear();
            Ok::<(), std::io::Error>(())
        }).unwrap();

        remove(&root, &first.id, &store).unwrap();
        assert_eq!(list(&root).len(), 1);
        assert_eq!(fs::read(root.join("wake.bin")).unwrap(), builtin);
        fs::remove_dir_all(root).unwrap();
    }
}
