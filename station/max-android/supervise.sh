#!/system/bin/sh
set -eu
umask 077
base=/data/local/yajarvis-max
cd "$base"
exec 8>"$base/supervisor.lock"
flock -n 8 || exit 0
core= indicator=
trap 'kill $core $indicator 2>/dev/null || true' EXIT
trap 'exit 0' TERM INT
./bin/start-shell >>"$base/runtime.log" 2>&1 8>&- &
core=$!
./bin/indicator >>"$base/indicator.log" 2>&1 8>&- &
indicator=$!
for attempt in 1 2 3 4 5 6 7 8 9 10; do
    test ! -S "$base/io/mic.sock" || break
    kill -0 "$core" || exit 1
    sleep 1
done
test -S "$base/io/mic.sock"
wait "$core"
