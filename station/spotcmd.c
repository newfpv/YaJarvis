/*
 * spotcmd — встроенный распознаватель коротких команд Станции («стоп», «хватит», «громче», «тише»…)
 * отдельным процессом для jarvisd.
 *
 * Читает со stdin звук: моно, 16 кГц, s16le (тот же обработанный микрофон, что идёт в jarvisd).
 * Каждое услышанное слово пишет в stdout строкой "HIT <фраза>". Сообщения о работе — в stderr.
 * Модель и библиотека — штатные файлы прошивки: libyandex_evil.so и spotter_models/command.
 * Отдельный процесс, а не код внутри maind: если что-то пойдёт не так, Алиса этого не заметит.
 *
 * Прототипы функций библиотеки описаны в открытой документации проекта pulsar; код здесь свой.
 *
 * Сборка (как и maind, 32-битный ARM):
 *   zig cc -target arm-linux-gnueabihf.2.30 -mcpu=cortex_a7 -O2 -s -o spotcmd spotcmd.c -ldl
 */
#define _GNU_SOURCE
#include <ctype.h>
#include <dlfcn.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <time.h>
#include <unistd.h>

#define LIBS "/system/vendor/quasar/libs/"
#define MODEL "/system/vendor/quasar/spotter_models/command"
#define SPOTTER_JSON "/data/quasar/data/spotter.json"
#define TYPES 6
#define MAXCH 16

typedef void *P;
static P (*conf_read)(const char *, P *);
static int (*conf_rate)(P, P *);
static long (*conf_chans)(P, long, P *);
static P (*sp_create)(P, int, int, const int *, bool, P *);
static void (*sp_submit)(P, const void *, size_t, P *);
static int (*sp_next)(P, P *);
static const char *(*sp_phrase)(P, P *);
static void (*sp_reset_timings)(P, P *);
static const char *(*err_msg)(P);
static void (*err_free)(P);

static int failed(const char *what, P err) {
    if (!err) return 0;
    const char *m = err_msg ? err_msg(err) : NULL;
    fprintf(stderr, "spotcmd: %s: %s\n", what, m ? m : "?");
    if (err_free) err_free(err);
    return 1;
}

#define SYM(v, name)                                                    \
    do {                                                                \
        *(void **)&v = dlsym(lib, name);                                \
        if (!v) {                                                       \
            fprintf(stderr, "spotcmd: нет функции %s\n", name);         \
            return 2;                                                   \
        }                                                               \
    } while (0)

static long long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static const char *skip_ws(const char *p, const char *end) {
    while (p < end && isspace((unsigned char)*p)) p++;
    return p;
}

/* Извлекает каталог актуальной модели command из spotter.json Яндекса (при ошибке — NULL). */
static const char *find_updated_model(char *out, size_t out_sz) {
    FILE *f = fopen(SPOTTER_JSON, "rb");
    if (!f) return NULL;
    char buf[8192];
    size_t n = fread(buf, 1, sizeof(buf) - 1, f);
    fclose(f);
    if (n == 0) return NULL;
    buf[n] = '\0';

    const char *cur = buf;
    const char *end = buf + n;
    while ((cur = strstr(cur, "\"type\"")) != NULL) {
        const char *p = skip_ws(cur + 6, end);
        if (p >= end || *p != ':') { cur += 6; continue; }
        p = skip_ws(p + 1, end);
        if ((size_t)(end - p) < 9 || strncmp(p, "\"command\"", 9) != 0) {
            cur += 6;
            continue;
        }
        /* Нашли объект {"category":"spotter",...,"type":"command",...} — ищем границы { ... } */
        const char *obj_start = cur;
        while (obj_start > buf && *obj_start != '{') obj_start--;
        const char *obj_end = strchr(p, '}');
        if (!obj_end) obj_end = end;
        if (*obj_start != '{') { cur += 6; continue; }

        const char *pk = obj_start;
        while (pk < obj_end && (pk = strstr(pk, "\"path\"")) != NULL && pk < obj_end) {
            const char *vp = skip_ws(pk + 6, obj_end);
            if (vp < obj_end && *vp == ':') {
                vp = skip_ws(vp + 1, obj_end);
                if (vp < obj_end && *vp == '"') {
                    vp++;
                    const char *vq = memchr(vp, '"', (size_t)(obj_end - vp));
                    if (vq && (size_t)(vq - vp) > 0 && (size_t)(vq - vp) < out_sz - 16) {
                        size_t len = (size_t)(vq - vp);
                        memcpy(out, vp, len);
                        out[len] = '\0';
                        char probe[1024];
                        snprintf(probe, sizeof(probe), "%s/flags.txt", out);
                        if (access(probe, R_OK) == 0) return out;
                    }
                }
            }
            pk += 6;
        }
        cur = p + 9;
    }
    return NULL;
}

int main(int argc, char **argv) {
    pid_t parent = getppid();
    if (prctl(PR_SET_PDEATHSIG, SIGTERM) == 0 && getppid() != parent) _exit(1);

    char updated_path[512];
    const char *preferred = argc > 1 ? argv[1] : find_updated_model(updated_path, sizeof(updated_path));
    const char *model = preferred ? preferred : MODEL;

    setvbuf(stdout, NULL, _IOLBF, 0);
    /* зависимости библиотеки лежат не на стандартном пути — грузим их заранее и глобально */
    dlopen(LIBS "libiconv.so", RTLD_NOW | RTLD_GLOBAL);
    if (!dlopen(LIBS "libtflite.so", RTLD_NOW | RTLD_GLOBAL))
        fprintf(stderr, "spotcmd: libtflite: %s\n", dlerror());
    void *lib = dlopen(LIBS "libyandex_evil.so", RTLD_NOW | RTLD_GLOBAL);
    if (!lib) {
        fprintf(stderr, "spotcmd: %s\n", dlerror());
        return 2;
    }
    SYM(conf_read, "spotter_conf_read");
    SYM(conf_rate, "spotter_conf_native_sample_rate");
    SYM(conf_chans, "spotter_conf_get_required_channel_count");
    SYM(sp_create, "spotter_create_multichannel");
    SYM(sp_submit, "spotter_submit_raw_data");
    SYM(sp_next, "spotter_get_next_event");
    SYM(sp_phrase, "spotter_get_current_phrase");
    /* Older Station firmware exports the recognizer API without these diagnostic
     * helpers. failed() already handles their absence; do not disable recognition. */
    *(void **)&err_msg = dlsym(lib, "spotter_error_get_message");
    *(void **)&err_free = dlsym(lib, "spotter_error_free");
    *(void **)&sp_reset_timings = dlsym(lib, "spotter_reset_timings");

    P err = NULL;
    P conf = conf_read(model, &err);
    if ((failed("модель", err) || !conf) && argc <= 1 && strcmp(model, MODEL) != 0) {
        model = MODEL;
        err = NULL;
        conf = conf_read(model, &err);
    }
    if (failed("модель", err) || !conf) return 3;
    err = NULL;
    int rate = conf_rate(conf, &err);
    failed("частота", err);

    /* у нас один канал — обработанный микрофон; им заполняем все каналы, которые просит модель */
    int types[MAXCH], n = 0;
    for (int t = 0; t < TYPES; t++) {
        err = NULL;
        long c = conf_chans(conf, t, &err);
        if (failed("каналы", err)) continue;
        for (long i = 0; i < c && c < 8 && n < MAXCH; i++) types[n++] = t;
    }
    if (n == 0) types[n++] = 0;
    err = NULL;
    P sp = sp_create(conf, 16000, n, types, false, &err);
    if (failed("создание", err) || !sp) return 4;
    fprintf(stderr, "spotcmd: готов (%s, %d Гц, каналов %d)\n", model, rate, n);

    short in[160], out[160 * MAXCH];
    /* Пауза 1,2 с — для одного и того же слова. Разные слова проходят: у модели «громче» порог
     * втрое ниже «тише», и ложное «громче» в начале «тише» не должно глушить само «тише». */
    char last_ph[8][32] = {{0}};
    long long last_t[8] = {0};
    long long prev_in = 0;
    for (;;) {
        size_t got = fread(in, sizeof(short), 160, stdin);
        if (got == 0) break;
        long long t_now = now_ms();
        if (prev_in != 0 && t_now - prev_in > 2000 && sp_reset_timings) {
            err = NULL;
            sp_reset_timings(sp, &err);
            if (err && err_free) err_free(err);
        }
        prev_in = t_now;
        for (size_t i = 0; i < got; i++)
            for (int c = 0; c < n; c++) out[i * n + c] = in[i];
        err = NULL;
        sp_submit(sp, out, got * n * sizeof(short), &err);
        if (failed("звук", err)) continue;
        for (int k = 0; k < 16; k++) {
            err = NULL;
            int ev = sp_next(sp, &err);
            if (failed("событие", err) || ev < 0 || ev > 9 || ev == 0 || ev == 4 || ev == 7 || ev == 9) break;
            if (ev != 2 && ev != 5) continue;
            err = NULL;
            const char *ph = sp_phrase(sp, &err);
            failed("фраза", err);
            long long t = now_ms();
            const char *name = ph ? ph : "";
            int slot = -1, oldest = 0;
            for (int i = 0; i < 8; i++) {
                if (strncmp(last_ph[i], name, sizeof last_ph[i] - 1) == 0) { slot = i; break; }
                if (last_t[i] < last_t[oldest]) oldest = i;
            }
            if (slot >= 0 && t - last_t[slot] < 1200) continue; /* одно слово — одно срабатывание */
            if (slot < 0) {
                slot = oldest;
                strncpy(last_ph[slot], name, sizeof last_ph[slot] - 1);
                last_ph[slot][sizeof last_ph[slot] - 1] = 0;
            }
            last_t[slot] = t;
            printf("HIT %s\n", name);
        }
    }
    return 0;
}
