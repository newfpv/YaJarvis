//! Профиль платформы колонки. Станция на Linux и Станция 1 на Android ставятся одним и тем же
//! установщиком; всё, чем они отличаются (пути, оболочка, автозапуск, пакет), собрано здесь,
//! а скрипты для колонки строятся из полей профиля.

use serde_json::json;

pub const INSTALL_DIR: &str = "/data/opt/jarvisd";
/// Внешний проигрыватель PCM: ядро ищет его под этим именем (Мини 1 без aplay и Android с OpenSL ES).
pub const EXTERNAL_PCM: &str = "mini1-pcm";
/// Маркеры в выводе install.sh.
pub const AUTOSTART_MANUAL: &str = "jarvis-autostart-manual";
pub const TAP_CHANGED: &str = "jarvis-tap-changed";

const MAIND: &str = "/system/vendor/quasar/maind";
const SPOTCMD: &str = "spotcmd";
/// Файлы пакета, которых может не быть ни на одной платформе.
const OPTIONAL: &[&str] = &[
    SPOTCMD,
    EXTERNAL_PCM,
    "jarvis-vqe-armhf",
    "jarvis-vqe-arm64",
    "jarvis-bio-armhf",
    "jarvis-bio-arm64",
];

/// Как колонка запускает Джарвиса при загрузке до старта Алисы.
#[derive(Clone, Copy)]
pub enum Autostart {
    /// Скрипт в /etc/init.d (корень Linux-станции перемонтируется в rw на время записи).
    InitD,
    /// Одна строка в конце скрипта запуска в /data. /system не трогаем: её нельзя писать.
    ShellHook {
        script: &'static str,
        backup: &'static str,
    },
}

pub struct Platform {
    /// Значение поля `platform` в ответе установщика.
    pub id: &'static str,
    pub label: &'static str,
    /// Папка для временных файлов установщика на колонке.
    pub tmp_dir: &'static str,
    /// Каталог рантайма jarvisd в памяти.
    pub run_dir: &'static str,
    pub shell: &'static str,
    /// Строки, которые выполняются перед каждым скриптом на колонке.
    pub prelude: &'static str,
    /// Команда проверки свободного места (`df`), в конце ей дописывается путь.
    pub df: &'static str,
    /// Соответствие вывода `uname -m` архитектуре пакета.
    pub arches: &'static [(&'static str, &'static str)],
    pub cpu_hint: &'static str,
    /// Настоящий maind, если на штатном месте лежит наша обёртка.
    pub real_maind: Option<&'static str>,
    /// Фрагмент проверки системных компонентов: дописывает недостающее в `$m`.
    pub system_check: &'static str,
    pub system_hint: &'static str,
    /// Определение ELF-архитектуры maind, если нет ни od, ни hexdump: пишет в `$b`.
    pub elf_fallback: &'static str,
    /// Печатает идентификатор платы, если это Мини 1 без aplay (звук тогда идёт через `mini1-pcm`).
    pub pcm_probe: &'static str,
    pub autostart: Autostart,
    /// Платформа не имеет aplay: звук всегда идёт через `mini1-pcm` из пакета.
    pub bundled_player: bool,
    /// Голосовой процесс Алисы перезапускается без перезагрузки колонки.
    pub voice_restart: bool,
    /// Удаление заканчивается перезагрузкой колонки, поэтому команда запускается отвязанной.
    pub uninstall_reboots: bool,
    pub required: &'static [&'static str],
}

pub static LINUX: Platform = Platform {
    id: "linux",
    label: "Linux",
    tmp_dir: "/tmp",
    run_dir: "/tmp/jarvisd",
    shell: "/bin/sh",
    prelude: r#"PATH="/usr/sbin:/usr/bin:/sbin:/bin:$PATH"; export PATH"#,
    df: "df -k",
    arches: &[
        ("aarch64", "arm64"),
        ("arm64", "arm64"),
        ("armv7l", "armv7"),
        ("armv8l", "armv7"),
    ],
    cpu_hint: "armv7 или arm64",
    real_maind: None,
    system_check: r#"test -d /etc/init.d || m="${m}init.d,"
command -v start-stop-daemon >/dev/null || m="${m}start-stop-daemon,""#,
    system_hint: "нужны /etc/init.d и start-stop-daemon",
    elf_fallback: r#"if [ -r /lib/ld-linux-aarch64.so.1 ] && [ ! -r /lib/ld-linux-armhf.so.3 ]; then b=elf_arm64; elif [ -r /lib/ld-linux-armhf.so.3 ] && [ ! -r /lib/ld-linux-aarch64.so.1 ]; then b=elf_armhf; fi"#,
    pcm_probe: r#"if [ -r /lib/ld-linux-armhf.so.3 ] && [ -r /system/vendor/quasar/libs/libasound.so.2 ]; then
    tr -d '\000' 2>/dev/null </proc/device-tree/amlogic-dt-id || true
fi"#,
    autostart: Autostart::InitD,
    bundled_player: false,
    voice_restart: false,
    uninstall_reboots: true,
    required: &[
        "jarvisd",
        "jarvis-supervisor",
        "jarvisd.sh",
        "S98jarvisd",
        "wake.bin",
        "oww.bin",
        "wake_oww.bin",
        "vqe_tap-armhf.so",
        "vqe_tap-arm64.so",
    ],
};

/// Станция 1 (Android 6, toolbox): нет /tmp, /bin/sh и /etc/init.d; awk, sha256sum, start-stop-daemon
/// и нормальный df есть только в busybox. Они подключаются функциями, ничего на колонке не создаётся.
pub static ANDROID: Platform = Platform {
    id: "android",
    label: "Android (Станция 1)",
    tmp_dir: "/data/local/tmp",
    run_dir: "/dev/jarvisd",
    shell: "/system/bin/sh",
    prelude: r#"ANDROID_ROOT=/system; ANDROID_DATA=/data; export ANDROID_ROOT ANDROID_DATA
for a in awk cp mv rm mkdir chmod df du dd od hexdump sha256sum sed tr wc sort grep head tail id uname printf date mount umount start-stop-daemon; do
    eval "$a() { /system/bin/busybox-smp $a \"\$@\"; }"
done"#,
    df: "df -kP",
    arches: &[("aarch64", "android-arm64"), ("arm64", "android-arm64")],
    cpu_hint: "arm64",
    real_maind: Some("/data/opt/jarvisd/real/maind"),
    system_check: "",
    system_hint: "",
    elf_fallback: "",
    pcm_probe: "",
    autostart: Autostart::ShellHook {
        script: "/data/dropbear/start.sh",
        backup: "/data/quasar/dropbear-start.sh.before-jarvis",
    },
    bundled_player: true,
    voice_restart: true,
    uninstall_reboots: false,
    required: &[
        "jarvisd",
        "jarvis-supervisor",
        "jarvisd.sh",
        "wake.bin",
        "oww.bin",
        "wake_oww.bin",
        "vqe_tap-arm64.so",
        EXTERNAL_PCM,
    ],
};

impl Platform {
    pub fn is_android(&self) -> bool {
        self.id == ANDROID.id
    }

    pub fn arch(&self, uname_m: &str) -> &'static str {
        self.arches
            .iter()
            .find(|(raw, _)| *raw == uname_m)
            .map_or("", |(_, arch)| arch)
    }

    pub fn asset_name(&self, arch: &str) -> String {
        format!("station-{arch}.zip")
    }

    pub fn stage_prefix(&self) -> String {
        format!("{}/jarvis-setup-stage", self.tmp_dir)
    }

    /// Файлы пакета и признак «обязателен».
    pub fn package_files(&self) -> Vec<(&'static str, bool)> {
        let required = self.required.iter().map(|name| (*name, true));
        let optional = OPTIONAL
            .iter()
            .filter(|name| !self.required.contains(name))
            .map(|name| (*name, false));
        required.chain(optional).collect()
    }

    /// Скрипт для колонки с общим началом.
    pub fn script(&self, body: &str) -> String {
        format!("{}\n{body}", self.prelude)
    }

    pub fn exec_script(&self, stage: &str, name: &str) -> String {
        format!("{} {stage}/{name}", self.shell)
    }

    pub fn panel_port_command(&self) -> String {
        format!("cat {}/port 2>/dev/null || true", self.run_dir)
    }

    pub fn uninstall_command(&self) -> String {
        let script = format!("{INSTALL_DIR}/jarvisd.sh uninstall");
        if self.uninstall_reboots {
            format!("start-stop-daemon -S -b -x {} -- {script}", self.shell)
        } else {
            format!("{} {script}", self.shell)
        }
    }

    pub fn reboot_command(&self) -> String {
        format!("start-stop-daemon -S -b -x {} -- -c 'sync; sleep 1; reboot'", self.shell)
    }

    pub fn inspect_script(&self) -> String {
        let real_maind = self
            .real_maind
            .map(|path| format!("[ -x {path} ] && mb={path}"))
            .unwrap_or_default();
        INSPECT_SH
            .replace("@MAIND@", MAIND)
            .replace("@REAL_MAIND@", &real_maind)
            .replace("@DF@", self.df)
            .replace("@TMP@", self.tmp_dir)
            .replace("@ELF_FALLBACK@", self.elf_fallback)
            .replace("@PCM_PROBE@", self.pcm_probe)
            .replace("@SYSTEM_CHECK@", self.system_check)
            .replace("@INSTALL_DIR@", INSTALL_DIR)
    }

    /// Останавливает прежнюю версию и ждёт её завершения. Нужны переменная `$d` (каталог установки).
    pub fn stop_old_script(&self) -> String {
        STOP_OLD_SH.replace("@RUN@", self.run_dir)
    }

    pub fn restore_script(&self, stage: &str) -> String {
        format!(
            r#"set -eu
d={INSTALL_DIR}; s={stage}
{}
{COPY_BACKUP_SH}
sync
"$d/jarvisd.sh" start"#,
            self.stop_old_script()
        )
    }

    /// Что показать пользователю, если автозапуск не удалось записать: строка журнала и предупреждение.
    pub fn manual_autostart(&self) -> (String, String) {
        match self.autostart {
            Autostart::InitD => (
                format!("Скрипт для ручной настройки автозапуска сохранён в {INSTALL_DIR}/S98jarvisd"),
                format!(
                    "Автозапуск не удалось записать в прошивку. Настройте запуск {INSTALL_DIR}/S98jarvisd start до запуска Quasar и перезагрузите колонку."
                ),
            ),
            Autostart::ShellHook { script, .. } => {
                let hook = self.hook_line();
                (
                    format!("Автозапуск не записан: {script} не найден или не прошёл проверку. Добавьте в конец {script} строку: {hook}"),
                    format!("Автозапуск не настроен. Добавьте в конец {script} строку: {hook}"),
                )
            }
        }
    }

    fn hook_line(&self) -> String {
        format!("[ ! -x {INSTALL_DIR}/jarvisd.sh ] || {} {INSTALL_DIR}/jarvisd.sh boot", self.shell)
    }

    fn autostart_script(&self) -> String {
        match self.autostart {
            Autostart::InitD => INIT_D_SH.to_owned(),
            Autostart::ShellHook { script, backup } => SHELL_HOOK_SH
                .replace("@SCRIPT@", script)
                .replace("@BACKUP@", backup)
                .replace("@HOOK@", &self.hook_line())
                .replace("@SHELL@", self.shell),
        }
    }

    /// Скрипт установки. Файлы пакета уже лежат в `stage`.
    pub fn install_script(
        &self,
        stage: &str,
        userland: &str,
        digest: &str,
        version: &str,
        has_backup: bool,
    ) -> Result<String, String> {
        if !matches!(userland, "armhf" | "arm64")
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            || version.is_empty()
        {
            return Err("Повреждён пакет установки".into());
        }
        let pending = json!({"version":version,"sha256":digest}).to_string();
        let restore_block = if has_backup { COPY_BACKUP_SH } else { "" };
        Ok(INSTALL_SH
            .replace("@STAGE@", stage)
            .replace("@INSTALL_DIR@", INSTALL_DIR)
            .replace("@USERLAND@", userland)
            .replace("@AUTOSTART@", &self.autostart_script())
            .replace("@STOP_OLD@", &self.stop_old_script())
            .replace("@RESTORE@", restore_block)
            .replace("@PENDING@", &pending)
            .replace("@TAP_CHANGED@", TAP_CHANGED)
            .replace("@AUTOSTART_MANUAL@", AUTOSTART_MANUAL))
    }
}

const INSPECT_SH: &str = r#"mb=@MAIND@; @REAL_MAIND@
id -u; uname -m; head -c 160 /proc/device-tree/model 2>/dev/null | tr -d '\000\n'; printf '\n'; @DF@ /data 2>/dev/null | awk 'END{print $4}'; awk '/MemTotal/{print $2}' /proc/meminfo; b=$({ dd if=$mb bs=1 count=20 2>/dev/null | od -An -tu1 2>/dev/null || od -An -tu1 -N20 $mb 2>/dev/null || hexdump -v -n 20 -e '1/1 "%u "' $mb 2>/dev/null || dd if=$mb bs=1 count=20 2>/dev/null | od -t u1 2>/dev/null; } | tr '\n' ' ')
if [ -z "$(printf '%s' "$b" | tr -d ' \t')" ] && [ -f $mb ]; then
    :
    @ELF_FALLBACK@
fi
printf '%s\n' "$b"; m=""
@SYSTEM_CHECK@
if [ -z "$m" ]; then echo ready; else echo "missing:${m%,}"; fi
d=@INSTALL_DIR@
if [ -f "$d/jarvisd.prev-rust" ]; then du -k "$d/jarvisd.prev-rust" 2>/dev/null | awk '{print $1}'; else echo 0; fi
@DF@ @TMP@ 2>/dev/null | awk 'END{print $4}'
for model in wake.bin oww.bin wake_oww.bin; do if [ -e "$d/$model" ]; then echo 1; else echo 0; fi; done
if command -v aplay >/dev/null; then echo aplay; else echo missing; fi
@PCM_PROBE@"#;

const STOP_OLD_SH: &str = r#"if [ -x "$d/jarvisd.sh" ]; then
    pids=""
    for pf in @RUN@/loop.pid @RUN@/jarvisd.pid @RUN@/vqe.pid; do
        if [ -r "$pf" ]; then
            p=$(cat "$pf" 2>/dev/null || true)
            if [ -n "$p" ] && kill -0 "$p" 2>/dev/null; then
                pids="$pids $p"
            fi
        fi
    done
    "$d/jarvisd.sh" stop || true
    if [ -n "$pids" ]; then
        i=0
        while [ "$i" -lt 5 ]; do
            alive=0
            for p in $pids; do
                if kill -0 "$p" 2>/dev/null; then
                    alive=1
                    break
                fi
            done
            if [ "$alive" = 0 ]; then
                break
            fi
            sleep 1
            i=$((i + 1))
        done
        killed=0
        for p in $pids; do
            if kill -0 "$p" 2>/dev/null; then
                kill -9 "$p" 2>/dev/null || true
                killed=1
            fi
        done
        if [ "$killed" = 1 ]; then
            sleep 1
        fi
    fi
fi
rm -f @RUN@/port @RUN@/rust.ready"#;

const COPY_BACKUP_SH: &str = r#"if [ -d "$s/backup" ]; then
    cp -rf "$s/backup/." "$d/"
    chmod 600 "$d/settings.json" "$d/plugins.json" "$d/restore-plugins.json" 2>/dev/null || true
    chmod 600 "$d"/plugins-data/*.json "$d"/plugins/*/data.json 2>/dev/null || true
fi"#;

const INSTALL_SH: &str = r#"set -eu
d=@INSTALL_DIR@; s=@STAGE@
mkdir -p "$d"
test ! -e "$d/update-rust.json"
rm -f "$d/jarvisd.prev-rust"
cp "$s/jarvisd" "$d/jarvisd.next-rust"
chmod 755 "$d/jarvisd.next-rust"
cp "$s/jarvis-supervisor" "$d/jarvis-supervisor.new"
chmod 755 "$d/jarvis-supervisor.new"
for name in wake.bin oww.bin wake_oww.bin; do test -e "$d/$name" || cp "$s/$name" "$d/$name"; done
tap_changed=0
old_tap=""
new_tap="$(sha256sum "$s/vqe_tap-@USERLAND@.so" | awk '{print $1}')"
if [ -f "$d/vqe_tap.so" ]; then
    old_tap="$(sha256sum "$d/vqe_tap.so" | awk '{print $1}')"
fi
if [ "$new_tap" != "$old_tap" ]; then
    cp "$s/vqe_tap-@USERLAND@.so" "$d/vqe_tap.so.new"
    chmod 755 "$d/vqe_tap.so.new"
fi
if [ -f "$s/spotcmd" ]; then cp "$s/spotcmd" "$d/spotcmd"; chmod 755 "$d/spotcmd"; fi
if [ -f "$s/mini1-pcm" ]; then
    cp "$s/mini1-pcm" "$d/mini1-pcm.new"
    chmod 755 "$d/mini1-pcm.new"
    mv -f "$d/mini1-pcm.new" "$d/mini1-pcm"
fi
if [ -f "$s/jarvis-vqe-@USERLAND@" ]; then
    cp "$s/jarvis-vqe-@USERLAND@" "$d/jarvis-vqe.new"
    chmod 755 "$d/jarvis-vqe.new"
fi
if [ -f "$s/jarvis-bio-@USERLAND@" ]; then
    cp "$s/jarvis-bio-@USERLAND@" "$d/jarvis-bio.new"
    chmod 755 "$d/jarvis-bio.new"
fi
@AUTOSTART@
@STOP_OLD@
for manifest in "$s"/module-*.json; do
    if [ -f "$manifest" ]; then
        id=${manifest##*/module-}
        id=${id%.json}
        [ ! -e "$d/plugins/$id/plugin.json" ] || continue
        mkdir -p "$d/plugins/$id"
        cp "$manifest" "$d/plugins/$id/plugin.json"
    fi
done
cp "$s/jarvisd.sh" "$d/jarvisd.sh"
chmod 755 "$d/jarvisd.sh"
mv "$d/jarvis-supervisor.new" "$d/jarvis-supervisor"
if [ -f "$d/jarvis-vqe.new" ]; then
    mv -f "$d/jarvis-vqe.new" "$d/jarvis-vqe"
fi
if [ -f "$d/jarvis-bio.new" ]; then
    mv -f "$d/jarvis-bio.new" "$d/jarvis-bio"
fi
if [ -f "$d/vqe_tap.so.new" ]; then
    mv "$d/vqe_tap.so.new" "$d/vqe_tap.so"
    tap_changed=1
fi
@RESTORE@
cp "$s/seed.json" "$d/seed.json"
chmod 600 "$d/seed.json"
rm -f "$s/seed.json" "$d/disabled" "$d/update-rust.error"
printf '%s' '@PENDING@' > "$d/update-rust.tmp"
mv "$d/update-rust.tmp" "$d/update-rust.json"
sync
"$d/jarvisd.sh" boot
if [ "$tap_changed" = 1 ]; then
    printf '%s\n' '@TAP_CHANGED@'
fi
if [ "$manual" = 1 ]; then
    printf '%s\n' '@AUTOSTART_MANUAL@'
fi"#;

const INIT_D_SH: &str = r#"init=/etc/init.d/S98jarvisd
if [ -e /etc/init.d/S97quasar ]; then
    init=/etc/init.d/S96jarvisd
fi
manual=0
if [ ! -f "$init" ]; then
    if mount -o remount,rw /; then
        tmp=$(dirname "$init")/.jarvisd-init.$$
        if [ -d "$init" ] || ! (cp "$s/S98jarvisd" "$tmp" && chmod 755 "$tmp" && mv -f "$tmp" "$init"); then
            rm -f "$tmp" || true
            manual=1
        fi
        if [ "$init" = /etc/init.d/S96jarvisd ] && [ -f /etc/init.d/S98jarvisd ]; then
            rm -f /etc/init.d/S98jarvisd || true
        fi
        mount -o remount,ro /
    else
        manual=1
    fi
elif [ "$init" = /etc/init.d/S96jarvisd ] && [ -f /etc/init.d/S98jarvisd ]; then
    if mount -o remount,rw /; then
        rm -f /etc/init.d/S98jarvisd || true
        mount -o remount,ro /
    fi
fi
if [ "$manual" = 1 ]; then
    cp "$s/S98jarvisd" "$d/S98jarvisd"
    chmod 755 "$d/S98jarvisd"
fi"#;

/// Идемпотентно дописывает хук в конец скрипта запуска. Оригинал сохраняется один раз;
/// результат проверяется `sh -n`, пока он не записан на место. Файл переписывается через `cat >`,
/// чтобы сохранились права и владелец.
const SHELL_HOOK_SH: &str = r#"hook_file=@SCRIPT@
manual=0
if [ -f "$hook_file" ]; then
    if ! grep -q 'jarvisd.sh boot' "$hook_file"; then
        [ -e @BACKUP@ ] || cp "$hook_file" @BACKUP@
        new="$d/hook.new"
        { cat "$hook_file"; [ -z "$(tail -c 1 "$hook_file")" ] || echo; echo '@HOOK@'; } > "$new"
        if @SHELL@ -n "$new" && grep -q 'jarvisd.sh boot' "$new"; then
            cat "$new" > "$hook_file" || manual=1
        else
            manual=1
        fi
        rm -f "$new"
    fi
else
    manual=1
fi"#;

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0";

    #[test]
    fn profiles_keep_every_difference_in_one_place() {
        assert_eq!(LINUX.stage_prefix(), "/tmp/jarvis-setup-stage");
        assert_eq!(ANDROID.stage_prefix(), "/data/local/tmp/jarvis-setup-stage");
        assert_eq!((LINUX.run_dir, ANDROID.run_dir), ("/tmp/jarvisd", "/dev/jarvisd"));
        assert_eq!((LINUX.shell, ANDROID.shell), ("/bin/sh", "/system/bin/sh"));
        assert_eq!((LINUX.df, ANDROID.df), ("df -k", "df -kP"));
        assert_eq!(LINUX.asset_name("armv7"), "station-armv7.zip");
        assert_eq!(ANDROID.asset_name("android-arm64"), "station-android-arm64.zip");
        assert!(!LINUX.is_android() && ANDROID.is_android());
        assert!(LINUX.voice_restart != ANDROID.voice_restart && LINUX.bundled_player != ANDROID.bundled_player);
    }

    #[test]
    fn cpu_maps_to_the_package_architecture() {
        assert_eq!(LINUX.arch("armv7l"), "armv7");
        assert_eq!(LINUX.arch("aarch64"), "arm64");
        assert_eq!(LINUX.arch("mips"), "");
        assert_eq!(ANDROID.arch("aarch64"), "android-arm64");
        assert_eq!(ANDROID.arch("armv7l"), "");
    }

    #[test]
    fn package_files_differ_by_platform() {
        let linux = LINUX.package_files();
        let android = ANDROID.package_files();
        assert!(linux.contains(&("S98jarvisd", true)) && linux.contains(&("vqe_tap-armhf.so", true)));
        assert!(linux.contains(&(EXTERNAL_PCM, false)) && linux.contains(&("spotcmd", false)));
        assert!(android.contains(&(EXTERNAL_PCM, true)) && android.contains(&("spotcmd", false)));
        assert!(!android.iter().any(|(name, _)| matches!(*name, "S98jarvisd" | "vqe_tap-armhf.so")));
        for files in [&linux, &android] {
            let names: Vec<_> = files.iter().map(|(name, _)| name).collect();
            assert_eq!(names.len(), names.iter().collect::<std::collections::BTreeSet<_>>().len());
        }
    }

    #[test]
    fn scripts_get_the_platform_prelude() {
        assert!(LINUX.script("id").starts_with("PATH=\"/usr/sbin"));
        let android = ANDROID.script("id");
        assert!(android.contains("ANDROID_DATA=/data") && android.contains("busybox-smp"));
        assert!(android.contains("sha256sum") && android.contains("start-stop-daemon") && android.ends_with("\nid"));
        assert_eq!(LINUX.exec_script("/tmp/s", "install.sh"), "/bin/sh /tmp/s/install.sh");
        assert_eq!(ANDROID.exec_script("/data/local/tmp/s", "install.sh"), "/system/bin/sh /data/local/tmp/s/install.sh");
    }

    #[test]
    fn inspect_script_uses_profile_paths_and_commands() {
        let linux = LINUX.inspect_script();
        assert!(linux.contains("df -k /data") && linux.contains("df -k /tmp 2>"));
        assert!(linux.contains("test -d /etc/init.d") && linux.contains("ld-linux-armhf"));
        assert!(!linux.contains("real/maind") && !linux.contains('@'));
        let android = ANDROID.inspect_script();
        assert!(android.contains("df -kP /data") && android.contains("df -kP /data/local/tmp 2>"));
        assert!(android.contains("[ -x /data/opt/jarvisd/real/maind ] && mb=/data/opt/jarvisd/real/maind"));
        assert!(!android.contains("init.d") && !android.contains("ld-linux") && !android.contains('@'));
        assert!(linux.contains("amlogic-dt-id") && !android.contains("amlogic-dt-id"));
    }

    #[test]
    fn runtime_dir_and_commands_follow_the_profile() {
        assert_eq!(LINUX.panel_port_command(), "cat /tmp/jarvisd/port 2>/dev/null || true");
        assert_eq!(ANDROID.panel_port_command(), "cat /dev/jarvisd/port 2>/dev/null || true");
        assert_eq!(
            LINUX.uninstall_command(),
            "start-stop-daemon -S -b -x /bin/sh -- /data/opt/jarvisd/jarvisd.sh uninstall"
        );
        assert_eq!(ANDROID.uninstall_command(), "/system/bin/sh /data/opt/jarvisd/jarvisd.sh uninstall");
        assert!(ANDROID.reboot_command().contains("-x /system/bin/sh") && LINUX.reboot_command().contains("-x /bin/sh"));
        for platform in [&LINUX, &ANDROID] {
            let stop = platform.stop_old_script();
            assert!(stop.contains(&format!("{}/jarvisd.pid", platform.run_dir)));
            assert!(stop.contains("kill -0 \"$p\""));
            assert!(stop.ends_with(&format!("rm -f {0}/port {0}/rust.ready", platform.run_dir)));
            assert!(!platform.restore_script("/s").contains('@'));
        }
    }

    #[test]
    fn install_script_tracks_tap_changes_and_optional_backup_restore() {
        let plain = LINUX.install_script("/tmp/s", "arm64", HEX, "0.10.16", false).unwrap();
        assert!(plain.contains("tap_changed=0") && plain.contains(TAP_CHANGED));
        assert!(plain.contains("jarvis-vqe-arm64") && plain.contains("jarvis-bio-arm64"));
        assert!(!plain.contains("$s/backup") && !plain.contains('@'));

        let with_backup = LINUX.install_script("/tmp/s", "arm64", HEX, "0.10.16", true).unwrap();
        assert!(with_backup.contains("cp -rf \"$s/backup/.\" \"$d/\""));
        assert!(with_backup.find("$s/backup").unwrap() < with_backup.find("$s/seed.json").unwrap());
    }

    #[test]
    fn install_script_rejects_a_damaged_package() {
        assert!(LINUX.install_script("/s", "mips", HEX, "1.0", false).is_err());
        assert!(LINUX.install_script("/s", "arm64", "abc", "1.0", false).is_err());
        assert!(LINUX.install_script("/s", "arm64", HEX, "1.0'; rm", false).is_err());
        assert!(LINUX.install_script("/s", "arm64", HEX, "", false).is_err());
    }

    #[test]
    fn linux_install_uses_init_d_and_android_uses_the_shell_hook() {
        let linux = LINUX.install_script("/tmp/s", "arm64", HEX, "0.10.39", false).unwrap();
        assert!(linux.contains("init=/etc/init.d/S98jarvisd") && linux.contains("remount,rw /"));
        assert!(!linux.contains("/data/dropbear") && !linux.contains("/dev/jarvisd"));

        let android = ANDROID.install_script("/data/local/tmp/s", "arm64", HEX, "0.10.39", false).unwrap();
        assert!(android.contains("hook_file=/data/dropbear/start.sh"));
        assert!(android.contains("/data/quasar/dropbear-start.sh.before-jarvis"));
        assert!(android.contains("[ ! -x /data/opt/jarvisd/jarvisd.sh ] || /system/bin/sh /data/opt/jarvisd/jarvisd.sh boot"));
        assert!(android.contains("/dev/jarvisd/port"));
        assert!(!android.contains("/etc/init.d") && !android.contains("remount") && !android.contains("/tmp/jarvisd"));
        assert!(!android.contains("/system/etc/rc.local") && !android.contains('@'));
    }

    #[test]
    fn manual_autostart_tells_where_to_add_the_line() {
        let (log, warning) = ANDROID.manual_autostart();
        for text in [&log, &warning] {
            assert!(text.contains("/data/dropbear/start.sh"));
            assert!(text.contains("/system/bin/sh /data/opt/jarvisd/jarvisd.sh boot"));
        }
        assert!(LINUX.manual_autostart().0.contains("/data/opt/jarvisd/S98jarvisd"));
    }

    #[cfg(unix)]
    #[test]
    fn generated_scripts_are_valid_shell() {
        for platform in [&LINUX, &ANDROID] {
            let scripts = [
                platform.script(&platform.inspect_script()),
                platform.script(&platform.install_script("/s", "arm64", HEX, "1.0", true).unwrap()),
                platform.script(&platform.restore_script("/s")),
                platform.script(&platform.stop_old_script()),
            ];
            for script in scripts {
                let mut check = std::process::Command::new("sh")
                    .arg("-n")
                    .stdin(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                std::io::Write::write_all(&mut check.stdin.take().unwrap(), script.as_bytes()).unwrap();
                let out = check.wait_with_output().unwrap();
                assert!(out.status.success(), "{}: {}", platform.id, String::from_utf8_lossy(&out.stderr));
            }
        }
    }

    /// Запускает блок автозапуска Android в обычной оболочке на временных файлах.
    #[cfg(unix)]
    fn run_hook(start_sh: Option<&[u8]>, tag: &str) -> (String, Option<String>, Option<String>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("jarvis-hook-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("start.sh");
        let backup = dir.join("start.sh.before-jarvis");
        if let Some(content) = start_sh {
            std::fs::write(&script, content).unwrap();
        }
        let script_path: &'static str = Box::leak(script.to_str().unwrap().to_owned().into_boxed_str());
        let backup_path: &'static str = Box::leak(backup.to_str().unwrap().to_owned().into_boxed_str());
        let platform = Platform {
            shell: "sh",
            autostart: Autostart::ShellHook { script: script_path, backup: backup_path },
            ..ANDROID
        };
        let body = format!("d={}\nmanual=0\n{}\necho manual=$manual", dir.display(), platform.autostart_script());
        let out = std::process::Command::new("sh").arg("-ceu").arg(body).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let manual = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        let read = |path: &std::path::Path| std::fs::read_to_string(path).ok();
        (manual, read(&script), read(&backup), dir)
    }

    #[cfg(unix)]
    #[test]
    fn shell_hook_is_appended_once_and_the_original_is_backed_up() {
        let original = "#!/bin/sh\necho start\nexit_code=0"; // без завершающего перевода строки
        let (manual, script, backup, dir) = run_hook(Some(original.as_bytes()), "append");
        assert_eq!(manual, "manual=0");
        let hook = "[ ! -x /data/opt/jarvisd/jarvisd.sh ] || sh /data/opt/jarvisd/jarvisd.sh boot";
        assert_eq!(script.unwrap(), format!("{original}\n{hook}\n"));
        assert_eq!(backup.unwrap(), original);

        // Повторная установка ничего не меняет и не делает лишний бэкап.
        let installed = std::fs::read(dir.join("start.sh")).unwrap();
        let (manual, again, backup, _) = run_hook(Some(&installed), "append");
        assert_eq!(manual, "manual=0");
        assert_eq!(again.unwrap().as_bytes(), installed);
        assert!(backup.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn shell_hook_is_left_to_the_user_without_a_start_script_or_with_a_broken_one() {
        let (manual, script, backup, dir) = run_hook(None, "missing");
        assert_eq!(manual, "manual=1");
        assert!(script.is_none() && backup.is_none());
        let _ = std::fs::remove_dir_all(dir);

        let broken = "echo 'unterminated\n";
        let (manual, script, _, dir) = run_hook(Some(broken.as_bytes()), "broken");
        assert_eq!(manual, "manual=1");
        assert_eq!(script.unwrap(), broken);
        let _ = std::fs::remove_dir_all(dir);
    }
}
