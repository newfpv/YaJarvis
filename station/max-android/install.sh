#!/system/bin/sh
set -eu
umask 077
base=/data/local/yajarvis-max
stage="$1"
action="${2:-install}"
case "$stage" in /data/local/tmp/yajarvis-max-setup-*) ;; *) exit 2 ;; esac

test "$(id -u)" = 0
test "$(getprop ro.product.device)" = yandexstation_2
test "$(getprop ro.build.version.sdk)" = 28
test "$(getprop ro.build.version.incremental)" = 5000000921
test "$(cat /sys/class/graphics/fb4/virtual_size)" = 25,16
test "$(cat /sys/class/graphics/fb5/virtual_size)" = 24,1
test "$(getenforce)" = Permissive || {
    echo "На этой сборке Android захват микрофона не проверен при SELinux Enforcing" >&2
    exit 1
}

if [ "$action" = check ]; then
    test -d /odm/etc/init
    test ! -e "$base/install.done"
    exit
fi

test "$action" = install
test ! -e "$base"
test ! -e /odm/etc/init/yajarvis-max.rc
test -z "$(pidof jarvisd || true)" || {
    echo "На колонке уже запущена установка YaJarvis. Для первого прогона нужен чистый экземпляр." >&2
    exit 1
}
dns=$(getprop net.dns1)
case "$dns" in ''|*[!0-9.]*) echo "Android не сообщил IPv4 DNS" >&2; exit 1 ;; esac

bootclasspath="${BOOTCLASSPATH:-}"
if [ -z "$bootclasspath" ]; then
    bootclasspath=$(tr '\000' '\n' </proc/1/environ | sed -n 's/^BOOTCLASSPATH=//p')
fi
test -n "$bootclasspath"

pm install -r -g "$stage/maxaudio.apk"
mkdir -m 755 "$base"
mkdir -m 755 "$base/bin" "$base/presets" "$base/presets/skins"
mkdir -m 700 "$base/data" "$base/tmp" "$base/display"
mkdir -m 771 "$base/io"
cp "$stage/jarvisd" "$stage/supervise.sh" "$stage/assistant-mode.sh" "$base/"
chmod 755 "$base/jarvisd" "$base/supervise.sh" "$base/assistant-mode.sh"
for file in core.sh start-shell indicator aplay amixer max-network; do
    cp "$stage/$file" "$base/bin/$file"
    chmod 755 "$base/bin/$file"
done
for file in playback.jar playback-voice.jar max-network.jar; do
    cp "$stage/$file" "$base/bin/$file"
    chmod 644 "$base/bin/$file"
done
printf '%s\n' "$bootclasspath" >"$base/bin/boot-classpath"
printf 'nameserver %s\n' "$dns" >"$base/resolv.conf"
chmod 644 "$base/bin/boot-classpath" "$base/resolv.conf"
for file in "$stage"/*.gif; do
    name=${file##*/}
    case "$name" in
        skin-*)
            name=${name#skin-}
            skin=${name%%-*}
            dir="$base/presets/skins/$skin"
            [ -d "$dir" ] || mkdir -m 755 "$dir"
            cp "$file" "$dir/${name#*-}"
            chmod 644 "$dir/${name#*-}"
            ;;
        *)
            cp "$file" "$base/presets/"
            chmod 644 "$base/presets/$name"
            ;;
    esac
done
for file in wake.bin oww.bin wake_oww.bin seed.json mini1-pcm; do cp "$stage/$file" "$base/data/"; done
chmod 700 "$base/data/mini1-pcm"
if [ -f "$stage/max-alisa-spot" ]; then
    cp "$stage/max-alisa-spot" "$base/data/"
    chmod 700 "$base/data/max-alisa-spot"
    model=$("$base/data/max-alisa-spot" --model-dir 2>/dev/null || true)
    if [ -n "$model" ]; then
        model=$(readlink -f "$model" || true)
        stock=$(readlink -f /data/data/com.yandex.io.sdk/files/data/data/spotter_model)
        case "$model" in
            "$stock"/*)
                if [ -n "$stock" ] && [ -f "$model/flags.txt" ] && [ -f "$model/model.tflite" ] &&
                    [ ! -L "$model/flags.txt" ] && [ ! -L "$model/model.tflite" ]; then
                    mkdir -m 700 "$base/data/max-alisa-model"
                    cp "$model/flags.txt" "$model/model.tflite" "$base/data/max-alisa-model/"
                fi
                ;;
        esac
    fi
fi
destination="$base/data/plugins/max-display-preview"
mkdir -p "$destination"
cp "$stage/display.json" "$destination/plugin.json"
cp "$stage/display.lua" "$destination/main.lua"
if [ -f "$stage/youtube.bin" ]; then
    destination="$base/data/plugins/youtube"
    mkdir -p "$destination/data"
    cp "$stage/youtube.json" "$destination/plugin.json"
    cp "$stage/youtube.bin" "$destination/plugin"
    cp "$base/resolv.conf" "$destination/data/resolv.conf"
    chmod 700 "$destination/plugin"
    printf '%s\n' '{"max-display-preview":{"enabled":true},"youtube":{"enabled":true}}' >"$base/data/plugins.json"
else
    printf '%s\n' '{"max-display-preview":{"enabled":true}}' >"$base/data/plugins.json"
fi
chown -R shell:shell "$base/data" "$base/io" "$base/tmp" "$base/display"

mount -o remount,rw /odm
trap 'mount -o remount,ro /odm' EXIT
rc=/odm/etc/init/yajarvis-max.rc
cp "$stage/yajarvis-max.rc" "$rc.new"
chmod 644 "$rc.new"
mv "$rc.new" "$rc"
restorecon "$rc"
sync
mount -o remount,ro /odm
trap - EXIT

nohup /system/bin/sh "$base/supervise.sh" </dev/null >"$base/supervisor.log" 2>&1 &
touch "$base/install.done"
