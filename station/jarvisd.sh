#!/bin/sh
# Джарвис на колонке: запуск, остановка, удаление. Всё лежит в /data/opt/jarvisd,
# системные файлы не меняются (профиль запуска Алисы подкладывается bind-mount'ом).
#   jarvisd.sh boot       — при загрузке до старта Алисы: /etc/init.d/S98jarvisd (Linux)
#                           или строка в конце /data/dropbear/start.sh (Станция 1, Android)
#   jarvisd.sh start|stop — запустить/остановить сам jarvisd
#   jarvisd.sh status
#   jarvisd.sh uninstall  — убрать всё (Linux: и перезагрузить колонку; Android: без перезагрузки)
D=/data/opt/jarvisd
RUN=/tmp/jarvisd
LAUNCH=/system/vendor/quasar/launch.json
MAIND=/system/vendor/quasar/maind
# Станция 1 (tulip) на Android: нет /tmp, /etc/init.d, aplay; mount/start-stop-daemon берём из busybox.
# /system там не пишем, launcher Алисы не перезапускаем (колонка уходит в перезагрузку), поэтому хук
# ставится bind-mount'ом обёртки поверх maind, а перезапускается только голосовой процесс (platformd).
ANDROID=0
if [ -x /system/bin/linker64 ] && [ -x /system/bin/busybox-smp ]; then
    ANDROID=1
    RUN=/dev/jarvisd
    BOOT_SCRIPT=/data/dropbear/start.sh
    # launcher возвращает голосовой процесс с нарастающей паузой, поэтому убиваем его не чаще раза в 10 минут
    VOICE_KILL_STAMP=/dev/.jarvisd-voice-kill
    VOICE_KILL_INTERVAL=600
    umask 077
    mount() { /system/bin/busybox-smp mount "$@"; }
    umount() { /system/bin/busybox-smp umount "$@"; }
    start-stop-daemon() { /system/bin/busybox-smp start-stop-daemon "$@"; }
    awk() { /system/bin/busybox-smp awk "$@"; }
    cmp() { /system/bin/busybox-smp cmp "$@"; }
fi
NO_ALICE=$D/no-alice
PID=$RUN/jarvisd.pid
LOOP=$RUN/loop.pid
VQE_PID=$RUN/vqe.pid
RAW_SOCK=$RUN/raw_mic.sock
CTL_SOCK=$RUN/vqe.ctl
EMPTY_LAUNCH=$RUN/empty-launch.json
LOG=$RUN/jarvisd.log
# Метка «голосовой процесс уже перезапускали в эту загрузку»: общая с ядром (alice.rs, watch_mic)
RESTART_MARK=$RUN/alice-mic-restarted
INIT=/etc/init.d/S98jarvisd

mounted() { grep -q " $1 " /proc/mounts; }
running() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

# Процесс $1 (/proc/PID) — голосовой процесс Алисы: maind --platformd (Станция 1, 2) или --cucumber (Миди).
is_voice_proc() {
    tr '\0' '\n' <"$1/cmdline" 2>/dev/null | awk -F/ '
        NR == 1 { maind = ($NF == "maind"); next }
        maind && /^--(platformd|cucumber)$/ { found = 1 }
        END { exit !found }
    '
}

# Хук микрофона в процессе $1: loaded, deleted (библиотеку заменили после загрузки) или missing.
hook_state() {
    if grep -q 'vqe_tap\.so (deleted)' "$1/maps" 2>/dev/null; then
        echo deleted
    elif grep -q 'vqe_tap\.so' "$1/maps" 2>/dev/null; then
        echo loaded
    else
        echo missing
    fi
}

no_alice_on() {
    [ "$ANDROID" = 1 ] && return 0
    echo 1 > /proc/sys/vm/overcommit_memory 2>/dev/null || true
    [ -x /system/vendor/quasar/activate_adb.sh ] && /system/vendor/quasar/activate_adb.sh check || true
    if [ -f "$LAUNCH" ] && ! mounted "$LAUNCH"; then
        printf '{}\n' > "$EMPTY_LAUNCH"
        mount --bind "$EMPTY_LAUNCH" "$LAUNCH"
    fi
    if ! running "$VQE_PID" && [ -x "$D/jarvis-vqe" ]; then
        LD_LIBRARY_PATH="/system/vendor/quasar/libs${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        start-stop-daemon -S -b -m -p "$VQE_PID" -x "$D/jarvis-vqe" -- \
            --mic-sock "$RUN/mic.sock" --raw-sock "$RAW_SOCK" --ctl-sock "$CTL_SOCK" \
            >>"$LOG" 2>&1
    fi
}

android_hook_on() {
    [ -f "$D/no-mic" ] && return 0
    [ -f "$D/vqe_tap.so" ] || return 0
    mkdir -p "$D/real"
    # Настоящий maind копируем файлом ДО подмены: иначе обёртка запустила бы сама себя. Второй bind-mount
    # не подходит: новое монтирование поверх maind распространяется на «пир» и зацикливает запуск.
    if ! mounted "$MAIND"; then
        if [ ! -x "$D/real/maind" ] || ! cmp -s "$MAIND" "$D/real/maind"; then
            cp "$MAIND" "$D/real/maind.new" && chmod 755 "$D/real/maind.new" && mv -f "$D/real/maind.new" "$D/real/maind" || return 0
        fi
    fi
    [ -x "$D/real/maind" ] || return 0
    # Хук нужен только голосовому процессу. Если библиотеки нет, обёртка просто запускает настоящий maind.
    cat > "$RUN/maind-wrapper.new" <<EOF
#!/system/bin/sh
export LD_LIBRARY_PATH=/system/vendor/quasar/libs
for arg in "\$@"; do
    case "\$arg" in
    --platformd | --cucumber)
        if [ -f $D/vqe_tap.so ]; then
            export LD_PRELOAD=$D/vqe_tap.so
            export JARVIS_MIC_SOCKET=$RUN/mic.sock
        fi
        ;;
    esac
done
exec $D/real/maind "\$@"
EOF
    chmod 755 "$RUN/maind-wrapper.new"
    # Смонтированный файл заменяем на месте только если обёртка изменилась
    if [ ! -f "$RUN/maind-wrapper" ] || ! cmp -s "$RUN/maind-wrapper" "$RUN/maind-wrapper.new"; then
        cat "$RUN/maind-wrapper.new" > "$RUN/maind-wrapper" && chmod 755 "$RUN/maind-wrapper"
    fi
    rm -f "$RUN/maind-wrapper.new"
    mounted "$MAIND" || mount --bind "$RUN/maind-wrapper" "$MAIND" || return 0
    # Алиса могла стартовать раньше нас или держит прежнюю версию библиотеки
    restart_voice install
}

# Перезапускает только голосовой процесс Алисы, launcher вернёт его сам.
#   install: если в нём нет свежего хука (не больше раза за загрузку); remove: если хук в нём есть.
# В любом случае не чаще раза в 10 минут: launcher возвращает процесс с нарастающей паузой.
restart_voice() {
    for p in /proc/[0-9]*; do
        [ -r "$p/cmdline" ] && is_voice_proc "$p" || continue
        case "$1:$(hook_state "$p")" in
        install:loaded | remove:missing) continue ;;
        esac
        if [ "$1" = install ] && [ -e "$RESTART_MARK" ]; then
            echo "$(date) голосовой процесс не перезапущен: в эту загрузку это уже было" >>"$LOG"
            return 0
        fi
        now=$(date +%s)
        last=$(cat "$VOICE_KILL_STAMP" 2>/dev/null)
        case "$last" in '' | *[!0-9]*) last=0 ;; esac
        if [ $((now - last)) -lt "$VOICE_KILL_INTERVAL" ]; then
            echo "$(date) голосовой процесс не перезапущен: прошло меньше 10 минут" >>"$LOG"
            return 0
        fi
        echo "$now" >"$VOICE_KILL_STAMP"
        : >"$RESTART_MARK"
        kill -9 "${p#/proc/}" 2>/dev/null
    done
}

android_hook_off() {
    while mounted "$MAIND"; do umount "$MAIND" || return 1; done
}

# Убирает нашу строку из скрипта запуска, остальное в нём не трогаем.
android_boot_script_off() {
    grep -q 'jarvisd.sh boot' "$BOOT_SCRIPT" 2>/dev/null || return 0
    grep -v 'jarvisd.sh boot' "$BOOT_SCRIPT" >"$RUN/boot-script.new" && sh -n "$RUN/boot-script.new" &&
        cat "$RUN/boot-script.new" >"$BOOT_SCRIPT"
    rm -f "$RUN/boot-script.new"
}

mic_on() {
    if [ "$ANDROID" = 1 ]; then
        android_hook_on
        return 0
    fi
    # В автономном режиме (no-alice) микрофон ведёт jarvis-vqe без Алисы.
    # Без jarvis-vqe Алису не выключаем: иначе колонка остаётся совсем без микрофона.
    if [ -f "$NO_ALICE" ]; then
        if [ -x "$D/jarvis-vqe" ]; then
            no_alice_on
            return 0
        fi
        echo "no-alice: нет jarvis-vqe, оставляю микрофон через Алису" >>"$LOG"
    fi
    # профиль запуска Алисы с нашим vqe_tap.so; если не получилось — Джарвис работает без микрофона
    [ -f "$D/no-mic" ] && return 0
    mounted "$LAUNCH" && return 0
    core="$D/jarvisd"
    [ -x "$core" ] || core="$D/jarvisd.next-rust"
    if "$core" patch-launch "$LAUNCH" "$RUN/launch.json" "$D/vqe_tap.so" "$RUN/mic.sock" 2>>"$LOG"; then
        mount --bind "$RUN/launch.json" "$LAUNCH"
    fi
}

# Старые установки (до 0.10.16) обновляются из панели без jarvis-supervisor: ядро кладёт
# новую версию в $RUN/jarvisd.next и выходит, а цикл ниже подменяет файл. Этот скрипт
# приходит на такие колонки обновлением, поэтому без supervisor он обязан работать по-старому,
# иначе после перезагрузки Джарвис не запускается (issue #101).
apply_update() {
    [ -f "$RUN/jarvisd.next" ] || return 0
    echo "$(date) обновление: ставлю новую версию" >>"$LOG"
    rm -f "$D/jarvisd"
    if cp "$RUN/jarvisd.next" "$D/jarvisd" && chmod 755 "$D/jarvisd"; then
        rm -f "$RUN/jarvisd.next"
    else
        echo "$(date) обновление: не удалось скопировать — пробую ещё раз" >>"$LOG"
        sleep 2
        rm -f "$D/jarvisd"
        cp "$RUN/jarvisd.next" "$D/jarvisd" && chmod 755 "$D/jarvisd" && rm -f "$RUN/jarvisd.next"
    fi
    sync
}

legacy_loop() {
    while [ ! -f "$D/disabled" ]; do
        [ -f "$LOG" ] && [ "$(wc -c < "$LOG")" -gt 1048576 ] && mv -f "$LOG" "$LOG.1"
        apply_update
        "$D/jarvisd" -data "$D" -mic "$RUN/mic.sock" >>"$LOG" 2>&1 &
        echo $! > "$PID"
        wait $!
        sleep 3
    done
}

loop() {
    if [ -x "$D/jarvis-supervisor" ]; then
        exec "$D/jarvis-supervisor" "$D" "$RUN" >>"$RUN/supervisor.log" 2>&1
    fi
    echo "$(date) запуск без jarvis-supervisor (старая установка)" >>"$LOG"
    legacy_loop
}

start() {
    mkdir -p "$RUN"
    [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && ! pidof maind >/dev/null 2>&1 && no_alice_on
    running "$LOOP" && return 0
    [ -x "$D/jarvis-supervisor" ] || [ -x "$D/jarvisd" ] || return 1
    # отдельный сеанс: не умирает вместе с adb/ssh, из которых запущен
    start-stop-daemon -S -b -m -p "$LOOP" -x /bin/sh -- "$D/jarvisd.sh" loop
}

stop() {
    pids=""
    for f in "$LOOP" "$PID" "$VQE_PID"; do
        if [ -f "$f" ]; then
            p=$(cat "$f" 2>/dev/null)
            if [ -n "$p" ] && kill -0 "$p" 2>/dev/null; then
                kill "$p" 2>/dev/null
                pids="$pids $p"
            fi
        fi
    done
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
            [ "$alive" -eq 0 ] && break
            sleep 1
            i=$((i + 1))
        done
        killed=0
        for p in $pids; do
            if kill -0 "$p" 2>/dev/null; then
                kill -9 "$p" 2>/dev/null
                killed=1
            fi
        done
        [ "$killed" -eq 1 ] && sleep 1
    fi
    rm -f "$LOOP" "$PID" "$VQE_PID" "$RUN/port" "$RUN/rust.ready"
}

mic_state() {
    if [ "$ANDROID" = 1 ]; then
        mounted "$MAIND" || { echo "хук не настроен"; return; }
        for p in /proc/[0-9]*; do
            [ -r "$p/cmdline" ] && is_voice_proc "$p" || continue
            case "$(hook_state "$p")" in
            loaded) [ -s "$RUN/mic.sock.seen" ] && echo "подключён" || echo "хук загружен, но звук не поступает" ;;
            deleted) echo "устарел (голосовой процесс скоро перезапустится)" ;;
            *) echo "не загружен (голосовой процесс скоро перезапустится)" ;;
            esac
            return
        done
        echo "голосовой процесс не найден"
        return
    fi
    if [ -f "$NO_ALICE" ]; then
        if running "$VQE_PID"; then
            if [ -s "$RUN/mic.sock.seen" ]; then
                echo "подключён (jarvis-vqe)"
            else
                echo "jarvis-vqe запущен, звук не поступает"
            fi
        else
            echo "остановлен (jarvis-vqe)"
        fi
        return
    fi
    mounted "$LAUNCH" || { echo "хук не настроен"; return; }
    state="не загружен (нужна перезагрузка)"
    for p in /proc/[0-9]*; do
        [ -r "$p/cmdline" ] && is_voice_proc "$p" || continue
        case "$(hook_state "$p")" in
        deleted)
            echo "устарел (нужна перезагрузка)"
            return
            ;;
        loaded)
            if [ -s "$RUN/mic.sock.seen" ]; then
                state="подключён"
            else
                state="хук загружен, но звук не поступает"
            fi
            ;;
        esac
    done
    echo "$state"
}

case "$1" in
boot)
    [ -f "$D/disabled" ] && exit 0
    mkdir -p "$RUN"
    mic_on
    start
    ;;
start) start ;;
loop) loop ;;
stop)
    stop
    # /tmp живёт в памяти: при перезагрузке (rcK зовёт S98jarvisd stop) журнал иначе пропадает.
    [ -s "$LOG" ] && tail -c 524288 "$LOG" > "$D/jarvisd.prev.log" 2>/dev/null && sync
    ;;
restart) stop; start ;;
no-alice)
    case "$2" in
    on)
        touch "$NO_ALICE"
        echo "no-alice: on"
        ;;
    off)
        rm -f "$NO_ALICE"
        echo "no-alice: off"
        ;;
    status|"")
        [ -f "$NO_ALICE" ] && echo "on" || echo "off"
        ;;
    *)
        echo "usage: $0 no-alice on|off|status"
        exit 2
        ;;
    esac
    ;;
status)
    echo "jarvisd: $(running "$PID" && echo работает || echo остановлен) ($("$D/jarvisd" version 2>/dev/null))"
    [ -s "$RUN/port" ] && echo "панель: порт $(cat "$RUN/port" 2>/dev/null)"
    echo "no-alice: $([ -f "$NO_ALICE" ] && echo вкл || echo выкл) (jarvis-vqe: $(running "$VQE_PID" && echo работает || echo остановлен))"
    echo "микрофон: $(mic_state)"
    echo "автозапуск: $([ -f "$D/disabled" ] && echo выключен || echo включён)"
    ;;
uninstall)
    if [ "$ANDROID" = 1 ]; then
        # Без снятого хука файлы не удаляем: поверх maind осталась бы обёртка без настоящего maind
        mkdir -p "$RUN"
        android_hook_off || { echo "не удалось снять хук с $MAIND, удаление прервано" >&2; exit 1; }
        stop
        touch "$D/disabled"
        android_boot_script_off
        restart_voice remove
        rm -rf "$D" "$RUN"
        sync
        exit 0
    fi
    stop
    touch "$D/disabled"
    while mounted "$LAUNCH"; do umount "$LAUNCH" || break; done
    mount -o remount,rw / 2>/dev/null
    rm -f "$INIT" /etc/init.d/S96jarvisd
    mount -o remount,ro / 2>/dev/null
    rm -rf "$D" "$RUN"
    sync
    reboot
    ;;
*) echo "usage: $0 boot|start|stop|restart|no-alice|status|uninstall"; exit 2 ;;
esac
