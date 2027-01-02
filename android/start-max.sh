#!/system/bin/sh
# Запуск YaJarvis на рутованной Яндекс Станции Макс (YNDX-00053, Android 9).
# Без записи в /system, /vendor, iptables и без добавления в автозагрузку.
# Использование: sh start-max.sh [--no-mic] [--restart]
set -eu

no_mic=0
restart=0
for arg in "$@"; do
    case "$arg" in
        --no-mic) no_mic=1 ;;
        --restart) restart=1 ;;
        -h|--help)
            echo "Использование: sh start-max.sh [--no-mic] [--restart]"
            exit 0
            ;;
        *)
            echo "Неизвестный аргумент: $arg" >&2
            exit 2
            ;;
    esac
done

say() { echo "jarvis: $*"; }
die() { echo "jarvis: $*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || die "нужен root (id -u = 0)"
model=$(getprop ro.product.model 2>/dev/null || true)
[ "$model" = "yandexstation_2" ] || die "ожидалась модель yandexstation_2, получено: ${model:-пусто}"

DIR=$(CDPATH= cd "$(dirname "$0")" && pwd)
DATA="$DIR/data"
# Как и в JarvisSetup, даём ядру выбрать свободный порт, если адрес не задан явно.
set --
if [ -n "${JARVIS_LISTEN:-}" ]; then set -- -listen "$JARVIS_LISTEN"; fi

own_pids() {
    for pid in $(pidof jarvisd 2>/dev/null || true); do
        path=$(readlink "/proc/$pid/exe" 2>/dev/null || true)
        case "$path" in
            "$DIR/jarvisd"|"$DIR/jarvisd (deleted)") echo "$pid" ;;
            *) die "работает другая копия YaJarvis (pid: $pid). Остановите её перед запуском." ;;
        esac
    done
}
cur_pid=$(own_pids)
if [ -n "$cur_pid" ] && [ "$restart" -eq 0 ]; then
    say "jarvisd уже запущен (pid: $cur_pid). Используйте --restart для перезапуска."
    exit 0
fi

mkdir -p "$DATA" /tmp/jarvisd
chmod 755 /tmp/jarvisd

for bin in aaudio-sink mini1-pcm; do
    [ -f "$DIR/$bin" ] || die "нет файла $DIR/$bin"
    if [ ! -f "$DATA/$bin" ] || ! cmp -s "$DIR/$bin" "$DATA/$bin"; then
        cp -f "$DIR/$bin" "$DATA/$bin"
        chmod 755 "$DATA/$bin"
    fi
done

for mdl in wake.bin oww.bin wake_oww.bin; do
    if [ -f "$DIR/$mdl" ] && [ ! -f "$DATA/$mdl" ]; then
        cp -f "$DIR/$mdl" "$DATA/$mdl"
        chmod 644 "$DATA/$mdl"
    fi
done

for req in jarvisd dns-stub libyandexvqe.so max-mic.sh; do
    [ -f "$DIR/$req" ] || die "нет файла $DIR/$req"
done
for execf in "$DIR/jarvisd" "$DIR/dns-stub" "$DATA/aaudio-sink" "$DATA/mini1-pcm"; do
    chmod 755 "$execf"
done
chmod 755 "$DIR/max-mic.sh"

valid_ipv4() {
    case "${1:-}" in
        ''|*[!0-9.]*) return 1 ;;
        *.*.*.*) return 0 ;;
        *) return 1 ;;
    esac
}

if ! pidof dns-stub >/dev/null 2>&1; then
    dns1=$(getprop net.dns1 2>/dev/null || true)
    if ! valid_ipv4 "$dns1"; then
        dns1=$(ip route show default 2>/dev/null | awk '{for (i=1;i<=NF;i++) if ($i=="via") {print $(i+1); exit}}' || true)
    fi
    if ! valid_ipv4 "$dns1"; then
        dns1="1.1.1.1"
    fi
    if [ "$dns1" = "1.1.1.1" ]; then
        dns2="8.8.8.8"
    else
        dns2="1.1.1.1"
    fi
    say "запускаю dns-stub ($dns1, резерв $dns2)"
    setsid "$DIR/dns-stub" "$dns1" "$dns2" </dev/null >>"$DIR/dns-stub.log" 2>&1 &
    sleep 1
fi

if [ "$no_mic" -eq 0 ]; then
    # Прошивка может быть незнакомой, а Алиса — не слушать микрофон. Панель и музыка работают и без него.
    sh "$DIR/max-mic.sh" on || say "микрофон не подключён (причина выше), запускаю без него" >&2
else
    say "перехват микрофона пропущен (--no-mic)"
fi

cur_pid=$(own_pids)
if [ -n "$cur_pid" ]; then
    say "останавливаю прежний jarvisd (pid: $cur_pid)"
    for p in $cur_pid; do kill "$p" 2>/dev/null || true; done
    i=0
    while [ "$i" -lt 25 ]; do
        pidof jarvisd >/dev/null 2>&1 || break
        i=$((i + 1))
        sleep 0.2
    done
    rem=$(own_pids)
    if [ -n "$rem" ]; then
        for p in $rem; do kill -9 "$p" 2>/dev/null || true; done
        sleep 0.5
    fi
fi

# Читаем только сообщения этого запуска, чтобы не показать порт прошлого сеанса.
log="$DIR/jarvisd.log"
offset=0
if [ -f "$log" ]; then offset=$(wc -c < "$log"); fi
setsid "$DIR/jarvisd" -data "$DATA" "$@" </dev/null >>"$log" 2>&1 &
new_pid=$!
port=""
for n in 1 2 3 4 5 6 7 8 9 10; do
    sleep 1
    kill -0 "$new_pid" 2>/dev/null || die "ядро завершило работу. Проверьте $log"
    port=$(tail -c "+$((offset + 1))" "$log" | sed -n 's|.*http(s)://<ip колонки>:\([0-9][0-9]*\).*|\1|p' | tail -n 1)
    [ -n "$port" ] && break
done

# Ядро берёт адрес из -listen, затем из data/listen. При привязке к одному
# интерфейсу нельзя подставлять вместо него адрес Wi-Fi.
listen=${JARVIS_LISTEN:-}
if [ -z "$listen" ] && [ -f "$DATA/listen" ]; then
    listen=$(awk 'NF { print $1; exit }' "$DATA/listen")
fi
ip=${listen%:*}
case "$ip" in
    ""|0.0.0.0|"[::]")
        ip=$(ip -4 addr show wlan0 2>/dev/null | awk '/inet / {sub(/\/.*/, "", $2); print $2; exit}' || true)
        [ -n "$ip" ] || ip="<IP_КОЛОНКИ>" ;;
esac
say "запущен (pid: $new_pid)"
if [ -z "$port" ]; then
    say "порт панели пока неизвестен. Проверьте $log"
    exit 0
fi
say "панель: http://$ip:$port/"
say "проверка: http://$ip:$port/healthz"
say "остановка: sh \"$DIR/stop-max.sh\" (полный откат микрофона: sh \"$DIR/stop-max.sh\" --full)"
