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
NO_ALICE_TRY=$D/no-alice.trying
NO_ALICE_FAILED=$D/no-alice.failed
QUIET_ACTIVE=$RUN/no-alice.active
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
CLOCK_DAT=/data/quasar/data/clock_display_settings.dat
CLOCK_BAK=$D/clock_display_settings.dat.bak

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

# Тихий Android-режим: vqe_tap.so даёт микрофон, alice_mute.so глушит активацию
# штатной Алисы. Флаги no-alice(.trying) включают оба модуля в обёртке maind.
mute_state() {
    if grep -q 'alice_mute\.so (deleted)' "$1/maps" 2>/dev/null; then
        echo deleted
    elif grep -q 'alice_mute\.so' "$1/maps" 2>/dev/null; then
        echo loaded
    else
        echo missing
    fi
}

quiet_phase() {
    [ -f "$NO_ALICE" ] || [ -f "$NO_ALICE_TRY" ]
}

voice_hook_ready() {
    [ "$(hook_state "$1")" = loaded ] || return 1
    if quiet_phase; then
        [ "$(mute_state "$1")" = loaded ] || return 1
    fi
    return 0
}

quiet_fail() {
    rm -f "$NO_ALICE_TRY" "$NO_ALICE" "$QUIET_ACTIVE"
    {
        date
        echo "$1"
    } > "$NO_ALICE_FAILED.tmp" 2>/dev/null && mv -f "$NO_ALICE_FAILED.tmp" "$NO_ALICE_FAILED"
    echo "$(date) no-alice: $1" >>"$LOG"
    sync
}

# Вызывается в boot до mic_on/start. Флаг no-alice становится одноразовой попыткой:
# если загрузка прервётся или watchdog не подтвердит режим, следующая загрузка обычная.
android_quiet_begin() {
    [ "$ANDROID" = 1 ] || return 0
    rm -f "$QUIET_ACTIVE"
    if [ -f "$NO_ALICE_TRY" ]; then
        quiet_fail "прошлая загрузка прервалась до подтверждения режима"
    fi
    [ -f "$NO_ALICE" ] || return 0
    if [ -f "$D/disabled" ] || [ ! -f "$D/alice_mute.so" ] || [ ! -f "$D/vqe_tap.so" ]; then
        quiet_fail "нет alice_mute.so или vqe_tap.so"
        return 0
    fi
    if mv -f "$NO_ALICE" "$NO_ALICE_TRY"; then
        touch "$QUIET_ACTIVE"
        echo "$(date) no-alice: пробую тихий режим (подтверждение watchdog'ом)" >>"$LOG"
    else
        quiet_fail "не удалось зарезервировать попытку"
    fi
}

voice_quiet_loaded() {
    for p in /proc/[0-9]*; do
        [ -r "$p/cmdline" ] && is_voice_proc "$p" || continue
        [ "$(hook_state "$p")" = loaded ] || return 1
        [ "$(mute_state "$p")" = loaded ] || return 1
        return 0
    done
    return 1
}

android_quiet_healthy() {
    running "$PID" || pidof jarvisd >/dev/null 2>&1 || return 1
    [ -s "$RUN/mic.sock.seen" ] || return 1
    port=$(cat "$RUN/port" 2>/dev/null)
    case "$port" in '' | *[!0-9]*) return 1 ;; esac
    /system/bin/busybox-smp wget -q -T 3 -O - "http://127.0.0.1:$port/healthz" 2>/dev/null |
        grep -q '"ready":true' || return 1
    /system/bin/busybox-smp ip addr show wlan0 2>/dev/null | grep -q 'inet ' || return 1
    voice_quiet_loaded || return 1
    return 0
}

# Ждёт готовности до ~2 минут. Успех — возвращает постоянный флаг no-alice;
# провал — снимает попытку и перезагружает колонку в обычный совместный режим.
android_quiet_watch() {
    i=0
    while [ "$i" -lt 24 ]; do
        [ -f "$NO_ALICE_TRY" ] || return 0
        sleep 5
        if android_quiet_healthy; then
            [ -f "$NO_ALICE_TRY" ] || return 0
            touch "$QUIET_ACTIVE"
            mv -f "$NO_ALICE_TRY" "$NO_ALICE"
            echo "$(date) no-alice: тихий режим подтверждён" >>"$LOG"
            sync
            return 0
        fi
        i=$((i + 1))
    done
    [ -f "$NO_ALICE_TRY" ] || return 0
    quiet_fail "проверка после загрузки не пройдена (Jarvis, микрофон, сеть или хук)"
    sleep 2
    /system/bin/busybox-smp reboot -f 2>/dev/null ||
        /system/bin/reboot 2>/dev/null ||
        reboot -f 2>/dev/null
}

no_alice_on() {
    [ "$ANDROID" = 1 ] && return 0
    echo 1 > /proc/sys/vm/overcommit_memory 2>/dev/null || true
    [ -x /system/vendor/quasar/activate_adb.sh ] && /system/vendor/quasar/activate_adb.sh check || true
    if [ -f "$LAUNCH" ] && ! mounted "$LAUNCH"; then
        printf '{}\n' > "$EMPTY_LAUNCH"
        mount --bind "$EMPTY_LAUNCH" "$LAUNCH"
    fi
    start_vqe
}

start_vqe() {
    [ -x "$D/jarvis-vqe" ] || return 1
    running "$VQE_PID" && return 0
    rm -f "$VQE_PID" "$CTL_SOCK" "$RUN/mic.sock.seen"
    LD_LIBRARY_PATH="/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib:/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    start-stop-daemon -S -b -m -p "$VQE_PID" -x "$D/jarvis-vqe" -- \
        --mic-sock "$RUN/mic.sock" --raw-sock "$RAW_SOCK" --ctl-sock "$CTL_SOCK" --log "$LOG" "$@" \
        >>"$LOG" 2>&1
}

# Не посылаем сигнал по одному только pid-файлу: PID мог достаться другой программе.
vqe_owned() {
    case "$1" in ''|*[!0-9]*|0|1) return 1 ;; esac
    vqe_exe=$(readlink "/proc/$1/exe" 2>/dev/null) || return 1
    [ "$vqe_exe" = "$vqe_path" ] || [ "$vqe_exe" = "$vqe_path (deleted)" ]
}

vqe_allowed() {
    [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && [ ! -f "$D/disabled" ] &&
        [ ! -f "$D/no-mic" ] && ! pidof maind >/dev/null 2>&1
}

ensure_vqe() {
    vqe_allowed || return 0
    vqe_path=$(readlink -f "$D/jarvis-vqe") || return 1
    vqe_pid=$(cat "$VQE_PID" 2>/dev/null)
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
    if [ "$ANDROID" = 1 ]; then
        echo "$(date) no-alice: apply_mode на Android запрещён — только перезагрузка" >>"$LOG"
        echo "no-alice: на Android режим применяется только перезагрузкой" >&2
        return 1
    fi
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
            if [ -f $D/alice_mute.so ] && { [ -f $D/no-alice ] || [ -f $D/no-alice.trying ]; }; then
                export LD_PRELOAD=\$LD_PRELOAD:$D/alice_mute.so
                export JARVIS_ALICE_QUIET=1
                export JARVIS_QUIET_LOG=$RUN/alice-mute.log
            fi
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
        if [ "$1" = install ]; then
            voice_hook_ready "$p" && continue
        elif [ "$(hook_state "$p")" = missing ] && [ "$(mute_state "$p")" = missing ]; then
            continue
        fi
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
    [ "$ANDROID" = 1 ] && android_quiet_begin
    # Linux: автозапуск Джарвиса оказался позже Алисы — выключаем её сейчас, иначе флаг не действует.
    if [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && pidof maind >/dev/null 2>&1; then
        echo "$(date) no-alice: Алиса запустилась раньше Джарвиса — перезапускаю её без профиля" >>"$LOG"
        stop_quasar
        empty_launch
        start_quasar
    fi
    mic_on
    start
    # Watchdog живёт отдельно от jarvisd: проверяет микрофон, хук, сеть и healthz.
    if [ "$ANDROID" = 1 ] && [ -f "$NO_ALICE_TRY" ]; then
        # -p обязателен: без pid-файла busybox start-stop-daemon считает занятым любой /bin/sh.
        rm -f "$RUN/quiet-watch.pid"
        start-stop-daemon -S -b -m -p "$RUN/quiet-watch.pid" -x /bin/sh -- "$D/jarvisd.sh" watch-quiet
    fi
    ;;
watch-quiet) android_quiet_watch ;;
start) start ;;
loop) loop ;;
stop)
    stop
    # /tmp живёт в памяти: при перезагрузке (rcK зовёт S98jarvisd stop) журнал иначе пропадает.
    [ -s "$LOG" ] && tail -c 524288 "$LOG" > "$D/jarvisd.prev.log" 2>/dev/null && sync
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
        rm -f "$NO_ALICE_FAILED"
        touch "$NO_ALICE"
        echo "no-alice: on"
        ;;
    off)
        rm -f "$NO_ALICE" "$NO_ALICE_TRY" "$NO_ALICE_FAILED"
        echo "no-alice: off"
        ;;
    status|"")
        [ -f "$NO_ALICE" ] && echo "on" || echo "off"
        ;;
    apply)
        mkdir -p "$RUN"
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
    echo "no-alice: $([ -f "$NO_ALICE" ] && echo вкл || echo выкл)$([ "$ANDROID" = 1 ] && [ -f "$QUIET_ACTIVE" ] && echo ' (тихий режим активен)') (jarvis-vqe: $(running "$VQE_PID" && echo работает || echo остановлен))"
    echo "микрофон: $(mic_state)"
    echo "автозапуск: $([ -f "$D/disabled" ] && echo выключен || echo включён)"
    ;;
ensure-vqe)
    mkdir -p "$RUN"
    ensure_vqe "$2"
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
    [ -f "$CLOCK_BAK" ] && mv "$CLOCK_BAK" "$CLOCK_DAT" 2>/dev/null
    touch "$D/disabled"
    while mounted "$LAUNCH"; do umount "$LAUNCH" || break; done
    mount -o remount,rw / 2>/dev/null
    rm -f "$INIT" /etc/init.d/S96jarvisd
    mount -o remount,ro / 2>/dev/null
    rm -rf "$D" "$RUN"
    sync
    reboot
    ;;
*) echo "usage: $0 boot|start|stop|restart|reboot|no-alice|status|uninstall"; exit 2 ;;
esac
