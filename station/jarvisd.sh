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
SHELL_BIN=/bin/sh
if [ -x /system/bin/linker64 ] && [ -x /system/bin/busybox-smp ]; then
    ANDROID=1
    SHELL_BIN=/system/bin/sh
    RUN=/dev/jarvisd
    BOOT_SCRIPT=/data/dropbear/start.sh
    # launcher возвращает голосовой процесс с нарастающей паузой, поэтому убиваем его не чаще раза в 10 минут
    VOICE_KILL_STAMP=/dev/.jarvisd-voice-kill
    VOICE_KILL_INTERVAL=600
    umask 077
    mount() { /system/bin/busybox-smp mount "$@"; }
    umount() { /system/bin/busybox-smp umount "$@"; }
    start_stop_daemon() { /system/bin/busybox-smp start-stop-daemon "$@"; }
    awk() { /system/bin/busybox-smp awk "$@"; }
    cmp() { /system/bin/busybox-smp cmp "$@"; }
    tr() { /system/bin/busybox-smp tr "$@"; }
    head() { /system/bin/busybox-smp head "$@"; }
    # toybox pidof на Android 6 печатает все PID и возвращает 0 для любого имени.
    pidof() { /system/bin/busybox-smp pidof "$@"; }
else
    start_stop_daemon() { start-stop-daemon "$@"; }
fi
# Установка station1-root (Android): бинарники в /data/local/jarvis, данные и флаги — в data/ (ядро получает -data data/).
if [ "$ANDROID" = 1 ]; then
    case "$0" in
        /data/local/jarvis/data/jarvisd.sh) D=/data/local/jarvis/data ;;
        *)
            if [ "$(/system/bin/busybox-smp readlink -f "$0" 2>/dev/null)" = /data/local/jarvis/data/jarvisd.sh ]; then
                D=/data/local/jarvis/data
            fi
            ;;
    esac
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
# В Android номер из старого pid-файла мог уже перейти другому процессу.
owns_pid() {
    case "$1" in ''|*[!0-9]*|0|1) return 1 ;; esac
    [ "$ANDROID" = 1 ] || return 0
    exe=$(readlink "/proc/$1/exe" 2>/dev/null) || return 1
    case "$exe" in
        "$D/jarvisd"|"$D/jarvisd (deleted)"|"/data/local/jarvis/jarvisd"|"/data/local/jarvis/jarvisd (deleted)"|"$D/jarvis-supervisor"|"$D/jarvis-supervisor (deleted)") return 0 ;;
        /system/bin/sh|/system/bin/mksh|/bin/sh)
            tr '\0' '\n' < "/proc/$1/cmdline" 2>/dev/null |
                awk -v file="$D/jarvisd.sh" 'NR == 2 { script = $0 == file } NR == 3 { loop = $0 == "loop" } END { exit !(script && loop) }'
            return $? ;;
    esac
    return 1
}
running() {
    [ -f "$1" ] || return 1
    owner_pid=$(cat "$1" 2>/dev/null)
    owns_pid "$owner_pid" && kill -0 "$owner_pid" 2>/dev/null
}

# Процесс $1 (/proc/PID) — голосовой процесс Алисы: maind --platformd (Станция 1, 2) или --cucumber (Миди).
is_voice_proc() {
    tr '\0' '\n' <"$1/cmdline" 2>/dev/null | awk -F/ '
        NR == 1 { maind = ($NF == "maind"); next }
        maind && /^--(platformd|cucumber)$/ { found = 1 }
        END { exit !found }
    '
}

# На Станции 1 библиотека из старой установки может по-прежнему быть на диске.
# Учитываем её как устаревшую, даже если в maps нет пометки (deleted).
hook_state() {
    if grep -q 'vqe_tap\.so (deleted)' "$1/maps" 2>/dev/null; then
        echo deleted
    elif [ "$ANDROID" = 1 ] && grep -q '/vqe_tap\.so$' "$1/maps" 2>/dev/null; then
        if awk -v expected="$D/vqe_tap.so" '$NF ~ /\/vqe_tap[.]so$/ && $NF != expected { exit 1 }' "$1/maps"; then
            echo loaded
        else
            echo deleted
        fi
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
    if [ -f "$D/disabled" ] || [ -f "$D/no-mic" ] || [ ! -f "$D/alice_mute.so" ] || [ ! -f "$D/vqe_tap.so" ]; then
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
    running "$PID" || return 1
    port=$(cat "$RUN/port" 2>/dev/null)
    case "$port" in '' | *[!0-9]*) return 1 ;; esac
    health=$(/system/bin/busybox-smp wget -q -T 3 -O - "http://127.0.0.1:$port/healthz" 2>/dev/null) || return 1
    # Достаточно локального ответа нашего ядра и свежих кадров. Wi-Fi может ещё подключаться.
    echo "$health" | grep -q '"ready":true' || return 1
    echo "$health" | grep -q '"mic":true' || return 1
    voice_quiet_loaded || return 1
    return 0
}

# Ждёт готовности до ~2 минут. Успех — возвращает постоянный флаг no-alice;
# При сбое alice_mute сразу отдаёт активацию Алисе. Перезапускается только Джарвис.
android_quiet_watch() {
    i=0
    while [ "$i" -lt 24 ]; do
        [ -f "$NO_ALICE_TRY" ] || return 0
        sleep 5
        if android_quiet_healthy; then
            [ -f "$NO_ALICE_TRY" ] || return 0
            touch "$QUIET_ACTIVE"
            mv -f "$NO_ALICE_TRY" "$NO_ALICE" || break
            echo "$(date) no-alice: тихий режим подтверждён" >>"$LOG"
            sync
            return 0
        fi
        i=$((i + 1))
    done
    [ -f "$NO_ALICE_TRY" ] || return 0
    quiet_fail "не удалось подтвердить работу ядра, микрофона и модуля Алисы"
    if [ ! -f "$D/disabled" ] && running "$LOOP"; then
        stop && start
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
    start_vqe
}

start_vqe() {
    [ -x "$D/jarvis-vqe" ] || return 1
    running "$VQE_PID" && return 0
    rm -f "$VQE_PID" "$CTL_SOCK" "$RUN/mic.sock.seen"
    LD_LIBRARY_PATH="/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib:/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    start_stop_daemon -S -b -m -p "$VQE_PID" -x "$D/jarvis-vqe" -- \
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
    start_stop_daemon -S -b -x /system/vendor/quasar/run.sh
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

# Первые 5 байт ELF64: 0x7f 'E' 'L' 'F' 0x02. Не зависит от флагов GNU/desktop od.
is_elf64() {
    [ -r "$1" ] || return 1
    mkdir -p "$RUN"
    head -c 5 "$1" > "$RUN/.elf.hdr" 2>/dev/null || { rm -f "$RUN/.elf.hdr"; return 1; }
    awk 'BEGIN { printf "\177ELF\002" }' > "$RUN/.elf64.sig" 2>/dev/null || { rm -f "$RUN/.elf.hdr" "$RUN/.elf64.sig"; return 1; }
    cmp -s "$RUN/.elf.hdr" "$RUN/.elf64.sig"
    rc=$?
    rm -f "$RUN/.elf.hdr" "$RUN/.elf64.sig"
    return "$rc"
}

android_hook_on() {
    mkdir -p "$RUN" && chmod 755 "$RUN"
    [ -f "$D/no-mic" ] && return 0
    if [ ! -f "$D/vqe_tap.so" ]; then
        echo "$(date) mic: нет $D/vqe_tap.so — перехват пропущен" >>"$LOG"
        return 0
    fi
    if [ ! -x "$MAIND" ]; then
        echo "$(date) mic: нет исполняемого $MAIND — перехват пропущен" >>"$LOG"
        return 0
    fi
    # Не подменяем чужое монтирование и не запускаем 64-битные модули в 32-битном процессе.
    if ! mounted "$MAIND"; then
        if ! is_elf64 "$MAIND"; then
            echo "$(date) mic: $MAIND не ELF64 — перехват пропущен" >>"$LOG"
            return 0
        fi
    fi
    if ! (mkdir -p "$D/real" && chmod 755 "$D/real"); then
        echo "$(date) mic: не удалось создать $D/real" >>"$LOG"
        return 0
    fi
    # Настоящий maind копируем файлом ДО подмены: иначе обёртка запустила бы сама себя. Второй bind-mount
    # не подходит: новое монтирование поверх maind распространяется на «пир» и зацикливает запуск.
    if ! mounted "$MAIND"; then
        if [ ! -x "$D/real/maind" ] || ! cmp -s "$MAIND" "$D/real/maind"; then
            if ! (cp "$MAIND" "$D/real/maind.new" && chmod 755 "$D/real/maind.new" && mv -f "$D/real/maind.new" "$D/real/maind"); then
                echo "$(date) mic: не удалось скопировать $MAIND в $D/real/maind" >>"$LOG"
                rm -f "$D/real/maind.new"
                return 0
            fi
        fi
    fi
    if [ ! -x "$D/real/maind" ]; then
        echo "$(date) mic: нет исполняемого $D/real/maind — перехват пропущен" >>"$LOG"
        return 0
    fi
    # Хук нужен только голосовому процессу. Если библиотеки нет, обёртка просто запускает настоящий maind.
    cat > "$RUN/maind-wrapper.new" <<EOF
#!/system/bin/sh
export LD_LIBRARY_PATH=/system/vendor/quasar/libs
for arg in "\$@"; do
    case "\$arg" in
    --platformd | --cucumber)
        if [ -f $D/vqe_tap.so ]; then
            export LD_PRELOAD=$D/vqe_tap.so
            if [ -f $D/ring_guard.so ]; then
                export LD_PRELOAD=\$LD_PRELOAD:$D/ring_guard.so
            fi
            export JARVIS_MIC_SOCKET=$RUN/mic.sock
            export JARVIS_RAW_MIC_SOCKET=$RUN/raw_mic.sock
            if [ -f $D/alice_mute.so ] && [ -f $QUIET_ACTIVE ]; then
                export LD_PRELOAD=\$LD_PRELOAD:$D/alice_mute.so
                export JARVIS_ALICE_QUIET=1
                export JARVIS_QUIET_ACTIVE=$QUIET_ACTIVE
                export JARVIS_QUIET_LOG=$RUN/alice-mute.log
            fi
        fi
        ;;
    esac
done
exec $D/real/maind "\$@"
EOF
    chmod 755 "$RUN/maind-wrapper.new"
    if ! "$SHELL_BIN" -n "$RUN/maind-wrapper.new" 2>>"$LOG"; then
        echo "$(date) mic: ошибка синтаксиса maind-wrapper.new" >>"$LOG"
        rm -f "$RUN/maind-wrapper.new"
        return 0
    fi
    if mounted "$MAIND"; then
        if ! [ "$MAIND" -ef "$RUN/maind-wrapper" ]; then
            rm -f "$RUN/maind-wrapper.new"
            echo "$(date) mic: $MAIND уже смонтирован другим файлом" >>"$LOG"
            return 0
        fi
        if ! cmp -s "$RUN/maind-wrapper" "$RUN/maind-wrapper.new"; then
            cat "$RUN/maind-wrapper.new" > "$RUN/maind-wrapper" && chmod 755 "$RUN/maind-wrapper" || {
                echo "$(date) mic: не удалось обновить $RUN/maind-wrapper" >>"$LOG"
                rm -f "$RUN/maind-wrapper.new"
                return 0
            }
        fi
        rm -f "$RUN/maind-wrapper.new"
    else
        if ! mv -f "$RUN/maind-wrapper.new" "$RUN/maind-wrapper"; then
            echo "$(date) mic: не удалось записать $RUN/maind-wrapper" >>"$LOG"
            rm -f "$RUN/maind-wrapper.new"
            return 0
        fi
        if ! mount --bind "$RUN/maind-wrapper" "$MAIND" 2>>"$LOG"; then
            echo "$(date) mic: не удалось смонтировать $RUN/maind-wrapper поверх $MAIND" >>"$LOG"
            return 0
        fi
    fi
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
    mounted "$MAIND" || return 0
    [ -f "$RUN/maind-wrapper" ] && [ "$MAIND" -ef "$RUN/maind-wrapper" ] || return 1
    umount "$MAIND" && ! mounted "$MAIND"
}

# Меняем только свою точную строку. Копия для отката и новый файл
# находятся рядом с оригиналом, чтобы замена не прерывала запуск SSH.
android_boot_script() (
    [ "$ANDROID" = 1 ] && [ "$D" = /data/local/jarvis/data ] || exit 1
    file="$BOOT_SCRIPT"
    line="/system/bin/sh $D/jarvisd.sh boot > /dev/null 2>&1 &"
    [ ! -L "$file" ] || exit 1
    if [ ! -f "$file" ]; then [ "$1" = off ]; exit $?; fi
    if grep -Fqx "$line" "$file"; then
        [ "$1" = on ] && exit 0
    else
        [ "$1" = off ] && exit 0
    fi
    set -e
    tmp="$file.yajarvis.$$"
    [ ! -e "$tmp" ] && [ ! -L "$tmp" ]
    trap 'rm -f "$tmp"' EXIT
    cp -p "$file" "$tmp"
    if [ "$1" = on ]; then
        bak="$file.pre-yajarvis"
        [ ! -L "$bak" ]
        if [ ! -e "$bak" ]; then cp -p "$file" "$bak"; fi
        [ -f "$bak" ]
        if [ -s "$file" ] && [ -n "$(tail -c 1 "$file")" ]; then printf '\n' >> "$tmp"; fi
        printf '%s\n' "$line" >> "$tmp"
    else
        awk -v line="$line" '$0 != line' "$file" > "$tmp"
    fi
    "$SHELL_BIN" -n "$tmp"
    mv -f "$tmp" "$file"
)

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
    # Один сторож на цикл запуска, в том числе сразу после установки без перезагрузки.
    if [ "$ANDROID" = 1 ] && [ -f "$D/.station1" ]; then
        android_net_watch "$$" &
    fi
    while [ ! -f "$D/disabled" ]; do
        [ -f "$LOG" ] && [ "$(wc -c < "$LOG")" -gt 1048576 ] && mv -f "$LOG" "$LOG.1"
        apply_update
        [ "$ANDROID" = 1 ] && rm -f "$RUN/port"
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
    [ "$ANDROID" = 1 ] && chmod 755 "$RUN"
    [ "$ANDROID" = 0 ] && [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && ! pidof maind >/dev/null 2>&1 && no_alice_on
    running "$LOOP" && return 0
    [ -x "$D/jarvis-supervisor" ] || [ -x "$D/jarvisd" ] || return 1
    # отдельный сеанс: не умирает вместе с adb/ssh, из которых запущен
    start_stop_daemon -S -b -m -p "$LOOP" -x "$SHELL_BIN" -- "$D/jarvisd.sh" loop
}

stop() {
    pids=""
    for f in "$LOOP" "$PID" "$VQE_PID"; do
        if [ -f "$f" ]; then
            p=$(cat "$f" 2>/dev/null)
            if owns_pid "$p" && kill -0 "$p" 2>/dev/null; then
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
            if owns_pid "$p" && kill -0 "$p" 2>/dev/null; then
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

# DNS-заглушка: установщик запускает её при установке, мы — при каждой загрузке.
# Без неё musl-ядро не резолвит имена (облачные модели и плагины лежат).
dns_stub_on() {
    [ "$ANDROID" = 1 ] || return 0
    pidof dns-stub >/dev/null 2>&1 && return 0
    for stub in "${D%/*}/dns-stub" "$D/dns-stub"; do
        [ -x "$stub" ] || continue
        dns1=""
        for prop in net.dns1 net.dns2 net.dns3 net.dns4; do
            c=$(getprop "$prop" 2>/dev/null || true)
            case "$c" in ''|*[!0-9.]*) ;; *.*.*.*) dns1="$c"; break ;; esac
        done
        if [ -z "$dns1" ]; then
            dns1=$(ip route 2>/dev/null | awk '$1 == "default" { for (i=1;i<=NF;i++) if ($i=="via") { print $(i+1); exit } }' || true)
        fi
        case "$dns1" in ''|*[!0-9.]*) dns1="1.1.1.1" ;; esac
        if [ "$dns1" = "1.1.1.1" ]; then dns2="8.8.8.8"; else dns2="1.1.1.1"; fi
        setsid "$stub" "$dns1" "$dns2" </dev/null >>"${stub%/*}/dns-stub.log" 2>&1 &
        return 0
    done
    return 0
}

# После падения netd в ip rule пропадает правило на таблицу wlan0, хотя сам маршрут в ней жив.
# Сторож возвращает правило 22000 и поддерживает dns-stub; перезагрузку не делает — только журнал.
android_net_watch() {
    [ "$ANDROID" = 1 ] || return 0
    broken=0
    while [ ! -f "$D/disabled" ] && [ "$(cat "$LOOP" 2>/dev/null)" = "$1" ] && kill -0 "$1" 2>/dev/null; do
        dns_stub_on
        if ip route get 1.1.1.1 >/dev/null 2>&1; then
            if [ "$broken" = 1 ]; then
                echo "$(date) сеть: маршрут снова работает" >>"$LOG"
                broken=0
            fi
        else
            # Восстанавливаем только выделенную таблицу Wi-Fi. Чужие правила,
            # основную таблицу, VPN и неоднозначный выбор маршрута не меняем.
            table=$(ip route show table all 2>/dev/null | awk '$1 == "default" {
                t = ""; d = ""
                for (i = 1; i <= NF; i++) {
                    if ($i == "table") t = $(i + 1)
                    if ($i == "dev") d = $(i + 1)
                }
                if (d != "wlan0" || $2 != "via" || !(t == "wlan0" || (t ~ /^[0-9]+$/ && t + 0 >= 1000))) other = 1
                else if (wifi != "" && wifi != t) other = 1
                else wifi = t
            } END { if (!other) print wifi }')
            added=0
            if [ -n "$table" ] && rules=$(ip rule show 2>/dev/null) &&
                ! printf '%s\n' "$rules" | grep -q '^22000:'; then
                ip rule add priority 22000 from all fwmark 0x0/0xffff lookup "$table" 2>/dev/null && added=1
            fi
            if ip route get 1.1.1.1 >/dev/null 2>&1; then
                if [ "$added" = 1 ]; then
                    echo "$(date) сеть: добавлено правило 22000 через таблицу $table" >>"$LOG"
                fi
                broken=0
            elif [ "$broken" = 0 ]; then
                echo "$(date) сеть: нет маршрута наружу (таблица ${table:-не найдена}) — проверю снова" >>"$LOG"
                broken=1
            fi
        fi
        sleep 30
    done
}

case "$1" in
enable-boot) android_boot_script on ;;
detach-android)
    [ "$ANDROID" = 1 ] && [ "$D" = /data/local/jarvis/data ] || exit 1
    android_boot_script off || exit 1
    android_hook_off || exit 1
    touch "$D/disabled" || exit 1
    rm -f "$NO_ALICE_TRY" "$NO_ALICE" "$QUIET_ACTIVE"
    stop
    restart_voice remove
    exit 0
    ;;
boot)
    [ -f "$D/disabled" ] && exit 0
    mkdir -p "$RUN"
    [ "$ANDROID" = 1 ] && chmod 755 "$RUN"
    if [ "$ANDROID" = 1 ] && running "$LOOP"; then exit 0; fi
    [ "$ANDROID" = 1 ] && android_quiet_begin
    dns_stub_on
    # Linux: автозапуск Джарвиса оказался позже Алисы — выключаем её сейчас, иначе флаг не действует.
    if [ "$ANDROID" = 0 ] && [ -f "$NO_ALICE" ] && [ -x "$D/jarvis-vqe" ] && pidof maind >/dev/null 2>&1; then
        echo "$(date) no-alice: Алиса запустилась раньше Джарвиса — перезапускаю её без профиля" >>"$LOG"
        stop_quasar
        empty_launch
        start_quasar
    fi
    mic_on
    start
    # Проверка идёт отдельно от jarvisd и не зависит от доступа к сети.
    if [ "$ANDROID" = 1 ] && [ -f "$NO_ALICE_TRY" ]; then
        # -p обязателен: без pid-файла busybox start-stop-daemon считает занятым любой /bin/sh.
        rm -f "$RUN/quiet-watch.pid"
        start_stop_daemon -S -b -m -p "$RUN/quiet-watch.pid" -x "$SHELL_BIN" -- "$D/jarvisd.sh" watch-quiet
    fi
    ;;
watch-quiet) android_quiet_watch ;;
mic-on)
    mkdir -p "$RUN"
    [ "$ANDROID" = 1 ] && chmod 755 "$RUN"
    mic_on
    ;;
start) start ;;
loop) loop ;;
stop)
    stop
    # /tmp живёт в памяти: при перезагрузке (rcK зовёт S98jarvisd stop) журнал иначе пропадает.
    [ -s "$LOG" ] && tail -c 524288 "$LOG" > "$D/jarvisd.prev.log" 2>/dev/null && sync
    exit 0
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
        android_boot_script off || exit 1
        rm -f "$NO_ALICE_TRY" "$NO_ALICE" "$QUIET_ACTIVE"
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
    if [ -x "$D/jarvisd" ] && "$D/jarvisd" core-info 2>/dev/null | grep -q '"dns_filter":true'; then
        "$D/jarvisd" dns-restore-hook "$D" || true
    fi
    rm -rf "$D" "$RUN"
    sync
    reboot
    ;;
*) echo "usage: $0 boot|start|stop|restart|reboot|no-alice|status|uninstall"; exit 2 ;;
esac
