#!/system/bin/sh
set -eu
umask 077
base=/data/local/yajarvis-max
cd "$base"
export PATH="$base/bin:/sbin:/system/sbin:/system/bin:/system/xbin:/odm/bin:/vendor/bin:/vendor/xbin"
export TMPDIR="$base/tmp"
export JARVIS_NO_AUTOUPDATE=1
export JARVIS_MAX_MODEL_DIR="$base/data/max-alisa-model"

mode=alice
[ ! -f "$base/tmp/jarvis.lease" ] || mode=jarvis
./jarvisd -data "$base/data" -mic "$base/io/mic.sock" -listen 0.0.0.0:8080 &
core=$!
export ANDROID_DATA=/data ANDROID_ROOT=/system
export BOOTCLASSPATH="$(cat bin/boot-classpath)"
export CLASSPATH="$base/bin/max-network.jar"
/system/bin/app_process /system/bin MaxDisplayPreview 8081 "$base/display" &
display=$!
trap 'kill "$core" "$display" 2>/dev/null || true' EXIT
trap 'exit 0' TERM INT

for attempt in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    kill -0 "$core" || exit 1
    if /vendor/xbin/wget -qO- http://127.0.0.1:8080/healthz 2>/dev/null |
        grep -q '"ready":true'; then
        /system/bin/sh "$base/assistant-mode.sh" "$mode" || true
        break
    fi
    sleep 1
done
wait "$core"
