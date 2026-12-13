use super::*;
use std::io::Write;

pub(super) const ASSET: &str = "station-max-android.zip";
const BASE: &str = "/data/local/yajarvis-max";
const PROBE: &str = r#"getprop ro.product.device
getprop ro.build.version.sdk
getprop ro.build.version.incremental
id -u
uname -m
getenforce
cat /sys/class/graphics/fb4/virtual_size /sys/class/graphics/fb5/virtual_size 2>/dev/null
test ! -f /data/local/yajarvis-max/install.done || /data/local/yajarvis-max/jarvisd version
exit 0"#;
const FILES: &[&str] = &[
    "jarvisd", "install.sh", "supervise.sh", "core.sh", "assistant-mode.sh",
    "yajarvis-max.rc", "mini1-pcm", "aplay", "amixer", "display.json", "display.lua",
    "maxaudio.apk", "playback.jar", "playback-voice.jar", "max-network", "max-network.jar",
    "start-shell", "indicator", "wake.bin", "oww.bin", "wake_oww.bin",
    "wake.gif", "listening.gif", "thinking.gif", "mouth-0.gif", "mouth-1.gif",
    "mouth-2.gif", "mouth-3.gif",
];
const SKINS: &[&str] = &["mochi", "bubu", "niko", "lumi", "nova", "orbit", "retro", "aura"];

fn describe(text: &str, target: SocketAddrV4) -> Option<Speaker> {
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    if lines.first() != Some(&"yandexstation_2") || lines.get(1).is_none_or(|sdk| sdk.is_empty()) {
        return None;
    }
    let at = |i| lines.get(i).copied().unwrap_or("");
    let mut device = Speaker {
        ip: target.ip().to_string(),
        adb_address: target.to_string(),
        model: "Яндекс Станция Макс (Android)".into(),
        arch: "arm64".into(),
        userland: "arm64".into(),
        root: at(3) == "0",
        android: true,
        installed: at(8).into(),
        ..Default::default()
    };
    if !device.root {
        device.problems.push("Максу нужен уже разрешённый доступ с root".into());
    }
    if at(1) != "28" || at(2) != "5000000921" || at(4) != "aarch64"
        || at(6) != "25,16" || at(7) != "24,1"
    {
        device.problems.push("Проверена Станция Макс YNDX-0008 с Android 9, сборка 5000000921".into());
    }
    if at(5) != "Permissive" {
        device.problems.push("На этой сборке Android захват микрофона не проверен при SELinux Enforcing".into());
    }
    if !device.installed.is_empty() {
        device.problems.push("Режим предварительной версии поддерживает чистую установку Макса".into());
    }
    Some(device)
}

pub(super) async fn inspect(app: &Setup, target: SocketAddrV4) -> Result<Option<Speaker>, String> {
    Ok(describe(&app.shell(target, PROBE).await?, target))
}

fn required_files() -> Vec<String> {
    let expressions: Vec<_> = ["joy", "surprise", "empathy", "anger"].into_iter()
        .flat_map(|expression| (0..4).map(move |mouth| format!("{expression}-{mouth}.gif")))
        .collect();
    let presets: Vec<_> = FILES.iter().copied().filter(|name| name.ends_with(".gif"))
        .chain(expressions.iter().map(String::as_str)).collect();
    let skins: Vec<_> = SKINS.iter().flat_map(|skin| {
        presets.iter().map(move |preset| format!("skin-{skin}-{preset}"))
    }).collect();
    FILES.iter().map(|name| (*name).to_owned()).chain(expressions).chain(skins).collect()
}

fn unpack(bytes: Vec<u8>, dir: &Path) -> Result<Vec<(String, String)>, String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    let mut files = Vec::new();
    let optional = ["youtube.json", "youtube.bin", "max-alisa-spot"];
    if zip.index_for_name(optional[0]).is_some() != zip.index_for_name(optional[1]).is_some() {
        return Err("Пакет YouTube неполный".into());
    }
    let required = required_files();
    for name in required.iter().map(String::as_str).chain(optional) {
        let entry = match zip.by_name(name) {
            Ok(entry) => entry,
            Err(zip::result::ZipError::FileNotFound) if optional.contains(&name) => continue,
            Err(_) => return Err(format!("В пакете для Макса отсутствует {name}")),
        };
        if !entry.is_file() || entry.is_symlink() || entry.size() > jarvis_station::MAX_BINARY {
            return Err(format!("Некорректный файл {name}"));
        }
        let mut contents = Vec::new();
        entry.take(jarvis_station::MAX_BINARY + 1).read_to_end(&mut contents)
            .map_err(|error| error.to_string())?;
        if contents.len() as u64 > jarvis_station::MAX_BINARY || contents.is_empty() {
            return Err(format!("Некорректная длина {name}"));
        }
        std::fs::write(dir.join(name), &contents).map_err(|error| error.to_string())?;
        files.push((name.to_owned(), format!("{:x}", Sha256::digest(contents))));
    }
    Ok(files)
}

pub(super) async fn install(app: &Setup, input: Install) -> Result<String, String> {
    if !input.backup_id.is_empty() {
        return Err("Восстановление из архива при установке Макса пока недоступно".into());
    }
    let target = input.adb_address;
    let bytes = payload_named(app, ASSET).await?;
    let temp = Scratch::new()?;
    let files = unpack(bytes, &temp.0)?;
    let hash = bcrypt::hash(input.password, 10).map_err(|error| error.to_string())?;
    let seed = temp.0.join("seed.json");
    std::fs::File::create(&seed).and_then(|mut file|
        file.write_all(json!({"password_hash":hash,"timezone":input.timezone}).to_string().as_bytes()))
        .map_err(|error| error.to_string())?;
    let stage = format!("/data/local/tmp/yajarvis-max-setup-{}", token()?);
    app.shell(target, &format!("umask 077; mkdir {stage}")).await?;
    let outcome = async {
        for (name, expected) in &files {
            app.push(target, &temp.0.join(name), &format!("{stage}/{name}")).await?;
            let actual = app.shell(target, &format!("sha256sum {stage}/{name}")).await?;
            if actual.split_whitespace().next() != Some(expected) {
                return Err(format!("Файл {name} повреждён при передаче"));
            }
        }
        app.push(target, &seed, &format!("{stage}/seed.json")).await?;
        app.log("Устанавливаю адаптер Android для Станции Макс…");
        app.shell(target, &format!("/system/bin/sh {stage}/install.sh {stage}")).await?;
        let url = format!("http://{}:8080/", target.ip());
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2))
            .build().map_err(|error| error.to_string())?;
        for _ in 0..15 {
            let ready = if app.skip_panel_check {
                app.shell(target, &format!("test -f {BASE}/install.done")).await.is_ok()
            } else {
                match client.get(format!("{url}healthz")).send().await {
                    Ok(response) => response.json::<Value>().await.is_ok_and(|value| value["ready"] == true),
                    Err(_) => false,
                }
            };
            if ready {
                app.log("Выберите «Джарвис» в настройке «Кто слушает микрофон»");
                return Ok(url);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err("Панель Макса не ответила после установки".into())
    }.await;
    let _ = app.shell(target, &format!("rm -rf {stage}")).await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_wake_and_anger_for_classic_and_custom_faces() {
        let target = Scratch::new().unwrap();
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in required_files() {
            archive.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            archive.write_all(b"fixture").unwrap();
        }
        let files = unpack(archive.finish().unwrap().into_inner(), &target.0).unwrap();
        for name in ["wake.gif", "anger-3.gif", "skin-nova-wake.gif", "skin-nova-anger-3.gif"] {
            assert!(files.iter().any(|(file, _)| file == name), "{name}");
            assert!(target.0.join(name).is_file());
        }
    }

    #[test]
    fn confirms_the_android_firmware_and_both_framebuffers() {
        let target = "192.168.1.50:5555".parse().unwrap();
        assert!(describe("amlogic\n28", target).is_none());
        let good = "yandexstation_2\n28\n5000000921\n0\naarch64\nPermissive\n25,16\n24,1";
        assert!(describe(good, target).unwrap().problems.is_empty());
        for invalid in [good.replace("5000000921", "unknown"), good.replace("25,16", "24,1"),
            good.replace("Permissive", "Enforcing"), good.replace("\n0\n", "\n2000\n")]
        {
            assert!(!describe(&invalid, target).unwrap().problems.is_empty());
        }
    }
}
