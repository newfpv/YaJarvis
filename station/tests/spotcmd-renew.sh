#!/bin/sh
# Запуск на Linux без колонки: sh station/tests/spotcmd-renew.sh
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cc -O2 ../spotcmd.c -ldl -o "$tmp/spotcmd"
cat >"$tmp/mock.c" <<'EOF'
#include <assert.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
typedef void *P;
static int frames, creates, active, event;
P spotter_conf_read(const char *path, P *err) { return &frames; }
int spotter_conf_native_sample_rate(P conf, P *err) { return 16000; }
long spotter_conf_get_required_channel_count(P conf, long type, P *err) { return type == 0; }
P spotter_create_multichannel(P conf, int rate, int n, const int *types, bool flag, P *err) {
    fprintf(stderr, "create %d\n", frames);
    if (++creates == 2 && getenv("FAIL_ONCE")) return NULL;
    assert(++active <= 2);
    return malloc(1);
}
#ifndef NO_DESTROY
void spotter_destroy(P sp) {
    assert(--active == 1);
    free(sp);
    fprintf(stderr, "destroy %d\n", frames);
}
#endif
void spotter_submit_raw_data(P sp, const void *buf, size_t size, P *err) {
    assert(active == 1 && size == 320);
    event = ++frames == 33060;
}
int spotter_get_next_event(P sp, P *err) { int hit = event; event = 0; return hit ? 2 : 0; }
const char *spotter_get_current_phrase(P sp, P *err) { return "test"; }
EOF
export JARVIS_SPOTTER_LIB="$tmp/libyandex_spotter.so"
check() {
    "$tmp/spotcmd" model <"$tmp/input" >"$tmp/out" 2>"$tmp/log"
    test "$(cat "$tmp/out")" = "HIT test"
    grep -E '^(create|destroy) ' "$tmp/log" >"$tmp/events"
    printf '%s\n' "$@" | diff -u - "$tmp/events"
}
cc -shared -fPIC "$tmp/mock.c" -o "$JARVIS_SPOTTER_LIB"
dd if=/dev/zero of="$tmp/input" bs=32000 count=340 2>/dev/null
check 'create 0' 'create 30049' 'destroy 30049'
FAIL_ONCE=1 check 'create 0' 'create 30049' 'create 33098' 'destroy 33098'
# Другие библиотеки не пересоздаём, даже если они экспортируют spotter_destroy.
for name in libyandex_evil.so libyandex_spotter.so.bak other_libyandex_spotter.so; do
    cp "$JARVIS_SPOTTER_LIB" "$tmp/$name"
    JARVIS_SPOTTER_LIB="$tmp/$name" check 'create 0'
done
# Постоянный шум в трёхканальном потоке: срабатывает крайний срок.
dd if=/dev/zero bs=96000 count=340 2>/dev/null | tr '\000' '\100' >"$tmp/input"
JARVIS_SPOT_CH3=1 check 'create 0' 'create 33000' 'destroy 33000'
cc -shared -fPIC -DNO_DESTROY "$tmp/mock.c" -o "$JARVIS_SPOTTER_LIB"
JARVIS_SPOT_CH3=1 check 'create 0'

# Старый ABI (без spotter_error_*): WARN в *err при валидных conf/sp не должен браковать модель,
# а при conf == NULL текст C-строки из *err должен попадать в stderr с кодом 3.
cat >"$tmp/mock_legacy_err.c" <<'EOF'
#include <assert.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef void *P;
static int conf_dummy, sp_dummy, emitted;
P spotter_conf_read(const char *path, char **err) {
    if (getenv("FAIL_CONF")) {
        *err = strdup("ERROR: broken model\n");
        return NULL;
    }
    *err = strdup("WARN : Key \"am-tune-shifts\" is deprecated\n");
    return &conf_dummy;
}
int spotter_conf_native_sample_rate(P conf) { return 16000; }
long spotter_conf_get_required_channel_count(P conf, long type) { return type == 0; }
P spotter_create_multichannel(P conf, int rate, int n, const int *types, char **err, P extra, bool flag) {
    assert(extra == NULL && !flag);
    *err = strdup("WARN : create notice\n");
    return &sp_dummy;
}
void spotter_submit_raw_data(P sp, const void *buf, size_t size) { emitted = 1; }
int spotter_get_next_event(P sp) { int h = emitted; emitted = 0; return h ? 2 : 0; }
const char *spotter_get_current_phrase(P sp) { return "алиса"; }
EOF
cc -shared -fPIC "$tmp/mock_legacy_err.c" -o "$tmp/liblegacy.so"
dd if=/dev/zero of="$tmp/short" bs=320 count=2 2>/dev/null
JARVIS_SPOTTER_LIB="$tmp/liblegacy.so" "$tmp/spotcmd" "$tmp" <"$tmp/short" >"$tmp/out" 2>"$tmp/log"
test "$(cat "$tmp/out")" = "HIT алиса"
grep -q 'WARN : Key "am-tune-shifts" is deprecated' "$tmp/log"
grep -q 'WARN : create notice' "$tmp/log"
if FAIL_CONF=1 JARVIS_SPOTTER_LIB="$tmp/liblegacy.so" "$tmp/spotcmd" "$tmp" <"$tmp/short" >"$tmp/out" 2>"$tmp/log"; then
    exit 1
else
    test "$?" -eq 3
fi
grep -q 'ERROR: broken model' "$tmp/log"

# Новый ABI (со spotter_error_get_message / spotter_error_free): 6-аргументный create и освобождение ошибки.
cat >"$tmp/mock_new_abi.c" <<'EOF'
#include <assert.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef void *P;
struct err_obj { const char *msg; };
static int conf_dummy, sp_dummy, emitted, freed;
const char *spotter_error_get_message(P e) { return ((struct err_obj *)e)->msg; }
void spotter_error_free(P e) { freed++; free(e); }
static P make_err(const char *m) {
    struct err_obj *e = malloc(sizeof(*e));
    e->msg = m;
    return e;
}
P spotter_conf_read(const char *path, P *err) {
    if (getenv("FAIL_CONF")) {
        *err = make_err("new abi error");
        return NULL;
    }
    return &conf_dummy;
}
int spotter_conf_native_sample_rate(P conf, P *err) { return 16000; }
long spotter_conf_get_required_channel_count(P conf, long type, P *err) { return type == 0; }
P spotter_create_multichannel(P conf, int rate, int n, const int *types, bool flag, P *err) {
    assert(!flag && err != NULL);
    return &sp_dummy;
}
void spotter_submit_raw_data(P sp, const void *buf, size_t size, P *err) { emitted = 1; }
int spotter_get_next_event(P sp, P *err) { int h = emitted; emitted = 0; return h ? 2 : 0; }
const char *spotter_get_current_phrase(P sp, P *err) { return "алиса"; }
EOF
cc -shared -fPIC "$tmp/mock_new_abi.c" -o "$tmp/libnew.so"
JARVIS_SPOTTER_LIB="$tmp/libnew.so" "$tmp/spotcmd" "$tmp" <"$tmp/short" >"$tmp/out" 2>"$tmp/log"
test "$(cat "$tmp/out")" = "HIT алиса"
if FAIL_CONF=1 JARVIS_SPOTTER_LIB="$tmp/libnew.so" "$tmp/spotcmd" "$tmp" <"$tmp/short" >"$tmp/out" 2>"$tmp/log"; then
    exit 1
else
    test "$?" -eq 3
fi
grep -q 'new abi error' "$tmp/log"
