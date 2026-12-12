#!/system/bin/sh
set -eu

root=$(CDPATH= cd "$(dirname "$0")" && pwd)
state="$root/tmp"
service=dev.yajarvis.maxaudio/.MaxAudioService
alice=com.yandex.io.sdk
permission=android.permission.RECORD_AUDIO

has_capture() {
    [ -n "$1" ] && dumpsys media.audio_policy |
        grep -A 9 "owner uid: $1$" | grep -q 'active count: 1$'
}

wait_capture() {
    for delay in 1 1 1 1 1 1 1 1; do
        has_capture "$1" && return 0
        sleep "$delay"
    done
    has_capture "$1"
}

package_uid() {
    pm list packages -U "$1" | awk -v expected="package:$1" '$1 == expected && $2 ~ /^uid:[0-9]+$/ { sub(/^uid:/, "", $2); print $2 }'
}

jarvis_uid() {
    package_uid dev.yajarvis.maxaudio
}

jarvis_receives_audio() {
    /vendor/xbin/wget -qO- "http://127.0.0.1:${JARVIS_MAX_PANEL_PORT:-8080}/healthz" 2>/dev/null |
        grep -q '"mic":true'
}

daemon_alive() {
    for pid in $(pidof jarvisd); do
        [ "$(readlink "/proc/$pid/exe")" = "$root/jarvisd" ] && return 0
    done
    return 1
}

resume_alice() {
    # Grant first so a service failure cannot delay restoring the permission.
    pm grant --user 0 "$alice" "$permission"
    am stop-service --user 0 -n "$service" >/dev/null 2>&1 || true
    if ! has_capture "$(package_uid "$alice")"; then
        am crash --user 0 "$alice" >/dev/null 2>&1 || true
        wait_capture "$(package_uid "$alice")" || return 1
    fi
}

start_jarvis_capture() {
    local pid
    for source in 1 6 1; do
        am force-stop --user 0 dev.yajarvis.maxaudio
        am start-foreground-service --user 0 -n "$service" --ei audio_source "$source" >/dev/null || return 1
        for delay in 1 1 1; do
            sleep "$delay"
            pid="$(pidof dev.yajarvis.maxaudio || true)"
            if [ -n "$pid" ] && has_capture "$uid" && jarvis_receives_audio; then
                return 0
            fi
        done
    done
    return 1
}

case "${1:-}" in
    status)
        if has_capture "$(package_uid "$alice")"; then
            echo alice
        elif has_capture "$(jarvis_uid)"; then
            echo jarvis
        else
            echo unavailable
        fi
        exit
        ;;
    guard)
        # Return the microphone if the daemon or audio capture fails.
        lease="$2"
        uid="$(jarvis_uid)"
        sleep 8
        while [ -f "$state/jarvis.lease" ] && [ "$(cat "$state/jarvis.lease")" = "$lease" ]; do
            if ! daemon_alive ||
                ! has_capture "$uid"; then
                /system/bin/sh "$root/assistant-mode.sh" alice && exit
            fi
            sleep 5
        done
        exit
        ;;
    alice|jarvis) ;;
    *) echo "Use alice, jarvis or status" >&2; exit 2 ;;
esac

umask 077
exec 9>"$state/mode.flock"
if ! flock -n 0 <&9; then
    echo "Switch in progress" >&2
    exit 1
fi

if [ "$1" = alice ]; then
    resume_alice
    rm -f "$state/jarvis.lease"
    echo alice
    exit
fi

daemon_alive && [ -S "$root/io/mic.sock" ]
if dumpsys audio | grep -q 'mic mute FromSwitch=true'; then
    echo "The microphone switch is off on the speaker; Alice mode retained" >&2
    exit 1
fi
uid="$(jarvis_uid)"
[ -n "$uid" ]
lease="$(date +%s)-$$"
printf '%s\n' "$lease" > "$state/jarvis.lease"
nohup /system/bin/sh "$root/assistant-mode.sh" guard "$lease" </dev/null >/dev/null 2>&1 9>&- &

if ! has_capture "$uid" || ! jarvis_receives_audio; then
    pm revoke --user 0 "$alice" "$permission"
    sleep 2
    if ! start_jarvis_capture; then
        resume_alice
        rm -f "$state/jarvis.lease"
        echo "Jarvis could not acquire the microphone; Alice restored" >&2
        exit 1
    fi
fi
echo jarvis
