#!/bin/sh
# Запуск на Linux без колонки: sh station/tests/adopt-vqe.sh
# Живой jarvis-vqe без pid-файла: вторую копию не запускаем, pid записываем, сокет не трогаем (#308).
set -eu
cd "$(dirname "$0")"
D=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || true; rm -rf "$D"' EXIT
eval "$(sed -n -e '/^running()/p' -e '/^start_vqe()/,/^}/p' -e '/^vqe_owned()/,/^}/p' -e '/^adopt_vqe()/,/^}/p' ../jarvisd.sh)"
RUN=$D VQE_PID=$D/vqe.pid CTL_SOCK=$D/vqe.ctl RAW_SOCK=$D/raw LOG=$D/log
# Вместо настоящего запуска оставляем отметку.
printf '#!/bin/sh\ntouch "%s/started"\n' "$D" >"$D/start-stop-daemon"
chmod +x "$D/start-stop-daemon"
PATH=$D:$PATH
cp "$(readlink -f /bin/sh)" "$D/jarvis-vqe"
"$D/jarvis-vqe" -c 'i=0; while [ "$i" -lt 60 ]; do sleep 1; i=$((i + 1)); done' &
pid=$!
sleep 1
test "$(readlink "/proc/$pid/exe")" = "$(readlink -f "$D/jarvis-vqe")"
touch "$CTL_SOCK"
start_vqe
test ! -e "$D/started"
test "$(cat "$VQE_PID")" = "$pid"
test -e "$CTL_SOCK"
# Процесса нет: старый сокет убираем и запускаем.
kill "$pid"
wait "$pid" 2>/dev/null || true
start_vqe
test -e "$D/started"
test ! -e "$CTL_SOCK"
echo "adopt-vqe: ok"
