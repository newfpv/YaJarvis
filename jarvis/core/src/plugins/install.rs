//! Установка плагина: архив zip с компьютера или из релиза GitHub. Проверяем всё: только обычные файлы,
//! без выхода за папку, разумный размер, правильный plugin.json. Данные плагина переживают обновление.

use super::{Host, Manifest, PluginState, access::{self, Consent, Report}, valid_id};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
    sync::Arc,
};

pub const ZIP_MAX: usize = 24 << 20;
pub const UNPACK_MAX: usize = 48 << 20;
pub const INSTALL_DEFERRED: &str = "Колонка занята. Установка отложена";

#[derive(Default, serde::Deserialize)]
pub struct InstallRequest {
    pub id: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub expected_version: String,
    #[serde(default)]
    pub update: bool,
    /// SHA-256 архива, доступ которого владелец уже увидел и одобрил.
    #[serde(default)]
    pub approved: String,
    /// Панель покажет список доступа и для официального плагина.
    #[serde(default)]
    pub ask: bool,
    /// Заполнено только планировщиком ночного автообновления.
    #[serde(default, skip_serializing)]
    pub automatic: bool,
}

pub struct Installation {
    pub manifest: Manifest,
    pub changed: bool,
    pub reboot_from: Option<String>,
    /// На колонке ничего не изменилось: сначала владелец решает, давать ли доступ.
    pub consent: Option<Box<Consent>>,
}

impl Installation {
    fn unchanged(manifest: Manifest) -> Self {
        Installation { manifest, changed: false, reboot_from: None, consent: None }
    }
}

/// Кто отвечает за доступ плагина.
#[derive(Clone, Copy)]
enum Access<'a> {
    /// Ставит сама колонка: встроенный модуль, проверка.
    Trusted,
    /// Владелец в панели. `approved` — архив, с которым он согласился.
    Owner { approved: &'a str, ask: bool },
    /// Восстановление из копии: доступ, который был у плагина тогда. Старые копии его не хранят.
    Saved(Option<&'a [String]>),
}

/// Архив, который ждёт ответа владельца: после согласия второй раз его не качаем.
const WAITING: &str = "consent.dl.zip";

pub fn boot_id() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_owned()).filter(|id| !id.is_empty())
}

fn reboot_origin(data_dir: &Path) -> Result<String, String> {
    #[cfg(target_os = "linux")]
    if data_dir == Path::new("/data/opt/jarvisd")
        && unsafe { libc::geteuid() } == 0
        && (Path::new("/etc/init.d/S98jarvisd").is_file() || Path::new("/etc/init.d/S96jarvisd").is_file())
        && Path::new("/sbin/reboot").is_file()
        && Path::new("/system/vendor/quasar/launch.json").is_file()
        && let Some(id) = boot_id()
    {
        return Ok(id);
    }
    let _ = data_dir;
    Err("Для обновления плагина нужна перезагрузка колонки, здесь она недоступна".into())
}

struct ArchPlan {
    prefix: String,
    entries: Vec<(usize, String)>,
    manifest: Manifest,
    total_hint: u64,
}

/// Открыть архив плагина. Из файлов с одним именем `zip` молча оставляет последний, поэтому записи оглавления
/// считаем сами: другая программа, проверяя такой архив, увидела бы не то, что встанет на колонку.
fn open_archive<R: Read + std::io::Seek>(mut rd: R) -> Result<zip::ZipArchive<R>, String> {
    let bad = |_| "это не zip-архив плагина".to_string();
    let (start, unique) = {
        let zr = zip::ZipArchive::new(&mut rd).map_err(|_| "это не zip-архив плагина".to_string())?;
        (zr.central_directory_start(), zr.len())
    };
    rd.seek(std::io::SeekFrom::Start(start)).map_err(bad)?;
    let (mut records, mut dir) = (0, std::io::BufReader::new(&mut rd));
    let mut head = [0u8; 46];
    while dir.read_exact(&mut head).is_ok() && head.starts_with(b"PK\x01\x02") {
        records += 1;
        let len = |at: usize| u64::from(u16::from_le_bytes([head[at], head[at + 1]]));
        std::io::copy(&mut dir.by_ref().take(len(28) + len(30) + len(32)), &mut std::io::sink()).map_err(bad)?;
    }
    drop(dir);
    if records != unique {
        return Err("в архиве дважды записан один и тот же файл".into());
    }
    zip::ZipArchive::new(rd).map_err(|_| "это не zip-архив плагина".to_string())
}

fn inspect_archive<R: Read + std::io::Seek>(zr: &mut zip::ZipArchive<R>) -> Result<ArchPlan, String> {
    let mut raw_names: Vec<(usize, String, u64)> = Vec::new();
    let mut root_manifest: Option<usize> = None;
    let mut nested_manifests: Vec<(usize, String)> = Vec::new();
    for i in 0..zr.len() {
        let f = zr.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().replace('\\', "/");
        let base = name.rsplit('/').next().unwrap_or("");
        if f.is_dir() || base.starts_with("__MACOSX") || name.contains("/__MACOSX/") || name.starts_with("__MACOSX/") {
            continue;
        }
        if f.is_symlink() || !f.is_file() {
            return Err(format!("в архиве не обычный файл: {name}"));
        }
        let clean_ok = !name.is_empty()
            && !name.starts_with('/')
            && name.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
        if !clean_ok {
            return Err(format!("в архиве недопустимый путь: {name}"));
        }
        if name == "plugin.json" {
            root_manifest = Some(i);
        } else if name.ends_with("/plugin.json") && name.matches('/').count() == 1 {
            nested_manifests.push((i, name.trim_end_matches("plugin.json").to_string()));
        }
        raw_names.push((i, name, f.size()));
    }
    let (manifest_idx, prefix) = if let Some(idx) = root_manifest {
        (idx, String::new())
    } else if let Some((idx, pfx)) = nested_manifests.into_iter().next() {
        (idx, pfx)
    } else {
        return Err("в архиве нет plugin.json".into());
    };
    let mut mf = zr.by_index(manifest_idx).map_err(|e| e.to_string())?;
    let mut mf_bytes = Vec::new();
    mf.by_ref()
        .take((256 * 1024 + 1) as u64)
        .read_to_end(&mut mf_bytes)
        .map_err(|e| e.to_string())?;
    if mf_bytes.len() > 256 * 1024 {
        return Err("plugin.json слишком большой".into());
    }
    drop(mf);
    let m = super::parse_manifest(&mf_bytes)?;
    if super::modules::is_embedded(&m.id) {
        return Err(format!("«{}» уже встроен в ядро Джарвиса", m.id));
    }
    m.validate()?;
    let mut entries = Vec::new();
    let mut total_hint = 0u64;
    let mut has_main = false;
    for (idx, name, sz) in raw_names {
        let Some(rel) = name.strip_prefix(&prefix) else { continue };
        if rel.is_empty() {
            continue;
        }
        if rel == m.main {
            has_main = true;
        }
        total_hint = total_hint.saturating_add(sz);
        // Проверяли бы первый файл, а на диск попал бы второй.
        if entries.iter().any(|(_, seen)| seen == rel) {
            return Err(format!("в архиве дважды записан файл {rel}"));
        }
        entries.push((idx, rel.to_string()));
    }
    if matches!(m.kind.as_str(), "lua" | "rust") && !has_main {
        return Err(format!("в архиве нет {}", m.main));
    }
    if super::icon_file(&m.icon) {
        let (idx, _) = entries
            .iter()
            .find(|(_, rel)| *rel == m.icon)
            .ok_or_else(|| format!("в архиве нет иконки {}", m.icon))?;
        let mut svg = Vec::new();
        zr.by_index(*idx)
            .map_err(|e| e.to_string())?
            .take(super::ICON_MAX as u64 + 1)
            .read_to_end(&mut svg)
            .map_err(|e| e.to_string())?;
        if svg.len() > super::ICON_MAX || !super::safe_svg(&svg) {
            return Err("Иконка плагина: простой SVG до 16 КБ, без скриптов, событий и внешних ссылок".into());
        }
    }
    Ok(ArchPlan { prefix, entries, manifest: m, total_hint })
}

fn unpack_plan_to_dir<R: Read + std::io::Seek>(
    zr: &mut zip::ZipArchive<R>,
    plan: &ArchPlan,
    dir: &Path,
) -> Result<(), String> {
    let mut buf = vec![0u8; 32 * 1024];
    let mut total = 0usize;
    let mut elf_head = [0u8; 20];
    let mut elf_len = 0usize;
    for (idx, rel) in &plan.entries {
        let mut f = zr.by_index(*idx).map_err(|e| e.to_string())?;
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        let mut opt = std::fs::OpenOptions::new();
        opt.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mode = if plan.manifest.kind == "rust" && rel == &plan.manifest.main { 0o700 } else { 0o644 };
            opt.mode(mode);
        }
        let mut out = opt.open(&p).map_err(|e| e.to_string())?;
        let is_main = plan.manifest.kind == "rust" && rel == &plan.manifest.main;
        loop {
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            total = total.checked_add(n).ok_or_else(|| format!("плагин больше {} МБ в распакованном виде", UNPACK_MAX >> 20))?;
            if total > UNPACK_MAX {
                return Err(format!("плагин больше {} МБ в распакованном виде", UNPACK_MAX >> 20));
            }
            if is_main && elf_len < 20 {
                let take = (20 - elf_len).min(n);
                elf_head[elf_len..elf_len + take].copy_from_slice(&buf[..take]);
                elf_len += take;
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        }
    }
    if plan.manifest.kind == "rust" {
        super::process::check_binary(&elf_head[..elf_len], &plan.manifest.arch)?;
    }
    Ok(())
}

/// Разобрать и проверить архив. Архив может лежать как есть или в одной папке верхнего уровня (как его делает GitHub).
pub fn unpack(raw: &[u8]) -> Result<(BTreeMap<String, Vec<u8>>, Manifest), String> {
    if raw.len() > ZIP_MAX {
        return Err(format!("архив плагина больше {} МБ", ZIP_MAX >> 20));
    }
    let mut zr = open_archive(std::io::Cursor::new(raw))?;
    let plan = inspect_archive(&mut zr)?;
    let _ = &plan.prefix;
    let mut files = BTreeMap::new();
    let mut total = 0usize;
    for (idx, rel) in &plan.entries {
        let mut f = zr.by_index(*idx).map_err(|e| e.to_string())?;
        let mut b = Vec::new();
        f.by_ref().take((UNPACK_MAX - total + 1) as u64).read_to_end(&mut b).map_err(|e| e.to_string())?;
        total += b.len();
        if total > UNPACK_MAX {
            return Err(format!("плагин больше {} МБ в распакованном виде", UNPACK_MAX >> 20));
        }
        files.insert(rel.clone(), b);
    }
    if plan.manifest.kind == "rust" {
        super::process::check_binary(&files[&plan.manifest.main], &plan.manifest.arch)?;
    }
    Ok((files, plan.manifest))
}

/// Запас, который остаётся колонке после установки плагина, МБ.
const SPARE_MB: u64 = 3;

fn no_room(free: u64, size: u64) -> Option<String> {
    let need = (size >> 20) + SPARE_MB;
    (free > 0 && free < need).then(|| format!(
        "Мало места: на колонке свободно {free} МБ, а нужно {need} МБ, чтобы после установки остался запас. Удалите ненужный плагин, тему или свои звуки. Что сколько занимает, видно в разделе «Хранилище»"
    ))
}

pub fn free_mb(dir: &Path) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut p = dir.as_os_str().as_bytes().to_vec();
        p.push(0);
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(p.as_ptr() as *const libc::c_char, &mut s) } == 0 {
            return (s.f_bavail as u64 * s.f_frsize as u64) >> 20;
        }
    }
    let _ = dir;
    0
}

struct TempFile(std::path::PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn download_to_temp(url: &str, max: usize, path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    let mut resp = crate::net::fetch(url, std::time::Duration::from_secs(300), None)
        .await
        .map_err(|e| crate::net::short(&e))?;
    let code = resp.status().as_u16();
    if code != 200 {
        return Err(format!("скачивание: ответ {code}"));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let f = tokio::fs::File::create(path).await.map_err(|e| e.to_string())?;
    let mut wr = tokio::io::BufWriter::with_capacity(32 * 1024, f);
    let mut hasher = Sha256::new();
    let mut written = 0usize;
    while let Some(chunk) = resp.chunk().await.map_err(|e| crate::net::short(&e))? {
        written += chunk.len();
        if written > max {
            return Err(format!("файл больше {} МБ", max >> 20));
        }
        hasher.update(&chunk);
        wr.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    wr.flush().await.map_err(|e| e.to_string())?;
    Ok(hex::encode(hasher.finalize()))
}

fn offline_plugin<'a>(raw: &[u8], pins: &'a str) -> Option<&'a str> {
    use sha2::{Digest, Sha256};
    let actual = hex::encode(Sha256::digest(raw));
    pins.split(',')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(id, hash)| (valid_id(id) && hash == actual).then_some(id))
}

fn digest(raw: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(raw))
}

/// Что получит плагин из архива: объявленное и найденное в коде.
fn archive_report<R: Read + std::io::Seek>(zr: &mut zip::ZipArchive<R>, plan: &ArchPlan) -> Result<Report, String> {
    let mut scan = access::Scan::new(&plan.manifest);
    for (idx, name) in &plan.entries {
        let file = zr.by_index(*idx).map_err(|e| e.to_string())?;
        scan.file(name, file).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(scan.report())
}

impl Host {
    /// Поставить плагин из zip без вопросов: встроенный модуль и проверки. source — owner/repo или file.
    pub async fn install(self: &Arc<Self>, raw: &[u8], source: &str, official: bool) -> Result<Installation, String> {
        self.install_raw(raw, source, official, Access::Trusted).await
    }

    /// Плагин из файла, который выбрал владелец. Без согласия с этим архивом вернётся список доступа.
    pub async fn upload(self: &Arc<Self>, raw: &[u8], approved: &str) -> Result<Installation, String> {
        self.install_raw(raw, "file", false, Access::Owner { approved, ask: true }).await
    }

    async fn install_raw(self: &Arc<Self>, raw: &[u8], source: &str, official: bool, access: Access<'_>) -> Result<Installation, String> {
        if raw.len() > ZIP_MAX {
            return Err(format!("архив плагина больше {} МБ", ZIP_MAX >> 20));
        }
        // A tester distribution includes an immutable list of exact catalog ZIPs.
        // Leave the normal catalog, ID, version, platform and archive checks in place.
        if source == "file"
            && let Some(pins) = option_env!("JARVIS_TESTER_PACKAGES")
            && let Some(id) = offline_plugin(raw, pins)
        {
            let request = InstallRequest {
                id: id.into(),
                repo: crate::PLUGINS_REPO.into(),
                ..Default::default()
            };
            return self
                .install_reader(std::io::Cursor::new(raw), &digest(raw), crate::PLUGINS_REPO, true, Some(&request), access, Some(official_integrity(&digest(raw))), || true)
                .await;
        }
        // An offline maintenance build can pin one trusted training ZIP.
        if source == "file" && option_env!("JARVIS_OFFLINE_TRAINING_SHA256").is_some_and(|expected| {
            use sha2::{Digest, Sha256};
            expected == hex::encode(Sha256::digest(raw))
        }) {
            let request = InstallRequest {
                id: "training".into(),
                repo: crate::PLUGINS_REPO.into(),
                ..Default::default()
            };
            return self.install_reader(std::io::Cursor::new(raw), &digest(raw), crate::PLUGINS_REPO, true, Some(&request), access, Some(official_integrity(&digest(raw))), || true).await;
        }
        if source == "file" && !official {
            if let Ok(mut zr) = open_archive(std::io::Cursor::new(raw))
                && let Ok(plan) = inspect_archive(&mut zr)
                && plan.manifest.kind != "module"
                && !super::modules::is_embedded(&plan.manifest.id)
                && (super::modules::built_in(&plan.manifest.id) || published_sum(&plan.manifest, KNOWN_SUMS) == Some(digest(raw)))
            {
                let id = plan.manifest.id.clone();
                let ver = plan.manifest.version.clone();
                let asset = release_asset(&plan.manifest);
                let actual = digest(raw);
                let base = official_release(&id, Some(&ver));
                // Only an explicitly pinned test kit can install a bundled
                // YouTube build before its public release checksums exist.
                let bundled = id == "youtube" && ver == "1.1.16"
                    && plan.manifest.kind == "rust"
                    && option_env!("JARVIS_OFFLINE_YOUTUBE_SHA256") == Some(actual.as_str());
                if bundled || is_original(&plan.manifest, &asset, &actual, KNOWN_SUMS, &base).await? {
                    let request = InstallRequest {
                        id,
                        repo: crate::PLUGINS_REPO.into(),
                        expected_version: ver,
                        ..Default::default()
                    };
                    return self
                        .install_reader(std::io::Cursor::new(raw), &digest(raw), crate::PLUGINS_REPO, true, Some(&request), access, Some(official_integrity(&actual)), || true)
                        .await;
                }
                return Err(format!(
                    "Плагин «{}» — официальный: устанавливайте и обновляйте его через «Плагины → Каталог». Загрузка из файла принимается только для оригинального архива официального релиза.",
                    plan.manifest.name
                ));
            }
        }
        let d = digest(raw);
        let integrity = if source == "file" && !official {
            Some(access::Integrity {
                status: "none".into(),
                detail: "Загружен вручную из файла, контрольная сумма релиза не проверялась".into(),
                sha256: d.clone(),
            })
        } else if official {
            Some(official_integrity(&d))
        } else {
            None
        };
        self.install_reader(std::io::Cursor::new(raw), &d, source, official, None, access, integrity, || true).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn install_reader<R: Read + std::io::Seek + Send>(
        self: &Arc<Self>,
        rd: R,
        archive: &str,
        source: &str,
        official: bool,
        request: Option<&InstallRequest>,
        access: Access<'_>,
        integrity: Option<access::Integrity>,
        can_apply: impl Fn() -> bool + Send,
    ) -> Result<Installation, String> {
        let _g = self.install_lock.lock().await; // две установки сразу делили бы одну временную папку
        if !can_apply() {
            return Err(INSTALL_DEFERRED.into());
        }
        let mut zr = open_archive(rd)?;
        let plan = inspect_archive(&mut zr)?;
        let m = plan.manifest.clone();
        if plan.total_hint > UNPACK_MAX as u64 {
            return Err(format!("плагин больше {} МБ в распакованном виде", UNPACK_MAX >> 20));
        }
        if let Some(request) = request {
            if (official || request.update) && m.id != request.id {
                return Err("В архиве другой плагин".into());
            }
            if !request.expected_version.is_empty() && m.version != request.expected_version {
                return Err(format!("В доступном архиве версия {}, запрошена {}. Обновите каталог и попробуйте снова.", m.version, request.expected_version));
            }
        }
        if m.kind == "module" && !(official && source == "core") {
            return Err("Rust-модуль выбирается из официального каталога".into());
        }
        if super::modules::is_embedded(&m.id) {
            return Err(format!("«{}» уже встроен в ядро Джарвиса", m.id));
        }
        let official_pkg = official
            && source == crate::PLUGINS_REPO
            && m.provides == [m.id.clone()]
            && ((m.kind == "rust" && (super::modules::official_rust(&m.id) || super::modules::official_lua_service(&m.id)))
                || (m.kind == "lua" && super::modules::official_lua_service(&m.id)));
        if m.kind != "module" && super::modules::built_in(&m.id) && !official_pkg {
            return Err("Этот идентификатор зарезервирован для официального плагина".into());
        }
        let later = m.needs_newer_core();
        if later {
            return Err(format!("плагину нужен Джарвис {} или новее — сначала обновите Джарвиса", m.min_core));
        }
        let (previous, previous_state) = {
            let state = self.inner.lock().unwrap();
            (state.plugins.get(&m.id).map(|p| (p.manifest.clone(), p.err.clone())), state.state.get(&m.id).cloned())
        };
        let had = previous.is_some();
        let updating = request.is_some_and(|r| r.update);
        if updating
            && (!had
                || !previous_state
                    .as_ref()
                    .is_some_and(|s| s.source.eq_ignore_ascii_case(source) || (official && s.official)))
        {
            return Err("Исходный плагин для обновления не найден".into());
        }
        if let Some((prior, _)) = &previous {
            if (updating || official) && super::newer(&prior.version, &m.version) {
                if updating && !official && request.is_some_and(|r| r.expected_version.is_empty()) {
                    return Ok(Installation::unchanged(prior.clone()));
                }
                return Err(format!("На колонке уже стоит более новая версия {}", prior.version));
            }
            if updating && m.version == prior.version {
                return Ok(Installation::unchanged(prior.clone()));
            }
        }
        let mut note = String::new();
        match access {
            Access::Owner { approved, ask } if approved != archive && (!official || ask && !had) => {
                let mut report = archive_report(&mut zr, &plan)?;
                let mut update_from = String::new();
                if let Some((prior, _)) = previous.as_ref().filter(|_| updating) {
                    report = access::wider(&access::of_dir(prior, &self.dir().join(&m.id)), &report);
                    update_from.clone_from(&prior.version);
                }
                let show_unverified = !official
                    && !request.is_some_and(|r| r.automatic)
                    && integrity.as_ref().is_some_and(|i| i.status != "sha256sums");
                if update_from.is_empty() || !report.is_empty() || show_unverified {
                    let consent = Consent {
                        archive: archive.into(), official, source: source.into(), update_from, size: plan.total_hint, integrity, report,
                        plugin: serde_json::json!({"id": m.id, "name": m.name, "version": m.version, "author": m.author,
                            "description": m.description, "homepage": m.homepage, "kind": m.kind}),
                    };
                    return Ok(Installation { consent: Some(Box::new(consent)), ..Installation::unchanged(m) });
                }
            }
            Access::Saved(Some(saved)) if !official => {
                if archive_report(&mut zr, &plan)?.keys().iter().any(|key| !saved.contains(key)) {
                    note = "Новой версии нужно больше доступа, чем было в копии. Посмотрите раздел «Доступ» и включите плагин.".into();
                }
            }
            _ => {}
        }
        let reboot_from = if m.reboot_on_update && previous.as_ref().is_some_and(|(prior, _)| prior.version != m.version)
            && previous_state.as_ref().is_some_and(|state| state.enabled) {
            Some(reboot_origin(&self.data_dir)?)
        } else {
            None
        };
        let free = free_mb(&self.data_dir);
        if let Some(error) = no_room(free, plan.total_hint) {
            return Err(error);
        }
        let dst = self.dir().join(&m.id);
        let tmp = self.dir().join(format!("{}.tmp", m.id));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        if let Err(e) = unpack_plan_to_dir(&mut zr, &plan, &tmp) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        drop(zr);
        if !can_apply() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(INSTALL_DEFERRED.into());
        }
        let bak = self.dir().join(format!("{}.old", m.id));
        if bak.exists() {
            std::fs::remove_dir_all(&bak).map_err(|e| e.to_string())?;
        }
        if had {
            self.stop(&m.id).await;
        }
        if let Err(error) = replace_package(&tmp, &dst, &bak) {
            if had {
                self.start(&m.id).await;
            }
            return Err(error.to_string());
        }
        let enabled = {
            let mut g = self.inner.lock().unwrap();
            g.plugins.insert(
                m.id.clone(),
                super::Plugin {
                    manifest: m.clone(),
                    dir: dst.clone(),
                    rt: None,
                    err: if later { format!("заработает после обновления Джарвиса до {}", m.min_core) } else { String::new() },
                },
            );
            let st = g.state.entry(m.id.clone()).or_insert_with(PluginState::default);
            // У двух разных ZIP источник одинаковый («file»). При загрузке из файла
            // и при смене репозитория разрешение нужно дать заново.
            if !had || source == "file" || !st.source.eq_ignore_ascii_case(source)
                || !previous.as_ref().is_some_and(|(prior, _)| prior.permissions.iter().any(|p| p == "dialog.start"))
                || !m.permissions.iter().any(|p| p == "dialog.start")
            {
                st.dialog_start_allowed = false;
                st.dialog_prompt_allowed = false;
                st.dialog_memory_allowed = false;
                st.dialog_tools_allowed = false;
            }
            if !previous.as_ref().is_some_and(|(prior, _)| prior.permissions.iter().any(|p| p == "dialog.prompt"))
                || !m.permissions.iter().any(|p| p == "dialog.prompt")
            {
                st.dialog_prompt_allowed = false;
            }
            if !st.dialog_prompt_allowed
                || !previous.as_ref().is_some_and(|(prior, _)| prior.permissions.iter().any(|p| p == "dialog.memory"))
                || !m.permissions.iter().any(|p| p == "dialog.memory")
            {
                st.dialog_memory_allowed = false;
            }
            if !st.dialog_prompt_allowed
                || !previous.as_ref().is_some_and(|(prior, _)| prior.permissions.iter().any(|p| p == "dialog.tools"))
                || !m.permissions.iter().any(|p| p == "dialog.tools")
            {
                st.dialog_tools_allowed = false;
            }
            if !had || source == "file" || !st.source.eq_ignore_ascii_case(source)
                || !previous.as_ref().is_some_and(|(prior, _)| prior.permissions.iter().any(|p| p == "dialog.capture"))
                || !m.permissions.iter().any(|p| p == "dialog.capture")
            {
                st.dialog_capture_allowed = false;
            }
            let prior_source = std::mem::replace(&mut st.source, source.into());
            st.official = official;
            st.installed_at = super::now_rfc3339();
            if !had {
                st.enabled = note.is_empty();
            }
            st.access_note.clone_from(&note);
            st.verified = integrity.as_ref().map(|i| i.status.clone()).unwrap_or_default();
            if !st.source.eq_ignore_ascii_case(&prior_source) {
                st.auto_update = false; // разрешали другому автору
            }
            st.removed = false;
            let en = st.enabled;
            self.save(&g);
            self.sync_wake_training(&g);
            en
        };
        if enabled && reboot_from.is_none() {
            self.start(&m.id).await;
        }
        if m.kind == "rust" && enabled && reboot_from.is_none() {
            let error = self.inner.lock().unwrap().plugins.get(&m.id)
                .filter(|p| !p.rt.as_ref().is_some_and(super::Runtime::running))
                .map(|p| p.err.clone());
            if let Some(error) = error {
                self.stop(&m.id).await;
                if bak.exists() {
                    replace_package(&bak, &dst, &tmp).map_err(|e| e.to_string())?;
                    let _ = std::fs::remove_dir_all(&tmp);
                } else {
                    std::fs::remove_dir_all(&dst).map_err(|e| e.to_string())?;
                }
                let restart = previous_state.as_ref().is_some_and(|state| state.enabled);
                {
                    let mut state = self.inner.lock().unwrap();
                    state.plugins.remove(&m.id);
                    if let Some((manifest, err)) = previous {
                        state.plugins.insert(m.id.clone(), super::Plugin { manifest, dir: dst, rt: None, err });
                    }
                    if let Some(prior) = previous_state {
                        state.state.insert(m.id.clone(), prior);
                    } else {
                        state.state.remove(&m.id);
                    }
                    self.save(&state);
                    self.sync_wake_training(&state);
                }
                if restart {
                    self.start(&m.id).await;
                }
                return Err(if error.is_empty() { "Процесс плагина завершился".into() } else { error });
            }
        }
        let _ = std::fs::remove_dir_all(&bak);
        log::info!("плагины: установлен {} {} ({source})", m.id, m.version);
        Ok(Installation { manifest: m, changed: true, reboot_from, consent: None })
    }

    /// Скачать релиз репозитория GitHub и поставить. tag "" — последний релиз.
    /// Ищется jarvis-plugin-<arch>.zip, иначе jarvis-plugin.zip. Официальные плагины живут каждый
    /// в своём репозитории (`newfpv/yajarvis-plugin-<id>`), версия — из каталога ядра.
    pub async fn install_repo(self: &Arc<Self>, request: &InstallRequest, can_apply: impl Fn() -> bool + Send) -> Result<Installation, String> {
        self.install_from(request, Access::Owner { approved: &request.approved, ask: request.ask }, can_apply).await
    }

    /// Вернуть плагин из резервной копии: доступ не должен стать шире сохранённого.
    pub async fn restore_repo(self: &Arc<Self>, request: &InstallRequest, saved: Option<&[String]>) -> Result<Installation, String> {
        self.install_from(request, Access::Saved(saved), || true).await
    }

    async fn install_from(self: &Arc<Self>, request: &InstallRequest, access: Access<'_>, can_apply: impl Fn() -> bool + Send) -> Result<Installation, String> {
        let repo = if request.repo.is_empty() { crate::PLUGINS_REPO } else { &request.repo };
        let id = request.id.as_str();
        if !super::catalog::valid_repo(repo) {
            return Err("репозиторий — вида owner/name".into());
        }
        let official = repo.eq_ignore_ascii_case(crate::PLUGINS_REPO);
        let target = (repo.to_ascii_lowercase(), if official { id.to_owned() } else { String::new() });
        if let Some((file, _guard, kept_integrity)) = self.take_waiting(&request.approved, &target) {
            return self.install_reader(std::io::BufReader::new(file), &request.approved, if official { crate::PLUGINS_REPO } else { repo },
                official, Some(request), access, kept_integrity, can_apply).await;
        }
        if official {
            if !valid_id(id) {
                return Err("не указан плагин".into());
            }
            if super::modules::is_embedded(id) {
                return Err(format!("«{id}» уже встроен в ядро Джарвиса"));
            }
            let (items, _) = self.official_catalog(false).await;
            let item = items.iter().find(|item| item["id"] == id);
            let tmp_path = self.dir().join(format!("{id}.dl.zip"));
            let _guard = TempFile(tmp_path.clone());
            let archive = download_official(id, item, &tmp_path).await?;
            let file = std::fs::File::open(&tmp_path).map_err(|e| e.to_string())?;
            let result = self.install_reader(std::io::BufReader::new(file), &archive, crate::PLUGINS_REPO, true, Some(request), access, Some(official_integrity(&archive)), can_apply).await?;
            self.keep_waiting(&result, target, &tmp_path);
            return Ok(result);
        }
        let names: Vec<String> = vec![format!("jarvis-plugin-{}.zip", super::arch()), "jarvis-plugin.zip".into()];
        let api = super::catalog::github_api();
        let rel_url = format!("{api}/repos/{repo}/releases/latest");
        let rel = crate::net::get_json(&rel_url).await.map_err(|e| {
            if e.contains("404") {
                format!("у репозитория {repo} ещё нет опубликованного релиза")
            } else {
                format!("релиз {repo}: {e}")
            }
        })?;
        let tmp_path = self.dir().join("repo.dl.zip");
        let _guard = TempFile(tmp_path.clone());
        let (archive, integrity, version_hint) = verify_community_release(repo, &rel, &names, &tmp_path).await?;
        if request.automatic && integrity.status != "sha256sums" {
            self.note_unverified(id, &version_hint);
            return Err("В релизе нет SHA256SUMS для автоматического обновления".into());
        }
        let file = std::fs::File::open(&tmp_path).map_err(|e| e.to_string())?;
        let result = self.install_reader(std::io::BufReader::new(file), &archive, repo, official, Some(request), access, Some(integrity), can_apply).await?;
        self.keep_waiting(&result, target, &tmp_path);
        Ok(result)
    }

    /// Согласие относится к архиву, который показали. Спросили про другой — прежний больше не нужен.
    fn take_waiting(&self, approved: &str, target: &(String, String)) -> Option<(std::fs::File, TempFile, Option<access::Integrity>)> {
        let waiting = self.waiting.lock().unwrap().take();
        let kept = TempFile(self.dir().join(WAITING));
        let (archive, shown, integrity) = waiting?;
        if archive != approved || shown != *target { return None; }
        Some((std::fs::File::open(&kept.0).ok()?, kept, integrity))
    }

    /// Архив ждёт согласия: оставляем его до ответа или до следующей установки.
    fn keep_waiting(&self, result: &Installation, target: (String, String), path: &Path) {
        if let Some(consent) = &result.consent && std::fs::rename(path, self.dir().join(WAITING)).is_ok() {
            *self.waiting.lock().unwrap() = Some((consent.archive.clone(), target, consent.integrity.clone()));
        }
    }

    /// Доступ установленного плагина — для его страницы и резервной копии.
    pub fn access(&self, id: &str) -> Option<Report> {
        let (manifest, dir) = self.inner.lock().unwrap().plugins.get(id).map(|p| (p.manifest.clone(), p.dir.clone()))?;
        Some(access::of_dir(&manifest, &dir))
    }

    /// Обновлять этот плагин сообщества самому. По умолчанию выключено.
    pub fn set_auto_update(&self, id: &str, on: bool) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        if !g.plugins.contains_key(id) {
            return Err("Плагин не установлен".into());
        }
        let state = g.state_mut(id);
        if on && (state.official || !super::catalog::valid_repo(&state.source)) {
            return Err("Обновлять этот плагин отсюда нельзя: у него нет своего репозитория".into());
        }
        state.auto_update = on;
        self.save(&g);
        Ok(())
    }

    /// Есть плагины сообщества, которые владелец разрешил обновлять ночью.
    pub fn auto_updating(&self) -> bool {
        let g = self.inner.lock().unwrap();
        g.plugins.keys().any(|id| g.state.get(id).is_some_and(|s| s.auto_update && !s.official))
    }

    /// Ночью спросить некого: версию с новым доступом пропускаем и говорим об этом в карточке.
    pub fn note_wider(&self, consent: &Consent) {
        let id = consent.plugin["id"].as_str().unwrap_or("");
        let mut g = self.inner.lock().unwrap();
        if g.plugins.contains_key(id) {
            g.state_mut(id).access_note = format!("Версия {} просит больше доступа и сама не поставится. Нажмите «Обновить», чтобы посмотреть.",
                consent.plugin["version"].as_str().unwrap_or(""));
            self.save(&g);
        }
    }

    /// Ночью без SHA256SUMS от автора не обновляем, чтобы не подменить пакет.
    pub fn note_unverified(&self, id: &str, version: &str) {
        let mut g = self.inner.lock().unwrap();
        if g.plugins.contains_key(id) {
            let label = if version.is_empty() { String::new() } else { format!(" {version}") };
            g.state_mut(id).access_note = format!(
                "Автообновление{label} пропущено: в релизе нет SHA256SUMS для проверки целостности. Обновите вручную, если доверяете автору."
            );
            self.save(&g);
        }
    }
}

fn official_integrity(sha256: &str) -> access::Integrity {
    access::Integrity {
        status: "official".into(),
        detail: "Проверено по SHA256SUMS официального релиза".into(),
        sha256: sha256.into(),
    }
}

fn sha256_from_github_digest(raw: Option<&str>) -> Option<String> {
    let hex_part = raw?.trim().strip_prefix("sha256:")?;
    (hex_part.len() == 64 && hex_part.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex_part.to_ascii_lowercase())
}

fn classify_community_integrity(
    actual_sha256: &str,
    asset_name: &str,
    gh_digest: Option<&str>,
    sums_text: Option<&str>,
) -> Result<access::Integrity, String> {
    let gh_expected = sha256_from_github_digest(gh_digest);
    if let Some(expected) = gh_expected.as_deref()
        && expected != actual_sha256
    {
        return Err("Контрольная сумма пакета не совпала с подписью релиза GitHub".into());
    }
    if let Some(sums) = sums_text {
        let expected = jarvis_station::checksum(sums, asset_name)
            .ok_or_else(|| format!("В SHA256SUMS релиза нет записи для {asset_name}"))?;
        if expected != actual_sha256 {
            return Err("Контрольная сумма пакета не совпала с SHA256SUMS релиза".into());
        }
        return Ok(access::Integrity {
            status: "sha256sums".into(),
            detail: "Проверено по SHA256SUMS релиза".into(),
            sha256: actual_sha256.into(),
        });
    }
    if gh_expected.is_some() {
        return Ok(access::Integrity {
            status: "github_digest".into(),
            detail: "Загрузка подтверждена GitHub, но автор не приложил SHA256SUMS".into(),
            sha256: actual_sha256.into(),
        });
    }
    Ok(access::Integrity {
        status: "none".into(),
        detail: "Контрольная сумма релиза не проверена (нет SHA256SUMS)".into(),
        sha256: actual_sha256.into(),
    })
}

async fn verify_community_release(
    repo: &str,
    rel: &serde_json::Value,
    names: &[String],
    tmp_path: &Path,
) -> Result<(String, access::Integrity, String), String> {
    let assets = rel.get("assets").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let picked = names.iter().find_map(|want| {
        assets.iter().find_map(|a| {
            let name = a.get("name").and_then(|v| v.as_str())?;
            let size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let url = a.get("browser_download_url").and_then(|v| v.as_str()).unwrap_or("");
            (name == want.as_str() && size <= ZIP_MAX && !url.is_empty()).then(|| {
                (
                    name.to_string(),
                    url.to_string(),
                    a.get("digest").and_then(|v| v.as_str()).map(str::to_string),
                )
            })
        })
    });
    let Some((asset_name, link, gh_digest)) = picked else {
        return Err(format!("в последнем релизе {repo} нет {}", names.join(" или ")));
    };
    let sums_url = assets.iter().find_map(|a| {
        let name = a.get("name").and_then(|v| v.as_str())?;
        let size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let url = a.get("browser_download_url").and_then(|v| v.as_str()).unwrap_or("");
        (matches!(name, "SHA256SUMS" | "SHA256SUMS.txt") && size <= (64 << 10) && !url.is_empty())
            .then(|| url.to_string())
    });
    let actual = download_to_temp(&link, ZIP_MAX, tmp_path).await?;
    let sums_text = match sums_url {
        Some(url) => {
            let bytes = crate::net::download(&url, 64 << 10)
                .await
                .map_err(|e| format!("Не удалось скачать SHA256SUMS релиза: {e}"))?;
            Some(String::from_utf8(bytes).map_err(|_| "Неверный формат SHA256SUMS".to_string())?)
        }
        None => None,
    };
    let integrity = classify_community_integrity(
        &actual,
        &asset_name,
        gh_digest.as_deref(),
        sums_text.as_deref(),
    )?;
    let version_hint = rel.get("tag_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    Ok((actual, integrity, version_hint))
}

/// Официальный плагин из его репозитория: архив релиза и SHA256SUMS того же релиза.
/// Версия — из каталога; каталог недоступен — последний релиз.
async fn download_official(id: &str, item: Option<&serde_json::Value>, tmp_path: &Path) -> Result<String, String> {
    let rust = item.map_or(super::modules::official_rust(id), |item| item["kind"] == "rust");
    let asset = if rust { format!("jarvis-plugin-{}.zip", super::arch()) } else { "jarvis-plugin.zip".to_owned() };
    let version = item
        .and_then(|item| item["version"].as_str())
        .filter(|v| !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b)));
    let base = official_release(id, version);
    let sums = crate::net::download(&format!("{base}/SHA256SUMS"), 64 << 10).await
        .map_err(|error| format!("Релиз плагина недоступен: {error}"))?;
    let sums = std::str::from_utf8(&sums).map_err(|_| "Неверный список контрольных сумм")?;
    let expected = jarvis_station::checksum(sums, &asset).ok_or("В релизе плагина нет пакета для этой колонки")?;
    let actual = download_to_temp(&format!("{base}/{asset}"), ZIP_MAX, tmp_path).await?;
    if actual != expected {
        return Err("Контрольная сумма официального пакета не совпала".into());
    }
    let file = std::fs::File::open(tmp_path).map_err(|e| e.to_string())?;
    let mut zr = open_archive(std::io::BufReader::new(file))?;
    let plan = inspect_archive(&mut zr)?;
    if plan.manifest.id != id || (plan.manifest.kind == "rust") != rust {
        return Err("В архиве другой плагин".into());
    }
    Ok(actual)
}

/// Суммы выпущенных официальных плагинов (scripts/plugin-checksums.py).
const KNOWN_SUMS: &str = include_str!("../../../../plugins/checksums.txt");

/// Имя архива в релизе плагина для этой колонки.
fn release_asset(m: &Manifest) -> String {
    if m.kind == "rust" { format!("jarvis-plugin-{}.zip", super::arch()) } else { "jarvis-plugin.zip".to_owned() }
}

/// Сумма выпущенного архива этой версии. По ней узнаём и плагины без зарезервированного имени, например «Яндекс Музыку».
fn published_sum(m: &Manifest, known: &str) -> Option<String> {
    jarvis_station::checksum(known, &format!("{}/{}/{}", m.id, m.version, release_asset(m)))
}

/// Оригинальный ли это архив официального плагина. Знакомую версию узнаём без сети: VPN ставят из файла
/// как раз тогда, когда колонка не достаёт до GitHub.
async fn is_original(m: &Manifest, asset: &str, actual: &str, known: &str, base: &str) -> Result<bool, String> {
    if let Some(expected) = jarvis_station::checksum(known, &format!("{}/{}/{asset}", m.id, m.version)) {
        return Ok(expected == actual);
    }
    match crate::net::download(&format!("{base}/SHA256SUMS"), 64 << 10).await {
        Ok(sums) => Ok(std::str::from_utf8(&sums)
            .ok()
            .and_then(|s| jarvis_station::checksum(s, asset))
            .is_some_and(|expected| expected == actual)),
        Err(error) => {
            let ready = known
                .lines()
                .filter_map(|line| line.split_whitespace().nth(1)?.strip_prefix(&format!("{}/", m.id))?.strip_suffix(&format!("/{asset}")))
                .next_back()
                .map(|version| format!(" Без интернета ставится версия {version}."))
                .unwrap_or_default();
            Err(format!("Не удалось сверить архив «{}» {} с GitHub: {error}.{ready}", m.name, m.version))
        }
    }
}

/// Где лежит релиз официального плагина. JARVIS_PLUGIN_ASSETS — локальный сервер для проверок.
fn official_release(id: &str, version: Option<&str>) -> String {
    if let Some(base) = option_env!("JARVIS_PLUGIN_ASSETS") {
        return format!("{base}/{id}");
    }
    let web = super::catalog::github_web();
    let source = super::catalog::official_source(id);
    match version {
        Some(version) => format!("{web}/{source}/releases/download/v{version}"),
        None => format!("{web}/{source}/releases/latest/download"),
    }
}

fn replace_package(tmp: &Path, dst: &Path, backup: &Path) -> std::io::Result<()> {
    if !dst.exists() {
        return std::fs::rename(tmp, dst);
    }
    std::fs::rename(dst, backup)?;
    let mut moved = Vec::new();
    let result = (|| {
        for name in ["data.json", "data"] {
            let old = backup.join(name);
            if !old.exists() {
                continue;
            }
            let staged = tmp.join(name);
            if staged.is_dir() {
                std::fs::remove_dir_all(&staged)?;
            } else if staged.exists() {
                std::fs::remove_file(&staged)?;
            }
            std::fs::rename(old, staged)?;
            moved.push(name);
        }
        std::fs::rename(tmp, dst)
    })();
    if result.is_err() {
        for name in moved {
            std::fs::rename(tmp.join(name), backup.join(name))?;
        }
        std::fs::rename(backup, dst)?;
        let _ = std::fs::remove_dir_all(tmp);
    }
    result
}

#[cfg(feature = "lua")]
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::Write;

    /// #457: «свободно 4 МБ, плагину нужно 3 МБ».
    #[test]
    fn refusal_names_the_space_that_is_really_needed() {
        let error = no_room(4, 2 * 1024 * 1024 + 7).unwrap();
        assert!(error.contains("свободно 4 МБ") && error.contains("нужно 5 МБ"), "{error}");
        assert_eq!(no_room(5, 2 * 1024 * 1024 + 7), None);
        assert_eq!(no_room(0, 1 << 30), None, "место узнать не удалось");
    }

    pub fn make_zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (n, b) in files {
            w.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[tokio::test]
    async fn original_archive_is_recognised_without_github() {
        let vpn = |version: &str| Manifest { id: "vpn".into(), name: "VPN".into(), version: version.into(), kind: "rust".into(), ..Default::default() };
        let (ours, other) = ("a".repeat(64), "b".repeat(64));
        let known = format!("{ours}  vpn/0.4.0/jarvis-plugin-arm64.zip\n{other}  vpn/0.4.0/jarvis-plugin-armv7.zip\n");
        let nowhere = "http://127.0.0.1:9";
        assert_eq!(is_original(&vpn("0.4.0"), "jarvis-plugin-arm64.zip", &ours, &known, nowhere).await, Ok(true));
        assert_eq!(is_original(&vpn("0.4.0"), "jarvis-plugin-arm64.zip", &other, &known, nowhere).await, Ok(false));
        // Незнакомую версию без GitHub не проверить: говорим об этом прямо и называем ту, что поставится.
        let error = is_original(&vpn("0.5.0"), "jarvis-plugin-arm64.zip", &ours, &known, nowhere).await.unwrap_err();
        assert!(error.contains("GitHub") && error.contains("0.4.0"), "{error}");
    }

    #[test]
    fn official_lua_file_is_known_by_its_sum() {
        // «Яндекс Музыка» не в списке зарезервированных имён, но её архив с нашего GitHub — официальный.
        let plugin = |id: &str, version: &str, kind: &str| Manifest { id: id.into(), version: version.into(), kind: kind.into(), ..Default::default() };
        let (ours, native) = ("a".repeat(64), "b".repeat(64));
        let known = format!("{ours}  yandex-music/1.1.6/jarvis-plugin.zip\n{native}  vpn/0.5.0/jarvis-plugin-{}.zip\n", crate::plugins::arch());
        assert_eq!(published_sum(&plugin("yandex-music", "1.1.6", "lua"), &known), Some(ours));
        assert_eq!(published_sum(&plugin("vpn", "0.5.0", "rust"), &known), Some(native));
        // Другая версия, чужой плагин и подмена типа официальными не становятся.
        assert_eq!(published_sum(&plugin("yandex-music", "1.1.7", "lua"), &known), None);
        assert_eq!(published_sum(&plugin("dice", "1.1.6", "lua"), &known), None);
        assert_eq!(published_sum(&plugin("yandex-music", "1.1.6", "rust"), &known), None);
        // Правленый архив с тем же именем и версией: сумма другая, поэтому он идёт как плагин из файла.
        let changed = make_zip(&[("plugin.json", r#"{"id":"yandex-music","version":"1.1.6"}"#)]);
        assert_ne!(published_sum(&plugin("yandex-music", "1.1.6", "lua"), KNOWN_SUMS), Some(digest(&changed)));
        assert!(published_sum(&plugin("yandex-music", "1.1.6", "lua"), KNOWN_SUMS).is_some());
    }

    fn owner_host() -> (Arc<Host>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-consent-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        (Host::new(dir.clone(), super::super::Hooks::default()), dir)
    }

    fn dice(version: &str, permissions: &[&str], hosts: &[&str]) -> Vec<u8> {
        let manifest = serde_json::json!({"id": "dice", "name": "Кубик", "author": "Автор", "version": version, "kind": "lua", "category": "fun",
            "main": "main.lua", "permissions": permissions, "network_allow": hosts});
        make_zip(&[("plugin.json", &manifest.to_string()), ("main.lua", "return {tools={}}")])
    }

    /// Установка из репозитория автора, как её просит панель.
    async fn from_repo(host: &Arc<Host>, zip: &[u8], source: &str, update: bool, access: Access<'_>) -> Installation {
        let request = InstallRequest { id: "dice".into(), repo: source.into(), update, ..Default::default() };
        host.install_reader(std::io::Cursor::new(zip), &digest(zip), source, false, Some(&request), access, None, || true).await.unwrap()
    }
    fn owner(approved: &str) -> Access<'_> { Access::Owner { approved, ask: false } }
    fn row(host: &Host) -> serde_json::Value { host.list().into_iter().find(|p| p["id"] == "dice").unwrap_or_default() }

    #[tokio::test]
    async fn a_file_is_not_installed_until_the_owner_agrees_to_this_very_archive() {
        let (host, dir) = owner_host();
        let zip = dice("1.0", &["tools", "network"], &["api.example.com"]);
        for approved in ["", &digest(b"another archive")] {
            let result = host.upload(&zip, approved).await.unwrap();
            let consent = result.consent.expect("нужно согласие");
            assert!(!result.changed && consent.update_from.is_empty() && !consent.official);
            assert_eq!(consent.archive, digest(&zip));
            assert_eq!((consent.plugin["name"].as_str(), consent.plugin["author"].as_str()), (Some("Кубик"), Some("Автор")));
            assert_eq!(consent.report.access[0].values, ["api.example.com"]);
            assert!(host.list().is_empty() && !dir.join("plugins/dice").exists(), "до согласия на колонке ничего нет");
        }
        let done = host.upload(&zip, &digest(&zip)).await.unwrap();
        assert!(done.changed && done.consent.is_none());
        assert_eq!((row(&host)["enabled"].as_bool(), row(&host)["auto_update"].as_bool()), (Some(true), Some(false)));
        // Второй файл с тем же именем плагина мог прислать кто угодно: спрашиваем заново.
        assert!(host.upload(&dice("1.1", &["tools"], &[]), "").await.unwrap().consent.is_some());
        assert_eq!(row(&host)["version"], "1.0");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_update_asks_only_about_new_important_access() {
        let (host, dir) = owner_host();
        let first = dice("1.0", &["tools", "network"], &["a.com"]);
        assert!(from_repo(&host, &first, "author/dice", false, owner(&digest(&first))).await.changed);
        // Прав не прибавилось или прибавилось обычное: ставим без вопроса.
        assert!(from_repo(&host, &dice("1.1", &["tools", "network", "storage"], &["a.com"]), "author/dice", true, owner("")).await.changed);
        let wide = dice("1.2", &["tools", "network", "storage", "plugins"], &["a.com", "b.com"]);
        let result = from_repo(&host, &wide, "author/dice", true, owner("")).await;
        let consent = result.consent.unwrap();
        assert_eq!(consent.update_from, "1.1");
        let shown: Vec<_> = consent.report.access.iter().map(|i| (i.id.as_str(), i.values.clone())).collect();
        assert_eq!(shown, [("plugins", vec![]), ("network", vec!["b.com".to_string()])], "только новое");
        assert_eq!(row(&host)["version"], "1.1");
        host.note_wider(&consent);
        assert!(row(&host)["access_note"].as_str().unwrap().contains("1.2"));
        assert!(from_repo(&host, &wide, "author/dice", true, owner(&consent.archive)).await.changed);
        assert_eq!((row(&host)["version"].as_str(), row(&host).get("access_note")), (Some("1.2"), None));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn official_plugin_shows_its_access_once_and_never_blocks_the_setup() {
        let (host, dir) = owner_host();
        let install = |zip: Vec<u8>, ask: bool, approved: &'static str| {
            let host = host.clone();
            async move {
                let request = InstallRequest { id: "dice".into(), ask, ..Default::default() };
                host.install_reader(std::io::Cursor::new(&zip), &digest(&zip), crate::PLUGINS_REPO, true, Some(&request),
                    Access::Owner { approved, ask }, Some(official_integrity(&digest(&zip))), || true).await.unwrap()
            }
        };
        let consent = install(dice("1.0", &["plugins"], &[]), true, "").await.consent.unwrap();
        assert!(consent.official);
        assert!(install(dice("1.0", &["plugins"], &[]), false, "").await.changed, "мастер настройки ставит без окна");
        assert!(install(dice("1.1", &["plugins", "say"], &[]), true, "").await.changed, "обновление официального не спрашивает");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dialog_extras_follow_the_installed_source_and_declared_rights() {
        use super::super::dialog_access::PromptOptions;
        let (host, dir) = owner_host();
        let rights = ["dialog.start", "dialog.prompt", "dialog.memory", "dialog.tools"];
        let both = PromptOptions { memory: true, tools: true };
        let first = dice("1.0", &rights, &[]);
        assert!(from_repo(&host, &first, "author/dice", false, owner(&digest(&first))).await.changed);
        host.set_dialog_start_allowed("dice", true).unwrap();
        host.set_dialog_prompt_allowed("dice", true).unwrap();
        host.set_dialog_memory_allowed("dice", true).unwrap();
        host.set_dialog_tools_allowed("dice", true).unwrap();
        assert!(host.dialog_prompt_options_allowed("dice", both));

        let update = dice("1.1", &rights, &[]);
        assert!(from_repo(&host, &update, "author/dice", true, owner("")).await.changed);
        assert!(host.dialog_prompt_options_allowed("dice", both), "тот же автор сохраняет согласие");

        let reduced = dice("1.2", &["dialog.start", "dialog.prompt", "dialog.tools"], &[]);
        assert!(from_repo(&host, &reduced, "author/dice", true, owner("")).await.changed);
        assert!(!host.dialog_prompt_options_allowed("dice", both));
        assert!(host.dialog_prompt_options_allowed("dice", PromptOptions { memory: false, tools: true }));
        assert!(host.set_dialog_memory_allowed("dice", true).is_err());

        let restored = dice("1.3", &rights, &[]);
        assert!(from_repo(&host, &restored, "author/dice", true, owner(&digest(&restored))).await.changed);
        assert!(!host.dialog_prompt_options_allowed("dice", both), "новое право требует согласия");
        host.set_dialog_memory_allowed("dice", true).unwrap();
        assert!(host.dialog_prompt_options_allowed("dice", both));

        let other = dice("1.4", &rights, &[]);
        assert!(from_repo(&host, &other, "stranger/dice", false, owner(&digest(&other))).await.changed);
        assert!(!host.dialog_start_allowed("dice") && !host.dialog_prompt_options_allowed("dice", both));
        host.set_dialog_start_allowed("dice", true).unwrap();
        host.set_dialog_prompt_allowed("dice", true).unwrap();
        assert!(!host.dialog_prompt_options_allowed("dice", both));

        host.set_dialog_memory_allowed("dice", true).unwrap();
        host.set_dialog_tools_allowed("dice", true).unwrap();
        let file = dice("1.5", &rights, &[]);
        assert!(host.upload(&file, &digest(&file)).await.unwrap().changed);
        assert!(!host.dialog_start_allowed("dice") && !host.dialog_prompt_options_allowed("dice", both));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn only_a_plugin_with_its_own_repository_updates_itself() {
        let (host, dir) = owner_host();
        assert!(host.set_auto_update("dice", true).is_err());
        let zip = dice("1.0", &["tools"], &[]);
        host.upload(&zip, &digest(&zip)).await.unwrap();
        assert!(host.set_auto_update("dice", true).is_err(), "у файла нет репозитория");
        from_repo(&host, &zip, "author/dice", false, owner(&digest(&zip))).await;
        assert!(!host.auto_updating());
        host.set_auto_update("dice", true).unwrap();
        assert!(host.auto_updating());
        let next = dice("1.1", &["tools"], &[]);
        from_repo(&host, &next, "author/dice", true, owner("")).await;
        assert_eq!(row(&host)["auto_update"], true, "обновление не сбрасывает выбор");
        from_repo(&host, &next, "stranger/dice", false, owner(&digest(&next))).await;
        assert_eq!(row(&host)["auto_update"], false, "другому автору не разрешали");
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_backup_does_not_give_more_access_than_it_had() {
        for (saved, enabled) in [
            (None, true), // старые копии доступ не хранили
            (Some(vec!["network".to_string(), "network:a.com".into(), "say".into()]), true),
            (Some(vec!["network".to_string()]), false),
        ] {
            let (host, dir) = owner_host();
            let zip = dice("2.0", &["tools", "network"], &["a.com"]);
            assert!(from_repo(&host, &zip, "author/dice", false, Access::Saved(saved.as_deref())).await.changed);
            assert_eq!(row(&host)["enabled"], enabled, "{saved:?}");
            assert_eq!(row(&host)["access_note"].is_string(), !enabled);
            if !enabled {
                host.set_enabled("dice", true).await.unwrap();
                assert!(row(&host)["access_note"].is_null(), "владелец решил");
            }
            assert_eq!(host.backup_plugins()[0].access.as_ref().unwrap(), &["network", "network:a.com"]);
            host.stop_all().await;
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn waiting_archive_is_used_once_and_only_for_its_plugin() {
        let (host, dir) = owner_host();
        let file = dir.join("plugins").join(WAITING);
        let mine = ("author/dice".to_string(), String::new());
        let wait = || {
            std::fs::write(&file, "zip").unwrap();
            *host.waiting.lock().unwrap() = Some(("aa".into(), mine.clone(), None));
        };
        wait();
        assert!(host.take_waiting("aa", &mine).is_some());
        assert!(!file.exists(), "после установки архив удалён");
        for (approved, target) in [("bb", mine.clone()), ("", mine.clone()), ("aa", ("newfpv/yajarvis".into(), "vpn".into()))] {
            wait();
            assert!(host.take_waiting(approved, &target).is_none());
            assert!(!file.exists() && host.take_waiting("aa", &mine).is_none());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn community_integrity_blocks_mismatched_hashes_and_unverified_auto_updates() {
        let good = "a".repeat(64);
        let bad = "b".repeat(64);
        let sums = format!("{good}  jarvis-plugin.zip\n");
        assert_eq!(classify_community_integrity(&good, "jarvis-plugin.zip", Some(&format!("sha256:{good}")), Some(&sums)).unwrap().status, "sha256sums");
        assert!(classify_community_integrity(&good, "jarvis-plugin.zip", Some(&format!("sha256:{bad}")), Some(&sums)).unwrap_err().contains("GitHub"));
        assert!(classify_community_integrity(&good, "jarvis-plugin.zip", None, Some(&format!("{bad}  jarvis-plugin.zip\n"))).unwrap_err().contains("SHA256SUMS"));
        assert!(classify_community_integrity(&good, "jarvis-plugin.zip", None, Some(&format!("{good}  other.zip\n"))).unwrap_err().contains("SHA256SUMS"));
        assert_eq!(classify_community_integrity(&good, "jarvis-plugin.zip", Some(&format!("sha256:{good}")), None).unwrap().status, "github_digest");
        assert_eq!(classify_community_integrity(&good, "jarvis-plugin.zip", None, None).unwrap().status, "none");

        let (host, dir) = owner_host();
        let v1 = dice("1.0", &["tools"], &[]);
        assert!(from_repo(&host, &v1, "author/dice", false, owner(&digest(&v1))).await.changed);
        let v2 = dice("1.1", &["tools"], &[]);
        let unverified = access::Integrity { status: "github_digest".into(), detail: "нет SHA256SUMS".into(), sha256: digest(&v2) };
        let req = InstallRequest { id: "dice".into(), repo: "author/dice".into(), update: true, ..Default::default() };
        let res = host.install_reader(std::io::Cursor::new(&v2), &digest(&v2), "author/dice", false, Some(&req), owner(""), Some(unverified), || true).await.unwrap();
        let consent = res.consent.expect("обновление без SHA256SUMS должно показать статус проверки");
        assert_eq!(consent.integrity.unwrap().status, "github_digest");
        assert_eq!(row(&host)["version"], "1.0");
        host.note_unverified("dice", "v1.1");
        assert!(row(&host)["access_note"].as_str().unwrap().contains("SHA256SUMS"));
        host.stop_all().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn package_update_preserves_private_plugin_files_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("jarvis-update-private-{}",crate::settings::rand_hex(8)));
        let old=root.join("old");
        let next=root.join("next");
        let backup=root.join("backup");
        std::fs::create_dir_all(old.join("data/private")).unwrap();
        std::fs::set_permissions(old.join("data/private"),std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(old.join("data/private/state.enc"),b"synthetic-restored").unwrap();
        std::fs::set_permissions(old.join("data/private/state.enc"),std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::create_dir_all(next.join("data/private")).unwrap();
        std::fs::write(next.join("data/private/state.enc"),b"package-default").unwrap();
        replace_package(&next,&old,&backup).unwrap();
        assert_eq!(std::fs::read(old.join("data/private/state.enc")).unwrap(),b"synthetic-restored");
        assert_eq!(std::fs::metadata(old.join("data/private")).unwrap().permissions().mode() & 0o777,0o700);
        assert_eq!(std::fs::metadata(old.join("data/private/state.enc")).unwrap().permissions().mode() & 0o777,0o600);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn checksums_cover_every_catalog_plugin() {
        let index: serde_json::Value = serde_json::from_str(include_str!("../../../../plugins/index.json")).unwrap();
        for item in index["plugins"].as_array().unwrap() {
            let (id, version) = (item["id"].as_str().unwrap(), item["version"].as_str().unwrap());
            let assets: &[&str] = if item["kind"] == "rust" { &["jarvis-plugin-arm64.zip", "jarvis-plugin-armv7.zip"] } else { &["jarvis-plugin.zip"] };
            for asset in assets {
                let name = format!("{id}/{version}/{asset}");
                assert!(jarvis_station::checksum(KNOWN_SUMS, &name).is_some(), "нет суммы {name}: python scripts/plugin-checksums.py");
            }
        }
    }

    #[test]
    fn the_same_file_twice_is_rejected() {
        let manifest = r#"{"id":"dice","name":"Кубик","kind":"lua","category":"fun","main":"src/main.lua"}"#;
        let twice = make_zip(&[("plugin.json", manifest), ("src/main.lua", "--"), ("src\\main.lua", "os.exit()")]);
        assert!(unpack(&twice).unwrap_err().contains("дважды"));
        // Два файла с одним и тем же именем: библиотека молча показывает только последний.
        let mut same = make_zip(&[("plugin.json", manifest), ("src/main.lua", "--"), ("src/main.luX", "os.exit()")]);
        let name = b"src/main.luX";
        for at in 0..same.len() - name.len() {
            if same[at..].starts_with(name) {
                same[at + name.len() - 1] = b'a';
            }
        }
        assert!(unpack(&same).unwrap_err().contains("дважды"));
        assert!(open_archive(std::io::Cursor::new(&same)).is_err());
        assert!(unpack(&make_zip(&[("plugin.json", manifest), ("src/main.lua", "--")])).is_ok());
    }

    #[test]
    fn unpacks_nested_and_rejects_bad() {
        let z = make_zip(&[("x/plugin.json", r#"{"id":"dice","name":"Кубик","kind":"lua","category":"fun","main":"main.lua"}"#), ("x/main.lua", "--")]);
        let (files, m) = unpack(&z).unwrap();
        assert_eq!(m.id, "dice");
        assert!(files.contains_key("main.lua"));
        let bad = make_zip(&[("plugin.json", r#"{"id":"dice","name":"К","kind":"lua","category":"fun","main":"main.lua"}"#), ("../evil", "x")]);
        assert!(unpack(&bad).unwrap_err().contains("недопустимый путь"));
        let nomain = make_zip(&[("plugin.json", r#"{"id":"dice","name":"К","kind":"lua","category":"fun","main":"main.lua"}"#)]);
        assert!(unpack(&nomain).unwrap_err().contains("нет main.lua"));
    }

    #[test]
    fn offline_plugin_matches_exact_sha256_pin() {
        use sha2::{Digest, Sha256};
        let payload = b"plugin-zip-bytes";
        let sum = hex::encode(Sha256::digest(payload));
        let pins = format!("youtube={sum},../bad={sum},weather={}", "0".repeat(64));
        assert_eq!(offline_plugin(payload, &pins), Some("youtube"));
        assert_eq!(offline_plugin(b"tampered", &pins), None);
        assert_eq!(offline_plugin(payload, &format!("../bad={sum}")), None);
    }
}
