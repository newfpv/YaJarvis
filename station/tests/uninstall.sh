#!/bin/sh
# Запуск без колонки: sh station/tests/uninstall.sh
set -eu
cd "$(dirname "$0")"
D=$(mktemp -d)
trap 'command rm -rf "$D"' EXIT
eval "$(sed -n -e '/^restore_root_ro()/,/^}/p' -e '/^remove_autostart()/,/^}/p' ../jarvisd.sh)"

# Реальная только временная папка с отметкой о незавершённом возврате ro.
sleep() { :; }
root_read_only() { [ "$mode" = ro ]; }
mount() {
    calls="$calls $2"
    if [ "$fail" = once ] && [ "$2" = remount,ro ]; then
        fail=
        return 1
    fi
    [ "$2" != "$fail" ] || return 1
    mode=${2#remount,}
}
rm() {
    [ "$#" = 3 ] && [ "$1" = -f ] && [ "$2" = S98 ] && [ "$3" = S96 ] || exit 2
    [ "$hooks" = none ] && return 0
    [ "$mode" = rw ] && [ "$fail" != remove ] || return 1
    hooks=none
}

hooks=both mode=ro
for fail in remount,rw remove; do
    calls=
    if remove_autostart S98 S96; then exit 1; fi
    test "$hooks" = both && test "$mode" = ro || exit 1
    test ! -d "$D/.uninstall-restore-ro"
done
calls= fail=once
remove_autostart S98 S96
test "$calls" = ' remount,rw remount,ro remount,ro'
test "$mode" = ro
test "$hooks" = none

# Устойчивый отказ: даже при повторе без файлов нельзя сообщать об успехе.
hooks=both fail=remount,ro
for attempt_no in 1 2; do
    if remove_autostart S98 S96; then exit 1; fi
    test "$mode" = rw
    test "$hooks" = none
    test -d "$D/.uninstall-restore-ro"
done
calls= fail=
remove_autostart S98 S96
test "$calls" = ' remount,ro'
test "$mode" = ro
test ! -d "$D/.uninstall-restore-ro"

# Изначально доступный для записи раздел не перемонтируем.
hooks=both mode=rw calls= fail=remove
if remove_autostart S98 S96; then exit 1; fi
fail=
remove_autostart S98 S96
remove_autostart S98 S96
test -z "$calls"
test "$mode" = rw
echo 'uninstall: ok'
