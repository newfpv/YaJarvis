#!/bin/sh
# Джарвис на колонке: запуск, остановка, удаление. Всё лежит в /data/opt/jarvisd,
# системные файлы не меняются (профиль запуска Алисы подкладывается bind-mount'ом).
#   jarvisd.sh boot       — из /etc/init.d/S98jarvisd при загрузке (до старта Алисы)
#   jarvisd.sh start|stop — запустить/остановить сам jarvisd
#   jarvisd.sh status
#   jarvisd.sh uninstall  — убрать всё и перезагрузить колонку
D=/data/opt/jarvisd
RUN=/tmp/jarvisd
LAUNCH=/system/vendor/quasar/launch.json
NO_ALICE=$D/no-alice
PID=$RUN/jarvisd.pid
LOOP=$RUN/loop.pid
VQE_PID=$RUN/vqe.pid
RAW_SOCK=$RUN/raw_mic.sock
CTL_SOCK=$RUN/vqe.ctl
EMPTY_LAUNCH=$RUN/empty-launch.json
LOG=$RUN/jarvisd.log
PREV_LOG=$D/jarvisd.prev.log
SUPERVISOR_LOG=$RUN/supervisor.log
BOOT_LOG=$D/boot.log
INIT=/etc/init.d/S98jarvisd
CLOCK_DAT=/data/quasar/data/clock_display_settings.dat
CLOCK_BAK=$D/clock_display_settings.dat.bak

mounted() { grep -q " $1 " /proc/mounts; }

# Строка о запуске на /data: /tmp пропадает при перезагрузке, а по ней видно, сработал ли
# автозапуск (#369). Файл не растёт больше 8 КБ.
boot_note() {
    printf '%s uptime=%s %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$(cut -d' ' -f1 /proc/uptime 2>/dev/null)" "$*" \
        2>/dev/null >>"$BOOT_LOG" || return 0
    [ "$(wc -c <"$BOOT_LOG")" -gt 8192 ] || return 0
    tail -c 6144 "$BOOT_LOG" | sed 1d >"$BOOT_LOG.tmp" 2>/dev/null
    # Хранилище заполнено: лучше длинный журнал, чем пустой.
    if [ -s "$BOOT_LOG.tmp" ]; then mv -f "$BOOT_LOG.tmp" "$BOOT_LOG"; else rm -f "$BOOT_LOG.tmp"; fi
}
running() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

private_log() (
    umask 077
    : >>"$1" 2>/dev/null || true
    chmod 600 "$1" 2>/dev/null || true
)

prepare_runtime_logs() {
    mkdir -p "$RUN" || return 1
    private_log "$LOG"
    for existing_log in "$LOG.1" "$SUPERVISOR_LOG" "$PREV_LOG"; do
        if [ -e "$existing_log" ]; then
            chmod 600 "$existing_log" 2>/dev/null || true
        fi
    done
}

no_alice_on() {
    echo 1 > /proc/sys/vm/overcommit_memory 2>/dev/null || true
    [ -x /system/vendor/quasar/activate_adb.sh ] && /system/vendor/quasar/activate_adb.sh check || true
    if [ -f "$LAUNCH" ] && ! mounted "$LAUNCH"; then
        printf '{}\n' > "$EMPTY_LAUNCH"
        mount --bind "$EMPTY_LAUNCH" "$LAUNCH"
    fi
    start_vqe
}

start_vqe() (
    [ -x "$D/jarvis-vqe" ] || return 1
    running "$VQE_PID" && return 0
    adopt_vqe && return 0
    rm -f "$VQE_PID" "$CTL_SOCK" "$RUN/mic.sock.seen"
    # VQE может открыть файл заново одновременно с ротацией в супервизоре.
    umask 077
    LD_LIBRARY_PATH="/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib:/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    start-stop-daemon -S -b -m -p "$VQE_PID" -x "$D/jarvis-vqe" -- \
        --mic-sock "$RUN/mic.sock" --raw-sock "$RAW_SOCK" --ctl-sock "$CTL_SOCK" --log "$LOG" "$@" \
        >>"$LOG" 2>&1
)

# Не посылаем сигнал по одному только pid-файлу: PID мог достаться другой программе.
vqe_owned() {
    case "$1" in ''|*[!0-9]*|0|1) return 1 ;; esac
    vqe_exe=$(readlink "/proc/$1/exe" 2>/dev/null) || return 1
    [ "$vqe_exe" = "$vqe_path" ] || [ "$vqe_exe" = "$vqe_path (deleted)" ]
}

# jarvis-vqe жив, а pid-файла нет: записываем его pid. Иначе запустилась бы вторая копия, а живую
# было бы не остановить, и её сокет пропал бы (#308).
adopt_vqe() {
    vqe_path=$(readlink -f "$D/jarvis-vqe") || return 1
    for vqe_pid in $(pidof jarvis-vqe 2>/dev/null); do
        if vqe_owned "$vqe_pid"; then
            echo "$vqe_pid" >"$VQE_PID"
            return 0
        fi
    done
    return 1
}

vqe_allowed() {
    [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && [ ! -f "$D/disabled" ] &&
        [ ! -f "$D/no-mic" ] && ! pidof maind >/dev/null 2>&1
}

ensure_vqe() {
    vqe_allowed || return 0
    vqe_path=$(readlink -f "$D/jarvis-vqe") || return 1
    vqe_pid=$(cat "$VQE_PID" 2>/dev/null)
    vqe_owned "$vqe_pid" || adopt_vqe
    if vqe_owned "$vqe_pid"; then
        case "$1" in
            refresh) [ "$vqe_exe" != "$vqe_path" ] || return 0 ;;
            restart|raw) ;;
            *) return 0 ;;
        esac
        echo "$(date) jarvis-vqe: перезапуск ($1)" >>"$LOG"
        kill "$vqe_pid" 2>/dev/null
        i=0
        while vqe_owned "$vqe_pid" && [ "$i" -lt 10 ]; do sleep 0.2; i=$((i + 1)); done
        if vqe_owned "$vqe_pid"; then
            kill -9 "$vqe_pid" 2>/dev/null
            sleep 0.2
            vqe_owned "$vqe_pid" && return 1
        fi
    fi
    vqe_allowed || return 0
    # Не дублируем захват, если служба успела запуститься во время переключения.
    pidof jarvis-vqe >/dev/null 2>&1 && return 0
    rm -f "$VQE_PID"
    if [ "$1" = raw ]; then start_vqe --raw-only; else start_vqe; fi
}

# Остановить quasar. quasar_launcher / quasar_launcher2 держат профиль запуска открытым:
# пока они живы, подменённый профиль не снять (umount: Device or resource busy).
stop_quasar() {
    killall quasar_launcher2 quasar_launcher 2>/dev/null
    killall mediad maind 2>/dev/null
    i=0
    while pidof maind >/dev/null 2>&1 && [ "$i" -lt 20 ]; do sleep 0.5; i=$((i + 1)); done
    killall -9 maind mediad 2>/dev/null
    i=0
    while (pidof quasar_launcher2 >/dev/null 2>&1 || pidof quasar_launcher >/dev/null 2>&1) && [ "$i" -lt 10 ]; do
        sleep 0.5
        i=$((i + 1))
    done
    killall -9 quasar_launcher2 quasar_launcher 2>/dev/null
    sleep 1
}

start_quasar() {
    start-stop-daemon -S -b -x /system/vendor/quasar/run.sh
}

# Снять все подмены профиля запуска; quasar к этому моменту должен быть остановлен.
unmount_launch() {
    i=0
    while mounted "$LAUNCH" && [ "$i" -lt 5 ]; do
        umount "$LAUNCH" 2>>"$LOG" || { sleep 1; i=$((i + 1)); }
    done
    ! mounted "$LAUNCH"
}

empty_launch() {
    unmount_launch
    printf '{}\n' > "$EMPTY_LAUNCH"
    mount --bind "$EMPTY_LAUNCH" "$LAUNCH"
}

# Применить флаг no-alice сразу, без перезагрузки колонки: перезапускаем Алису и Джарвиса.
apply_mode() {
    sleep 1 # ответ панели успевает уйти до остановки ядра
    stop
    if [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ]; then
        echo "$(date) no-alice: выключаю Алису без перезагрузки" >>"$LOG"
        stop_quasar
        empty_launch
        [ -x /system/vendor/quasar/run.sh ] && start_quasar
    else
        echo "$(date) no-alice: возвращаю Алису без перезагрузки" >>"$LOG"
        stop_quasar
        unmount_launch || echo "$(date) no-alice: не снялся пустой профиль Алисы" >>"$LOG"
        mic_on
        [ -x /system/vendor/quasar/run.sh ] && start_quasar
    fi
    start
}

# Отдать дисплей часов Джарвису до запуска Алисы на Миди, сохранив бэкап настроек.
midi_clock_handover() {
    [ -f /sys/class/leds/cucumber:sync:clock-0/brightness ] || return 0
    [ -f "$CLOCK_DAT" ] || return 0
    pidof maind >/dev/null 2>&1 && return 0
    grep -qE '"(isClockOn|clockEnabled)"[[:space:]]*:[[:space:]]*true' "$CLOCK_DAT" 2>/dev/null || return 0
    [ -f "$CLOCK_BAK" ] || cp "$CLOCK_DAT" "$CLOCK_BAK" 2>/dev/null
    printf '{"brightness":0.6,"clockEnabled":false,"isClockOn":false,"showClockDuringDnd":false}\n' > "$CLOCK_DAT.tmp" &&
        mv "$CLOCK_DAT.tmp" "$CLOCK_DAT"
}

mic_on() {
    # В автономном режиме (no-alice) микрофон ведёт jarvis-vqe без Алисы.
    # Без jarvis-vqe Алису не выключаем: иначе колонка остаётся совсем без микрофона.
    if [ -f "$NO_ALICE" ]; then
        if [ -x "$D/jarvis-vqe" ]; then
            no_alice_on
            return 0
        fi
        echo "no-alice: нет jarvis-vqe, оставляю микрофон через Алису" >>"$LOG"
    fi
    midi_clock_handover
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
        private_log "$LOG"
        apply_update
        "$D/jarvisd" -data "$D" -mic "$RUN/mic.sock" >>"$LOG" 2>&1 &
        echo $! > "$PID"
        wait $!
        sleep 3
    done
}

loop() {
    if [ -x "$D/jarvis-supervisor" ]; then
        private_log "$SUPERVISOR_LOG"
        exec "$D/jarvis-supervisor" "$D" "$RUN" >>"$SUPERVISOR_LOG" 2>&1
    fi
    echo "$(date) запуск без jarvis-supervisor (старая установка)" >>"$LOG"
    legacy_loop
}

start() {
    prepare_runtime_logs || return 1
    [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && ! pidof maind >/dev/null 2>&1 && no_alice_on
    running "$LOOP" && return 0
    [ -x "$D/jarvis-supervisor" ] || [ -x "$D/jarvisd" ] || { boot_note "start: нет jarvisd"; return 1; }
    # отдельный сеанс: не умирает вместе с adb/ssh, из которых запущен
    start-stop-daemon -S -b -m -p "$LOOP" -x /bin/sh -- "$D/jarvisd.sh" loop
    rc=$?
    boot_note "start: код $rc"
    return "$rc"
}

root_read_only() { grep -q '^[^ ]* / [^ ]* ro[, ]' /proc/mounts; }

restore_root_ro() {
    for attempt in 1 2 3; do
        if root_read_only || mount -o remount,ro /; then
            rmdir "$D/.uninstall-restore-ro"
            return $?
        fi
        [ "$attempt" = 3 ] || sleep 1
    done
    return 1
}

# Не удаляем программу, пока не снят автозапуск и не восстановлен режим /.
remove_autostart() {
    # После сбоя повтор должен вернуть ro, даже если оба файла уже удалены.
    if [ -d "$D/.uninstall-restore-ro" ]; then
        restore_root_ro || return 1
    fi
    rm -f "$@" 2>/dev/null && return 0
    root_read_only || return 1
    mkdir "$D/.uninstall-restore-ro" || return 1
    rc=0
    if mount -o remount,rw /; then
        rm -f "$@" || rc=1
    else
        rc=1
    fi
    restore_root_ro || return 1
    return "$rc"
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
        [ -r "$p/cmdline" ] || continue
        if tr '\0' '\n' <"$p/cmdline" 2>/dev/null | awk -F/ '
            NR == 1 { maind = ($NF == "maind"); next }
            maind && /^--(platformd|cucumber|yandexmicro)$/ { found = 1 }
            END { exit !found }
        '; then
            if grep -q 'vqe_tap\.so (deleted)' "$p/maps" 2>/dev/null; then
                echo "устарел (нужна перезагрузка)"
                return
            fi
            if grep -q 'vqe_tap\.so' "$p/maps" 2>/dev/null; then
                if [ -s "$RUN/mic.sock.seen" ]; then
                    state="подключён"
                else
                    state="хук загружен, но звук не поступает"
                fi
            fi
        fi
    done
    echo "$state"
}

case "$1" in
boot)
    if [ -f "$D/disabled" ]; then
        boot_note "boot: автозапуск выключен"
        exit 0
    fi
    prepare_runtime_logs || exit 1
    boot_note "boot: init=$(tr '\0' ' ' 2>/dev/null <"/proc/$PPID/cmdline")" \
        "maind=$(pidof maind >/dev/null 2>&1 && echo да || echo нет)" \
        "no-alice=$([ -f "$NO_ALICE" ] && echo да || echo нет)"
    # Автозапуск Джарвиса оказался позже Алисы: выключаем её сейчас, иначе флаг не действует.
    if [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && pidof maind >/dev/null 2>&1; then
        echo "$(date) no-alice: Алиса запустилась раньше Джарвиса — перезапускаю её без профиля" >>"$LOG"
        stop_quasar
        empty_launch
        start_quasar
    fi
    mic_on
    start
    ;;
start) start ;;
loop) prepare_runtime_logs && loop ;;
stop)
    stop
    # /tmp живёт в памяти: при перезагрузке (rcK зовёт S98jarvisd stop) журнал иначе пропадает.
    [ -s "$LOG" ] && private_log "$PREV_LOG" && tail -c 524288 "$LOG" > "$PREV_LOG" 2>/dev/null && sync
    ;;
restart) stop; start ;;
reboot)
    # Штатная перезагрузка иногда зависает на остановке служб: колонка остаётся включённой
    # без Джарвиса. Через 30 с перезагружаем принудительно.
    sync
    reboot &
    sleep 30
    sync
    reboot -f
    ;;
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
    apply)
        prepare_runtime_logs || exit 1
        apply_mode
        ;;
    *)
        echo "usage: $0 no-alice on|off|status|apply"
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
ensure-vqe)
    prepare_runtime_logs || exit 1
    ensure_vqe "$2"
    ;;
uninstall)
    remove_autostart "$INIT" /etc/init.d/S96jarvisd || exit 1
    stop
    [ -f "$CLOCK_BAK" ] && mv "$CLOCK_BAK" "$CLOCK_DAT" 2>/dev/null
    touch "$D/disabled"
    while mounted "$LAUNCH"; do umount "$LAUNCH" || break; done
    if [ -x "$D/jarvisd" ] && "$D/jarvisd" core-info 2>/dev/null | grep -q '"dns_filter":true'; then
        "$D/jarvisd" dns-restore-hook "$D" || true
    fi
    rm -rf "$D" "$RUN"
    sync
    reboot
    ;;
*) echo "usage: $0 boot|start|stop|restart|reboot|no-alice|status|uninstall"; exit 2 ;;
esac
