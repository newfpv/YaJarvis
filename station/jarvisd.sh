#!/system/bin/sh
# Джарвис на колонке: запуск, остановка, удаление.
#   Buildroot-колонки (Мини/Миди/Станция 2): /data/opt/jarvisd, хук launch.json, /etc/init.d/S98jarvisd.
#   Станция Макс (Android/YaOS_X): микрофон — helper.dex через app_process, вывод — audiosink,
#   автозапуск — init-сервисом /odm/etc/init/jarvisd.rc (файлы root-кита не трогаем).
#   jarvisd.sh boot            — из /etc/init.d/S98jarvisd при загрузке (до старта Алисы, Buildroot)
#   jarvisd.sh service-start   — из init-сервиса Android (после sys.boot_completed)
#   jarvisd.sh start|stop      — запустить/остановить сам jarvisd
#   jarvisd.sh status
#   jarvisd.sh uninstall       — убрать всё и перезагрузить колонку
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
INIT=/etc/init.d/S98jarvisd
ANDROID=0
[ -e /system/bin/app_process ] && [ ! -e /etc/init.d ] && ANDROID=1

mounted() { grep -q " $1 " /proc/mounts; }
running() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

no_alice_on() {
    echo 1 > /proc/sys/vm/overcommit_memory 2>/dev/null || true
    [ -x /system/vendor/quasar/activate_adb.sh ] && /system/vendor/quasar/activate_adb.sh check || true
    if [ -f "$LAUNCH" ] && ! mounted "$LAUNCH"; then
        printf '{}\n' > "$EMPTY_LAUNCH"
        mount --bind "$EMPTY_LAUNCH" "$LAUNCH"
    fi
    if ! running "$VQE_PID" && [ -x "$D/jarvis-vqe" ]; then
        start-stop-daemon -S -b -m -p "$VQE_PID" -x "$D/jarvis-vqe" -- \
            --mic-sock "$RUN/mic.sock" --raw-sock "$RAW_SOCK" --ctl-sock "$CTL_SOCK" \
            >>"$LOG" 2>&1
    fi
}

mic_on() {
    # В автономном режиме (no-alice) микрофон ведёт jarvis-vqe без Алисы.
    if [ -f "$NO_ALICE" ]; then
        no_alice_on
        return 0
    fi
    # Станция Макс: микрофон держит jarvisd (хелпер AudioRecord), launch.json нет
    if [ "$ANDROID" = 1 ]; then
        return 0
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

loop() {
    exec "$D/jarvis-supervisor" "$D" "$RUN" >>"$RUN/supervisor.log" 2>&1
}

start() {
    mkdir -p "$RUN"
    [ -f "$NO_ALICE" ] && no_alice_on
    running "$LOOP" && return 0
    [ -x "$D/jarvis-supervisor" ] || return 1
    # отдельный сеанс: не умирает вместе с adb/ssh, из которых запущен
    if [ "$ANDROID" = 1 ]; then
        setsid /bin/sh -c "\"$D/jarvisd.sh\" loop >>\"$RUN/supervisor.log\" 2>&1" &
    else
        start-stop-daemon -S -b -m -p "$LOOP" -x /bin/sh -- "$D/jarvisd.sh" loop
    fi
}

stop() {
    running "$LOOP" && kill "$(cat "$LOOP")" 2>/dev/null
    running "$PID" && kill "$(cat "$PID")" 2>/dev/null
    running "$VQE_PID" && kill "$(cat "$VQE_PID")" 2>/dev/null
    rm -f "$LOOP" "$PID" "$VQE_PID"
}

mic_state() {
    if [ "$ANDROID" = 1 ]; then
        if [ -s "$RUN/mic.sock.seen" ] || [ -e "$RUN/mic.helper" ]; then
            echo "подключён (AudioRecord-хелпер)"
        else
            echo "ждёт первый кадр (хелпер AudioRecord)"
        fi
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
        [ -r "$p/cmdline" ] || continue
        if tr '\0' ' ' <"$p/cmdline" 2>/dev/null | grep -q -- '--platformd'; then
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
    [ -f "$D/disabled" ] && exit 0
    mkdir -p "$RUN"
    mic_on
    start
    ;;
service-start)
    # init-сервис Android (Макс): стартуем после sys.boot_completed
    [ -f "$D/disabled" ] && exit 0
    mkdir -p "$RUN"
    start
    ;;
start) start ;;
loop) loop ;;
stop) stop ;;
restart) stop; sleep 1; start ;;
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
    stop
    touch "$D/disabled"
    if [ "$ANDROID" = 1 ]; then
        # Макс: rc-файл в /odm и данные в /data
        if mount -o rw,remount /odm 2>/dev/null; then
            rm -f /odm/etc/init/jarvisd.rc
            mount -o ro,remount /odm 2>/dev/null || true
        fi
        rm -rf "$D" "$RUN"
        sync
        reboot
        exit 0
    fi
    while mounted "$LAUNCH"; do umount "$LAUNCH" || break; done
    mount -o remount,rw / 2>/dev/null
    rm -f "$INIT" /etc/init.d/S96jarvisd
    mount -o remount,ro / 2>/dev/null
    rm -rf "$D" "$RUN"
    sync
    reboot
    ;;
*) echo "usage: $0 boot|service-start|start|stop|restart|no-alice|status|uninstall"; exit 2 ;;
esac
