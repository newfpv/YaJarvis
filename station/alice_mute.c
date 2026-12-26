/*
 * alice_mute.so — тихий режим Станции 1: голосовой процесс Алисы продолжает давать
 * VQE-микрофон, но не получает события активации от штатного spotter'а.
 *
 * Загружается в maind --platformd через LD_PRELOAD рядом с vqe_tap.so и только когда
 * в загрузке действует одноразовый флаг no-alice(.trying). Отдельный spotcmd Джарвиса
 * этот модуль не наследует и продолжает распознавать слова активации сам.
 *
 * Правило fail-open: без JARVIS_ALICE_QUIET=1 вызовы уходят в настоящую библиотеку,
 * а если оригинальный символ не найден — возвращается «событий нет» без падения.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef int (*spotter_next_fn)(void *, void **);

static int quiet_on(void) {
    const char *v = getenv("JARVIS_ALICE_QUIET");
    return v && v[0] == '1';
}

static void note(const char *text) {
    const char *path = getenv("JARVIS_QUIET_LOG");
    if (!path || !*path) path = "/dev/jarvisd/alice-mute.log";
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (fd < 0) return;
    ssize_t ignored = write(fd, text, strlen(text));
    (void)ignored;
    close(fd);
}

__attribute__((constructor)) static void alice_mute_loaded(void) {
    note("loaded\n");
}

static void note_once(const char *text) {
    static int done;
    if (!__atomic_exchange_n(&done, 1, __ATOMIC_ACQ_REL)) note(text);
}

/* RTLD_NEXT ищет следующую реализацию после нашего preload-модуля. Если библиотека
 * загружена не в глобальный список, берём её по известному пути без повторного dlopen. */
static spotter_next_fn real_next(const char *name) {
    void *sym = dlsym(RTLD_NEXT, name);
    if (!sym) {
        void *lib = dlopen("/system/vendor/quasar/libs/libyandex_evil.so", RTLD_LAZY | RTLD_NOLOAD);
        if (lib) sym = dlsym(lib, name);
    }
    return (spotter_next_fn)sym;
}

int spotter_get_next_event(void *spotter, void **err) {
    if (quiet_on()) {
        note_once("suppressed spotter_get_next_event\n");
        return 0;
    }
    spotter_next_fn fn = real_next("spotter_get_next_event");
    return fn ? fn(spotter, err) : 0;
}

int spotter_get_next_event_seamless(void *spotter, void **err) {
    if (quiet_on()) {
        note_once("suppressed spotter_get_next_event_seamless\n");
        return 0;
    }
    spotter_next_fn fn = real_next("spotter_get_next_event_seamless");
    return fn ? fn(spotter, err) : 0;
}
