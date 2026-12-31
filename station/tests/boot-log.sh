#!/bin/sh
# Запуск на Linux без колонки: sh station/tests/boot-log.sh
# Журнал запусков на /data дописывается по строке и не растёт больше 8 КБ (#369).
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
eval "$(sed -n '/^boot_note()/,/^}/p' ../jarvisd.sh)"
BOOT_LOG=$tmp/boot.log
boot_note "boot: первая"
test "$(wc -l <"$BOOT_LOG")" -eq 1
grep -q '^[0-9-]* [0-9:]* uptime=[0-9.]* boot: первая$' "$BOOT_LOG"
i=0
while [ "$i" -lt 300 ]; do
    boot_note "start: код $i"
    i=$((i + 1))
done
test "$(wc -c <"$BOOT_LOG")" -le 8192
tail -n 1 "$BOOT_LOG" | grep -q 'start: код 299$'
# После обрезки первая строка целая.
head -n 1 "$BOOT_LOG" | grep -q '^[0-9-]* [0-9:]* uptime='
# Папки данных нет: запуск не ломается.
BOOT_LOG=$tmp/missing/boot.log
boot_note "boot: без папки"
echo "boot-log: ok"
