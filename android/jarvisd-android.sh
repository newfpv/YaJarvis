#!/system/bin/sh
# Android 9 (Yandex Station Max / yandexstation_2) lifecycle manager for YaJarvis.
set -u

PATH=/system/bin:/system/xbin
export ANDROID_ROOT=/system
export ANDROID_DATA=/data

DATA_DIR="${JARVIS_DATA_DIR:-/data/opt/jarvisd}"
RUN_DIR="${JARVIS_RUN_DIR:-/data/local/tmp/jarvisd}"
MIC_SOCK="$RUN_DIR/mic.sock"
CTL_SOCK="$RUN_DIR/vqe.ctl"
export JARVIS_VQE_CTL="$CTL_SOCK"
LISTEN="${JARVIS_LISTEN:-:8081}"
DNS_PORT="${JARVIS_DNS_PORT:-}"

mkdir -p "$DATA_DIR" "$RUN_DIR"

setup_dns_redirect() {
    [ -n "$DNS_PORT" ] || return 0
    iptables -t nat -C OUTPUT -p udp -d 127.0.0.1 --dport 53 -j REDIRECT --to-ports "$DNS_PORT" 2>/dev/null || \
        iptables -t nat -A OUTPUT -p udp -d 127.0.0.1 --dport 53 -j REDIRECT --to-ports "$DNS_PORT" 2>/dev/null || true
    iptables -t nat -C OUTPUT -p tcp -d 127.0.0.1 --dport 53 -j REDIRECT --to-ports "$DNS_PORT" 2>/dev/null || \
        iptables -t nat -A OUTPUT -p tcp -d 127.0.0.1 --dport 53 -j REDIRECT --to-ports "$DNS_PORT" 2>/dev/null || true
}

start_one() {
    name="$1"
    shift
    if pidof "$name" >/dev/null 2>&1; then
        return 0
    fi
    setsid "$@" </dev/null >>"$RUN_DIR/$name.log" 2>&1 &
}

start_all() {
    [ -f "$DATA_DIR/disabled" ] && exit 0
    if [ ! -x "$DATA_DIR/jarvisd" ]; then
        echo "jarvisd-android: missing jarvisd in $DATA_DIR" >&2
        exit 1
    fi
    if [ -f "$DATA_DIR/no-alice" ] && [ ! -f "$DATA_DIR/settings.json" ]; then
        (umask 077 && printf '{"vol_scale":2,"standalone_no_alice":true,"native_timers":true}\n' > "$DATA_DIR/settings.json")
    fi
    setup_dns_redirect
    start_one jarvisd "$DATA_DIR/jarvisd" -data "$DATA_DIR" -mic "$MIC_SOCK" -listen "$LISTEN"
    if [ -f "$DATA_DIR/no-alice" ] && [ -x "$DATA_DIR/jarvis-vqe-android" ]; then
        start_one jarvis-vqe-android "$DATA_DIR/jarvis-vqe-android" --mic-sock "$MIC_SOCK" --ctl-sock "$CTL_SOCK"
    elif [ -x "$DATA_DIR/vqe-bridge" ]; then
        start_one vqe-bridge "$DATA_DIR/vqe-bridge" --sock "$MIC_SOCK"
    else
        echo "jarvisd-android: missing jarvis-vqe-android / vqe-bridge in $DATA_DIR" >&2
    fi
}

stop_all() {
    for name in jarvis-vqe-android vqe-bridge jarvisd; do
        for pid in $(pidof "$name" 2>/dev/null); do
            kill "$pid" 2>/dev/null || true
        done
    done
    sleep 1
    for name in jarvis-vqe-android vqe-bridge jarvisd; do
        for pid in $(pidof "$name" 2>/dev/null); do
            kill -9 "$pid" 2>/dev/null || true
        done
    done
    rm -f "$MIC_SOCK" "$CTL_SOCK"
}

status_all() {
    vqe_bin="vqe-bridge"
    if [ -f "$DATA_DIR/no-alice" ]; then
        vqe_bin="jarvis-vqe-android"
    fi
    for name in jarvisd "$vqe_bin"; do
        pids=$(pidof "$name" 2>/dev/null || true)
        if [ -n "$pids" ]; then
            echo "$name: running (pid=$pids)"
        else
            echo "$name: stopped"
        fi
    done
}

case "${1:-start}" in
    start)
        start_all
        ;;
    stop)
        stop_all
        ;;
    restart)
        stop_all
        start_all
        ;;
    status)
        status_all
        ;;
    *)
        echo "Usage: $0 {start|stop|restart|status}" >&2
        exit 2
        ;;
esac
