//! Памяти на маленьких колонках мало: после удаления плагина на ней не остаётся ни файлов, ни процессов.

use super::*;
use std::path::{Path, PathBuf};

fn temp() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jarvis-cleanup-{}", crate::settings::rand_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn lua_package(dir: &Path, folder: &str, id: &str, source: &str) {
    let manifest = json!({"id":id,"name":id,"version":"1","kind":"lua","category":"fun","main":"main.lua","permissions":["tools","storage"]});
    put(dir, &format!("plugins/{folder}/plugin.json"), &manifest.to_string());
    put(dir, &format!("plugins/{folder}/main.lua"), source);
}

const KEEPS_A_NOTE: &str = r#"return {tools={{name='note',description='x',parameters={},handler=function()
    jarvis.store.set('note', 'milk') return 'ok' end}}}"#;

/// Все файлы внутри папки данных, пути от неё.
fn files(dir: &Path) -> Vec<String> {
    let mut out = vec![];
    let mut queue = vec![dir.to_path_buf()];
    while let Some(next) = queue.pop() {
        for entry in std::fs::read_dir(next).unwrap().flatten() {
            if entry.path().is_dir() {
                queue.push(entry.path());
            } else if entry.file_name() != "secrets.key" {
                out.push(entry.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn removal_leaves_nothing_of_a_lua_plugin() {
    let dir = temp();
    lua_package(&dir, "shop", "shop", KEEPS_A_NOTE);
    let host = Host::new(dir.clone(), Hooks::default());
    host.load().await;
    assert_eq!(host.call_tool("note", "{}").await.as_deref(), Some("ok"));
    assert!(dir.join("plugins-data/shop.json").is_file());
    put(&dir, "plugins-data/shop.json.tmp", "{}"); // оборванная запись

    host.uninstall("shop").await.unwrap();

    assert_eq!(files(&dir), ["plugins.json"]);
    assert!(!std::fs::read_to_string(dir.join("plugins.json")).unwrap().contains("shop"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn startup_clears_what_interrupted_installs_and_earlier_removals_left() {
    let dir = temp();
    lua_package(&dir, "alive", "alive", "return {}");
    put(&dir, "plugins-data/alive.json", r#"{"note":"milk"}"#);
    lua_package(&dir, "alive.old", "alive", "return {}");
    put(&dir, "plugins/alive.tmp/main.lua", "return {}");
    put(&dir, "plugins/half.tmp/main.lua", "новая установка оборвалась");
    put(&dir, "plugins/shop.dl.zip", "недокачано");
    // обновление оборвалось между переименованиями: прежний пакет в .old, его данные уже переехали в .tmp
    lua_package(&dir, "swap.old", "swap", "return {}");
    put(&dir, "plugins/swap.tmp/data/keep.txt", "мои данные");
    put(&dir, "plugins-data/gone.json", r#"{"note":"осталось после удаления"}"#);
    put(&dir, "plugins-data/gone.json.tmp", "{}");
    // плагин ещё не переустановлен после восстановления копии: его данные ждут
    put(&dir, "plugins-data/later.json", "{}");
    put(
        &dir,
        jarvis_station::backup::RESTORE_PLUGINS_FILE,
        &json!([{"id":"later","kind":"lua","source":"file","official":false,"version":"1","enabled":true}]).to_string(),
    );

    let host = Host::new(dir.clone(), Hooks::default());
    host.load().await;

    assert_eq!(
        files(&dir),
        [
            "plugins-data/alive.json",
            "plugins-data/later.json",
            "plugins.json",
            "plugins/alive/main.lua",
            "plugins/alive/plugin.json",
            "plugins/swap/data/keep.txt",
            "plugins/swap/main.lua",
            "plugins/swap/plugin.json",
            "restore-plugins.json",
        ]
    );
    let mut running = host.running_ids();
    running.sort();
    assert_eq!(running, ["alive", "swap"]);
    host.stop_all().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn startup_brings_back_a_package_without_a_manifest_and_its_data() {
    let dir = temp();
    put(&dir, "plugins/torn.old/main.lua", "манифеста нет");
    put(&dir, "plugins/torn.tmp/data/keep.txt", "мои данные");
    put(&dir, "plugins-data/torn.json", "{}");
    // второй запуск: повреждённый пакет ждёт починки, его данные никто не стирает
    for _ in 0..2 {
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        assert_eq!(files(&dir), ["plugins-data/torn.json", "plugins.json", "plugins/torn/data/keep.txt", "plugins/torn/main.lua"]);
        assert!(host.running_ids().is_empty());
    }
    assert_eq!(std::fs::read_to_string(dir.join("plugins/torn/data/keep.txt")).unwrap(), "мои данные");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn startup_keeps_the_only_copy_of_a_package_it_cannot_bring_back() {
    let dir = temp();
    lua_package(&dir, "torn.old", "torn", "return {}");
    put(&dir, "plugins/torn.tmp/data/keep.txt", "мои данные");
    put(&dir, "plugins-data/torn.json", "{}");
    // папка не переименовывается поверх ссылки, поэтому данные из .tmp вернуть не получится
    std::os::unix::fs::symlink("нет такой папки", dir.join("plugins/torn.old/data")).unwrap();
    let host = Host::new(dir.clone(), Hooks::default());
    host.load().await;
    assert_eq!(
        files(&dir),
        [
            "plugins-data/torn.json",
            "plugins.json",
            "plugins/torn.old/data",
            "plugins/torn.old/main.lua",
            "plugins/torn.old/plugin.json",
            "plugins/torn.tmp/data/keep.txt",
        ]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// Жив ли процесс (зомби уже не занимает память).
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn removing_a_rust_plugin_stops_the_processes_it_started() {
    let dir = temp();
    let pid_file = dir.join("helper.pid");
    let source = dir.join("fixture.rs");
    let package = dir.join("plugins/helper");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        &source,
        format!(
            r##"
use std::io::{{self, Read, Write}};
fn main() -> io::Result<()> {{
    let child = std::process::Command::new("/bin/sleep").arg("120")
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn()?;
    std::fs::write({pid_file:?}, child.id().to_string())?;
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    loop {{
        let mut len = [0; 4];
        if input.read_exact(&mut len).is_err() {{ return Ok(()); }}
        let mut body = vec![0; u32::from_le_bytes(len) as usize];
        input.read_exact(&mut body)?;
        if String::from_utf8_lossy(&body).contains("\"method\":\"shutdown\"") {{ return Ok(()); }}
        let result = r#"{{"result":{{"api":1}}}}"#;
        out.write_all(&(result.len() as u32).to_le_bytes())?;
        out.write_all(result.as_bytes())?;
        out.flush()?;
    }}
}}
"##
        ),
    )
    .unwrap();
    assert!(
        std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(&source)
            .arg("-o")
            .arg(package.join("plugin"))
            .status()
            .unwrap()
            .success()
    );
    let manifest = json!({"id":"helper","name":"helper","version":"1","kind":"rust","category":"fun","main":"plugin",
        "api": 1, "arch": super::arch()});
    put(&dir, "plugins/helper/plugin.json", &manifest.to_string());
    let host = Host::new(dir.clone(), Hooks::default());
    host.load().await;
    assert_eq!(host.running_ids(), ["helper"], "{}", host.inner.lock().unwrap().plugins.get("helper").map(|p| p.err.clone()).unwrap_or_default());
    let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
    assert!(alive(pid));

    host.uninstall("helper").await.unwrap();

    for _ in 0..100 {
        if !alive(pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let survived = alive(pid);
    if survived {
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
    assert!(!survived, "процесс, запущенный плагином, пережил его удаление");
    assert!(!package.exists());
    std::fs::remove_dir_all(dir).unwrap();
}
