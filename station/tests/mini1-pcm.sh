#!/bin/sh
# Мини 1: помощник вывода звука закрывает устройство по сигналу и убирает память ALSA, брошенную убитым процессом.
# Свой компилятор: CC="zig cc -target x86_64-linux-gnu" sh station/tests/mini1-pcm.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d "${TEST_DIR:-/tmp}/mini1-pcm.XXXXXX")
key=0x400
drop() { python3 - "$key" <<'EOF'
import ctypes, sys
libc = ctypes.CDLL(None); key = int(sys.argv[1], 0)
shm = libc.shmget(key, 0, 0); sem = libc.semget(key, 0, 0)
if shm >= 0: libc.shmctl(shm, 0, None)
if sem >= 0: libc.semctl(sem, 0, 0)
EOF
}
trap 'drop; rm -rf "$tmp"' EXIT
cp "$here/../mini1-pcm.c" "$tmp/"
cd "$tmp"
cat >mock.c <<'EOF'
/* Ведёт себя как dmix из libasound 1.2.1.2: чужой мусор не чистит и виснет на нём. */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ipc.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <unistd.h>
static int id, sem;
static void *mem;
static long frames;
int snd_pcm_open(void **pcm, const char *name, int stream, int mode) {
    if (shmget(0x400, 0, 0) >= 0) {
        struct shmid_ds ds;
        shmctl(shmget(0x400, 0, 0), IPC_STAT, &ds);
        if (!ds.shm_nattch) { fprintf(stderr, "stuck\n"); for (;;) pause(); }
    }
    id = shmget(0x400, 4096, IPC_CREAT | 0666);
    sem = semget(0x400, 2, IPC_CREAT | 0666);
    mem = shmat(id, 0, 0);
    *pcm = &id;
    fprintf(stderr, "open\n");
    return 0;
}
int snd_pcm_set_params(void *p, int f, int a, unsigned c, unsigned r, int s, unsigned l) { return 0; }
long snd_pcm_writei(void *p, const void *buf, unsigned long n) {
    if (usleep((useconds_t)(n * 1000000 / 48000))) return -EINTR;
    if ((frames += (long)n) == 4800) fprintf(stderr, "playing\n");
    return (long)n;
}
int snd_pcm_recover(void *p, int e, int s) { return e == -EINTR ? 0 : e; }
int snd_pcm_drain(void *p) { fprintf(stderr, "drain\n"); return 0; }
int snd_pcm_drop(void *p) { fprintf(stderr, "drop\n"); return 0; }
int snd_pcm_close(void *p) {
    struct shmid_ds ds;
    shmctl(id, IPC_STAT, &ds);
    if (ds.shm_nattch == 1) { shmctl(id, IPC_RMID, 0); semctl(sem, 0, IPC_RMID); }
    shmdt(mem);
    fprintf(stderr, "close\n");
    return 0;
}
const char *snd_strerror(int e) { return "error"; }
EOF
: "${CC:=cc}"
$CC -shared -fPIC mock.c -o libasound.so.2
$CC mini1-pcm.c -o mini1-pcm -ldl
chmod +x mini1-pcm
export LD_LIBRARY_PATH="$tmp"
bad=0
fail() { echo "ПРОВАЛ: $1"; sed 's/^/    /' "$2"; bad=1; }
# sh запускает фоновые процессы с отключённым SIGINT, а Джарвис так не делает: возвращаем обычное поведение.
say() {
    python3 -c 'import os, signal, sys; signal.signal(signal.SIGINT, signal.SIG_DFL); os.execv(sys.argv[1], sys.argv[1:])' \
        ./mini1-pcm 48000 </dev/zero 2>"$1" & pid=$!
    i=0; until grep -q playing "$1"; do i=$((i+1)); [ $i -lt 40 ] || return 1; sleep 0.05; done
}
stop() { kill -"$1" "$2"; i=0; while kill -0 "$2" 2>/dev/null; do i=$((i+1)); [ $i -lt 40 ] || { kill -KILL "$2"; return 1; }; sleep 0.05; done; }
memory() { python3 -c "import ctypes, sys; sys.exit(ctypes.CDLL(None).shmget($key, 0, 0) < 0)"; }

drop
# 1. «Стоп» и перебивание: устройство закрыто, общей памяти после нас нет.
for signal in INT TERM; do
    say "log-$signal" || fail "SIG$signal: не заиграл" "log-$signal"
    stop $signal $pid || fail "SIG$signal: не завершился" "log-$signal"
    { grep -q '^drop$' "log-$signal" && grep -q '^close$' "log-$signal"; } || fail "SIG$signal: не закрыл устройство" "log-$signal"
    ! memory || fail "SIG$signal: оставил общую память" "log-$signal"
    drop
done
# 2. Убитый посреди игры оставил мусор: следующий запуск играет, а не виснет.
say log-killed || fail "не заиграл" log-killed
stop KILL $pid; sleep 2.2 # память моложе двух секунд помощник считает чужой и не трогает
say log-next || { fail "завис на мусоре от убитого" log-next; kill -KILL $pid; drop; say log-next || true; }
first=$pid
# 3. Память, которой кто-то пользуется (Алиса), не трогаем.
say log-second || fail "второй поток не заиграл" log-second
stop INT $pid || true
memory || fail "убрал память работающего соседа" log-second
stop INT $first || true
drop
# 4. Обычный конец: доиграть и закрыть.
head -c 9600 /dev/zero | ./mini1-pcm 48000 2>log-end
{ grep -q '^drain$' log-end && grep -q '^close$' log-end; } || fail "обычный конец" log-end
[ $bad = 0 ] && echo "mini1-pcm OK"
exit $bad
