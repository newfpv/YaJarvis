#!/bin/sh
# jarvis-vqe с --input-fifo: основной канал из FIFO вместо ALSA. Проверяет остановку без писателя,
# усиление --gain-db, срез --hpf, отвод --dump, подхват второго писателя и те же настройки через
# переменные окружения. libasound и библиотеки VQE не нужны.
# Запуск на Linux без колонки: sh station/tests/vqe-fifo.sh
# Свой компилятор: CC="zig cc -target x86_64-linux-gnu" sh station/tests/vqe-fifo.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d "${TEST_DIR:-/tmp}/vqe-fifo.XXXXXX")
cleanup() { [ -f "$tmp/pid" ] && kill "$(cat "$tmp/pid")" 2>/dev/null || true; rm -rf "$tmp"; }
trap cleanup EXIT
cd "$tmp"
${CC:-cc} -O2 "$here/../jarvis_vqe.c" -ldl -lm -o jarvis-vqe

cat >tap.c <<'EOF'
/* gen <A100> <A1000> <сек>: смесь 100 и 1000 Гц (16 кГц, s16le) в stdout — «писатель» FIFO.
 * recv <сокет> <сек>: собирает датаграммы Unix DGRAM-сокета и печатает число отсчётов и
 * амплитуды обеих частот (Гёрцель). file <файл>: то же для сырого файла. */
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

static void report(const int16_t *p, size_t n) {
    double out[2];
    const double hz[2] = { 100.0, 1000.0 };
    for (int k = 0; k < 2; k++) {
        double w = 2 * M_PI * hz[k] / 16000.0, c = 2 * cos(w), s1 = 0, s2 = 0;
        for (size_t i = 0; i < n; i++) {
            double s0 = p[i] + c * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        out[k] = n ? 2 * hypot(s1 - s2 * cos(w), s2 * sin(w)) / n : 0;
    }
    printf("samples=%zu a100=%.0f a1000=%.0f\n", n, out[0], out[1]);
}

int main(int argc, char **argv) {
    if (argc == 5 && !strcmp(argv[1], "gen")) {
        double a1 = atof(argv[2]), a2 = atof(argv[3]);
        for (int i = 0; i < atoi(argv[4]) * 16000; i++) {
            double t = i / 16000.0;
            int16_t v = (int16_t)lrint(a1 * sin(2 * M_PI * 100.0 * t) + a2 * sin(2 * M_PI * 1000.0 * t));
            fwrite(&v, 2, 1, stdout);
        }
        return 0;
    }
    if (argc == 4 && !strcmp(argv[1], "recv")) {
        struct sockaddr_un addr;
        memset(&addr, 0, sizeof addr);
        addr.sun_family = AF_UNIX;
        snprintf(addr.sun_path, sizeof addr.sun_path, "%s", argv[2]);
        int fd = socket(AF_UNIX, SOCK_DGRAM, 0);
        unlink(argv[2]);
        if (bind(fd, (struct sockaddr *)&addr, sizeof addr)) { perror("bind"); return 2; }
        size_t cap = 16000 * 30, n = 0;
        int16_t *p = malloc(cap * 2);
        struct timeval tv = { 1, 0 };
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
        for (time_t until = time(0) + atoi(argv[3]); time(0) < until;) {
            ssize_t r = recv(fd, p + n, (cap - n) * 2, 0);
            if (r > 0) n += (size_t)r / 2;
        }
        report(p, n);
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "file")) {
        FILE *f = fopen(argv[2], "rb");
        if (!f) { perror(argv[2]); return 2; }
        size_t cap = 16000 * 30;
        int16_t *p = malloc(cap * 2);
        report(p, fread(p, 2, cap, f));
        return 0;
    }
    return 1;
}
EOF
${CC:-cc} -O2 tap.c -lm -o tap

sockets="--mic-sock $tmp/mic.sock --raw-sock $tmp/raw.sock --multi-sock $tmp/multi.sock --ctl-sock $tmp/ctl.sock --ref-sock $tmp/ref.sock"
start() { # start [аргументы jarvis-vqe]; PID — в pid, журнал — в vqe.log
    : >vqe.log
    ./jarvis-vqe $sockets --log "$tmp/vqe.log" "$@" &
    echo $! >pid
}
wait_line() { # wait_line текст — ждёт строку в журнале до 5 секунд
    i=0
    until grep -q "$1" vqe.log 2>/dev/null || [ $i -ge 50 ]; do sleep 0.1; i=$((i + 1)); done
    grep -q "$1" vqe.log
}
stop() {
    kill -TERM "$(cat pid)" 2>/dev/null || true
    i=0
    while kill -0 "$(cat pid)" 2>/dev/null && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
    ! kill -0 "$(cat pid)" 2>/dev/null
}
value() { # value файл имя — значение из строки «samples=… a100=… a1000=…»
    tr ' ' '\n' <"$1" | sed -n "s/^$2=//p"
}
check() { # check имя значение мин макс
    [ "$2" -ge "$3" ] && [ "$2" -le "$4" ] || { echo "FAIL: $1=$2 (нужно $3…$4)"; exit 1; }
}

echo "1. Без писателя: запуск и остановка по сигналу"
start --input-fifo "$tmp/in.fifo"
wait_line "alsa=fifo ch=1 rate=16000"
stop || { echo "FAIL: не остановился без писателя"; exit 1; }
rm -f pid

echo "2. --gain-db 6 --hpf --dump, смена писателя"
./tap recv "$tmp/mic.sock" 4 >mic.txt &
recv=$!
start --input-fifo "$tmp/in.fifo" --gain-db 6 --hpf --dump "$tmp/dump.s16"
wait_line "alsa=fifo ch=1 rate=16000"
./tap gen 8000 2000 2 >in.fifo
sleep 0.7
./tap gen 0 2000 1 >in.fifo
sleep 0.5
stop || { echo "FAIL: не остановился с писателем"; exit 1; }
rm -f pid
wait "$recv"
cat mic.txt
# 3 секунды сигнала целиком (включая второго писателя), 1000 Гц усилен на 6 дБ, 100 Гц срезан
check samples "$(value mic.txt samples)" 46000 50000
check a1000 "$(value mic.txt a1000)" 3600 4400
a100=$(value mic.txt a100)
[ "$a100" -le 400 ] && [ "$a100" -ge 50 ] || { echo "FAIL: a100=$a100 (срез не работает: нужно 50…400)"; exit 1; }
./tap file "$tmp/dump.s16" >dump.txt
cat dump.txt
check samples "$(value dump.txt samples)" 46000 50000
check a1000 "$(value dump.txt a1000)" 3600 4400

echo "3. Без опций: усиления и среза нет"
./tap recv "$tmp/mic.sock" 2 >mic.txt &
recv=$!
start --input-fifo "$tmp/in.fifo"
wait_line "alsa=fifo ch=1 rate=16000"
./tap gen 8000 2000 1 >in.fifo
sleep 0.5
stop || { echo "FAIL: не остановился"; exit 1; }
rm -f pid
wait "$recv"
cat mic.txt
check samples "$(value mic.txt samples)" 15000 16500
check a100 "$(value mic.txt a100)" 7200 8800
check a1000 "$(value mic.txt a1000)" 1800 2200

echo "4. Переменные окружения вместо опций"
./tap recv "$tmp/mic.sock" 2 >mic.txt &
recv=$!
JARVIS_VQE_INPUT="$tmp/in.fifo" JARVIS_VQE_GAIN_DB=6 JARVIS_VQE_HPF=1 start
wait_line "alsa=fifo ch=1 rate=16000"
./tap gen 8000 2000 1 >in.fifo
sleep 0.5
stop || { echo "FAIL: не остановился"; exit 1; }
rm -f pid
wait "$recv"
cat mic.txt
check samples "$(value mic.txt samples)" 15000 16500
check a1000 "$(value mic.txt a1000)" 3600 4400
a100=$(value mic.txt a100)
[ "$a100" -le 400 ] && [ "$a100" -ge 50 ] || { echo "FAIL: a100=$a100 (срез по JARVIS_VQE_HPF не включился)"; exit 1; }

echo "5. Обычный файл, ссылка и повторная запись остаются нетронутыми"
printf 'keep' > protected
ln -s protected link
for f in protected link; do
    if ./jarvis-vqe $sockets --input-fifo "$f"; then exit 1; fi
    if ./jarvis-vqe $sockets --input-fifo in.fifo --dump "$f"; then exit 1; fi
    [ "$(cat protected)" = keep ]
done
[ -L link ]
[ "$(stat -c %a dump.s16)" = 600 ]
for param in nan inf 1foo; do
    if ./jarvis-vqe $sockets --input-fifo in.fifo --gain-db "$param"; then exit 1; fi
done
echo "6. MUTE без писателя и после подключения, без записи отключённого входа"
python3 - <<'PY'
from pathlib import Path
import socket, subprocess, time, os, json
from contextlib import closing

def wait_for(check):
    for _ in range(150):
        if check(): return
        time.sleep(0.01)
    raise AssertionError("timeout")

with closing(socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)) as ctrl:
    ctrl.bind("client.sock")
    ctrl.settimeout(2)
    def command(cmd):
        ctrl.sendto(cmd, "control.sock")
        assert json.loads(ctrl.recv(1024))["ok"]
    p = subprocess.Popen(["./jarvis-vqe","--mic-sock","test-mic.sock","--raw-sock","test-raw.sock",
                          "--multi-sock","test-multi.sock","--ctl-sock","control.sock","--ref-sock","test-ref.sock",
                          "--input-fifo","test.fifo","--dump","private.pcm","--log","test.log"])
    try:
        wait_for(lambda: Path("control.sock").is_socket())
        command(b"MUTE 1")
        with open("test.fifo","wb",buffering=0) as writer:
            writer.write(b"ab" * 160)
            time.sleep(.15)
            assert Path("private.pcm").stat().st_size == 0
            command(b"MUTE 0")
            writer.write(b"cd" * 160)
            wait_for(lambda: Path("private.pcm").stat().st_size == 320)
            command(b"MUTE 1")
            writer.write(b"ef" * 160)
            time.sleep(.15)
            assert Path("private.pcm").read_bytes() == b"cd"*160
    finally:
        p.terminate()
        p.wait(timeout=2)
PY
echo "OK"
