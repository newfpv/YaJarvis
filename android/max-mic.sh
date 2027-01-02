#!/system/bin/sh
# Копия микрофона для Джарвиса на Станции Макс: max-mic.sh on | off | status
#
# Ставит mic_tee поверх штатного эффекта YandexVQE и перезапускает звуковую службу. Файлы прошивки
# не меняются: папка накладывается через mount --bind и пропадает после перезагрузки.
set -eu

here=$(CDPATH= cd "$(dirname "$0")" && pwd)
lib=/vendor/lib/soundfx
work="$here/soundfx"
as_bin=/system/bin/audioserver
hal_bin=/vendor/bin/hw/android.hardware.audio@2.0-service
guard_file=/tmp/jarvisd/max-mic.guard
alice=com.yandex.io.sdk
# Штатные libyandexvqe.so, на которых проверена прослойка: сборка 5000000921.
known="f9b71b6ff3ef47a75a659ccedda0c215be821846779cf7052220e2e29c9cd2e3"

say() { echo "микрофон: $*"; }
die() { say "$*" >&2; exit 1; }

mounted() { grep -q " $lib " /proc/mounts; }

# Одним pidof: перебор /proc через tr зависал навсегда, если процесс успевал закрыться,
# и tr крутил ядро впустую (29.12.2026 так набралось пять штук за шесть часов).
proc_pid() {
    set -- $(pidof "${1##*/}" 2>/dev/null || true)
    echo "${1:-}"
}

as_pid() { proc_pid "$as_bin"; }
hal_pid() { proc_pid "$hal_bin"; }

alice_records() {
    uid=$(stat -c %u "/data/data/$alice")
    dumpsys media.audio_policy | grep -A 9 "owner uid: $uid\$" | grep -q 'active count: 1$'
}

# Слушает 5 секунд подряд. Второй перезапуск звука сразу после первого заставал запись на полпути:
# она зависала, и Алиса не слышала до перезагрузки (29.12.2026).
listens() {
    n=0
    steady=0
    while [ "$n" -lt 25 ]; do
        if alice_records; then steady=$((steady + 1)); else steady=0; fi
        [ "$steady" -lt 5 ] || return 0
        n=$((n + 1))
        sleep 1
    done
    return 1
}

# Запись зависла: закрываем приложение Алисы, система за несколько секунд сама поднимает его заново.
wait_alice() {
    listens && return 0
    say "запись Алисы зависла, перезапускаю её приложение"
    old=$(proc_pid "$alice")
    [ -n "$old" ] && kill "$old" 2>/dev/null || true
    listens
}

restart_sound() {
    old_as=$(as_pid)
    old_hal=$(hal_pid)
    [ -n "$old_as" ] && kill "$old_as" 2>/dev/null || true
    n=0
    while [ "$n" -lt 75 ]; do
        if [ "$n" -eq 20 ] && [ -n "$old_as" ] && [ "$(as_pid)" = "$old_as" ]; then
            kill -9 "$old_as" 2>/dev/null || true
        fi
        cur_as=$(as_pid)
        cur_hal=$(hal_pid)
        if [ -n "$cur_as" ] && [ "$cur_as" != "$old_as" ] &&
           [ -n "$cur_hal" ] && [ "$cur_hal" != "$old_hal" ]; then
            return 0
        fi
        n=$((n + 1))
        sleep 0.2
    done
    return 1
}

restore() {
    mounted || return 0
    while mounted; do umount "$lib" 2>/dev/null || umount -l "$lib" || break; done
    restart_sound || true
}

stop_guard() {
    if [ -f "$guard_file" ]; then
        old_pid=$(awk '{print $2}' "$guard_file" 2>/dev/null || true)
        rm -f "$guard_file"
        case "$old_pid" in
            ''|*[!0-9]*) ;;
            *) kill "$old_pid" 2>/dev/null || true ;;
        esac
    fi
}

# Папка уже наложена: поднять звук с ней, дождаться Алисы и оставить сторожа. Не вышло — вернуть как было.
start() {
    if ! restart_sound; then
        restore
        die "звуковая служба не перезапустилась, вернул как было"
    fi
    if ! wait_alice; then
        restore
        wait_alice || true
        die "Алиса не начала слушать, вернул как было"
    fi
    token="$$-$(date +%s)"
    printf "%s %s\n" "$token" "0" > "$guard_file"
    setsid /system/bin/sh "$here/max-mic.sh" guard "$token" </dev/null >>"$here/max-mic.log" 2>&1 &
    printf "%s %s\n" "$token" "$!" > "$guard_file"
}

case "${1:-}" in
on)
    [ "$(id -u)" = 0 ] || die "нужен root"
    [ "$(getprop ro.product.model)" = yandexstation_2 ] || die "это не Станция Макс"
    [ -f "$here/libyandexvqe.so" ] || die "нет libyandexvqe.so рядом со скриптом"
    if mounted; then
        if cmp -s "$here/libyandexvqe.so" "$lib/libyandexvqe.so"; then say "уже включена"; exit 0; fi
        # Новая копия на место старой: один перезапуск звука вместо двух.
        cp "$here/libyandexvqe.so" "$work/libyandexvqe.new"
        chmod 644 "$work/libyandexvqe.new"
        chcon u:object_r:vendor_file:s0 "$work/libyandexvqe.new"
        stop_guard
        mv "$work/libyandexvqe.new" "$work/libyandexvqe.so"
        start
        say "обновлена"
        exit 0
    fi
    sum=$(sha256sum "$lib/libyandexvqe.so")
    case " $known " in *" ${sum%% *} "*) ;; *) die "незнакомая прошивка, ничего не меняю" ;; esac
    alice_records || die "Алиса сейчас не слушает микрофон, включать не на чем"

    rm -rf "$work"
    mkdir -p "$work" /tmp/jarvisd
    cp "$lib"/* "$work/"
    mv "$work/libyandexvqe.so" "$work/libyandexvqe.orig.so"
    cp "$here/libyandexvqe.so" "$work/"
    chown root:root "$work" "$work"/* 2>/dev/null || true
    chmod 755 "$work"
    # /tmp/jarvisd — общий каталог: здесь jarvisd (uid приложения) биндит
    # near_mic.sock, а сторож держит max-mic.guard. Нужен o+w, иначе после
    # повторного "max-mic.sh on" near_mic.sock перестаёт забиндиваться.
    chmod 1777 /tmp/jarvisd
    chmod 644 "$work"/*
    chcon u:object_r:vendor_file:s0 "$work" "$work"/*

    if ! mount -o bind "$work" "$lib"; then
        die "папка не наложилась"
    fi
    start
    say "включена"
    ;;
off)
    [ "$(id -u)" = 0 ] || die "нужен root"
    stop_guard
    mounted || { say "и так выключена"; exit 0; }
    restore
    wait_alice || die "выключил, но Алиса не начала слушать: перезагрузите колонку"
    rm -rf "$work"
    say "выключена"
    ;;
status)
    if mounted; then echo "copy=on"; else echo "copy=off"; fi
    echo "hal=$(hal_pid)"
    if alice_records; then echo "alice=listening"; else echo "alice=idle"; fi
    ;;
guard)
    token="${2:-}"
    [ -n "$token" ] || exit 0
    # Служба дважды за минуту перезапустилась сама — снимаем прослойку.
    pid=$(hal_pid)
    first=0
    while mounted; do
        cur_tok=$(awk '{print $1}' "$guard_file" 2>/dev/null || true)
        [ "$cur_tok" = "$token" ] || exit 0
        sleep 2
        cur_tok=$(awk '{print $1}' "$guard_file" 2>/dev/null || true)
        [ "$cur_tok" = "$token" ] || exit 0
        new=$(hal_pid)
        [ -n "$new" ] && [ "$new" != "$pid" ] || continue
        mounted || exit 0
        now=$(date +%s)
        if [ "$first" -gt 0 ] && [ $((now - first)) -le 60 ]; then
            echo "$(date) звуковая служба падает, снимаю прослойку"
            rm -f "$guard_file"
            restore
            wait_alice || true
            exit 0
        fi
        first=$now
        pid=$new
    done
    ;;
*) die "max-mic.sh on | off | status" ;;
esac
