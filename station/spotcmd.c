/*
 * spotcmd — встроенный распознаватель коротких команд Станции («стоп», «хватит», «громче», «тише»…)
 * отдельным процессом для jarvisd.
 *
 * Читает со stdin звук: моно, 16 кГц, s16le (тот же обработанный микрофон, что идёт в jarvisd).
 * С JARVIS_SPOT_CH3=1 — три чередующихся канала, как у штатной Алисы: основной vqe_0, шумоподавитель
 * фона BNR и синхронный сырой главный микрофон. Модель получает каждый канал своего типа:
 * 0 — основной, 3 — BNR (bnr-channel в flags.txt), 4 — сырой (freq-filter-audio-channel raw-mic).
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
#include <dirent.h>
#include <dlfcn.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <time.h>
#include <unistd.h>

#define LIBS "/system/vendor/quasar/libs"
#define MODEL "/system/vendor/quasar/spotter_models/command"
#define SPOTTER_JSON "/data/quasar/data/spotter.json"
#define TYPES 6
#define MAXCH 16

typedef void *P;
static P (*conf_read)(const char *, P *);
static int (*conf_rate)(P, P *);
static long (*conf_chans)(P, long, P *);
static P (*sp_create)(P, int, int, const int *, bool, P *);
static P (*sp_create_legacy)(P, int, int, const int *, P *, P, bool);
static void (*sp_submit)(P, const void *, size_t, P *);
static int (*sp_next)(P, P *);
static const char *(*sp_phrase)(P, P *);
static void (*sp_reset_timings)(P, P *);
static void (*sp_destroy)(P);
static const char *(*err_msg)(P);
static void (*err_free)(P);

static const char *err_text(P err) {
    if (!err) return NULL;
    if (err_msg) return err_msg(err);
    const char *s = (const char *)err;
    return *s ? s : NULL;
}

static void release_err(P err) {
    if (!err) return;
    if (err_free) err_free(err);
    else if (!err_msg) free(err);
}

static void print_err_line(const char *what, P err) {
    const char *m = err_text(err);
    const char *s = m && *m ? m : "?";
    size_t len = strlen(s);
    while (len > 0 && (s[len - 1] == '\n' || s[len - 1] == '\r')) len--;
    fprintf(stderr, "spotcmd: %s: %.*s\n", what, (int)len, s);
}

static int failed(const char *what, P err) {
    if (!err) return 0;
    print_err_line(what, err);
    release_err(err);
    return 1;
}

/* Предупреждение без отказа: старый ABI (без spotter_error_get_message) возвращает
 * в *err строку с WARN (например, deprecated-ключи flags.txt), даже когда модель открылась. */
static void warn_err(const char *what, P err) {
    if (!err) return;
    print_err_line(what, err);
    release_err(err);
}

/* Ошибка открытия модели: путь и имена файлов в папке — по ним видно устройство модели
 * на незнакомой прошивке (обычная flags.txt или составная multiflags.txt из частей). */
static void failed_model(const char *model, P err) {
    const char *m = err_text(err);
    const char *s = m && *m ? m : "(библиотека не дала текст ошибки)";
    size_t len = strlen(s);
    while (len > 0 && (s[len - 1] == '\n' || s[len - 1] == '\r')) len--;
    fprintf(stderr, "spotcmd: модель %s: %.*s; файлы:", model, (int)len, s);
    DIR *d = opendir(model);
    int shown = 0;
    if (d) {
        struct dirent *e;
        while ((e = readdir(d)) && shown < 12) {
            if (e->d_name[0] == '.') continue;
            fprintf(stderr, " %s", e->d_name);
            shown++;
        }
        closedir(d);
    }
    fprintf(stderr, shown ? "\n" : " (нет)\n");
    release_err(err);
}

/* Новые библиотеки (с spotter_error_get_message) принимают (..., bool, SpotterError **).
 * Старые (libyandex_evil.so / libyandex_spotter.so без spotter_error_*) — (..., char **err, void *, bool). */
static P create_spotter(P conf, int n, const int *types, P *err) {
    *err = NULL;
    if (err_msg) return sp_create(conf, 16000, n, types, false, err);
    return sp_create_legacy(conf, 16000, n, types, err, NULL, false);
}

/* Где прошивки держат библиотеки Quasar. На Мини 3 Про и Станции 3 раскладка другая:
 * libtflite.so может не быть, а spotter_* лежат не в libyandex_evil.so. */
static const char *const LIB_DIRS[] = {
    LIBS, "/system/vendor/quasar/lib", "/system/vendor/lib64", "/system/vendor/lib",
    "/system/lib64", "/system/lib", "/usr/lib", NULL,
};

static void *open_in(const char *dir, const char *name, char *used, size_t cap) {
    char p[512];
    snprintf(p, sizeof(p), "%s/%s", dir, name);
    if (access(p, R_OK) != 0) return NULL;
    void *lib = dlopen(p, RTLD_NOW | RTLD_GLOBAL);
    if (lib && used) snprintf(used, cap, "%s", p);
    return lib;
}

/* Зависимость грузим глобально заранее: сама библиотека spotter её не найдёт. */
static void preload(const char *name) {
    const char *env = getenv("JARVIS_QUASAR_LIBS");
    if (env && *env && open_in(env, name, NULL, 0)) return;
    for (int i = 0; LIB_DIRS[i]; i++)
        if (open_in(LIB_DIRS[i], name, NULL, 0)) return;
}

static void *with_spotter(void *lib) {
    if (lib && dlsym(lib, "spotter_conf_read")) return lib;
    if (lib) dlclose(lib);
    return NULL;
}

static int interesting(const char *name) {
    return strstr(name, "spot") || strstr(name, "evil") || strstr(name, "kws") || strstr(name, "tflite") ||
           strstr(name, "voice") || strstr(name, "vqe");
}

/* Ищет библиотеку со spotter_*: сначала обычное имя, потом похожие .so в папках Quasar. */
static void *open_spotter(char *used, size_t cap) {
    const char *env = getenv("JARVIS_SPOTTER_LIB");
    if (env && *env) {
        void *lib = with_spotter(dlopen(env, RTLD_NOW | RTLD_GLOBAL));
        if (lib) {
            snprintf(used, cap, "%s", env);
            return lib;
        }
    }
    for (int i = 0; LIB_DIRS[i]; i++) {
        void *lib = with_spotter(open_in(LIB_DIRS[i], "libyandex_evil.so", used, cap));
        if (lib) return lib;
    }
    for (int i = 0; i < 2; i++) {
        DIR *d = opendir(LIB_DIRS[i]);
        if (!d) continue;
        struct dirent *e;
        while ((e = readdir(d))) {
            size_t n = strlen(e->d_name);
            if (n < 4 || strcmp(e->d_name + n - 3, ".so") != 0 || !interesting(e->d_name)) continue;
            void *lib = with_spotter(open_in(LIB_DIRS[i], e->d_name, used, cap));
            if (lib) {
                closedir(d);
                return lib;
            }
        }
        closedir(d);
    }
    return NULL;
}

/* Для отчёта: какие похожие библиотеки вообще есть в прошивке. */
static void list_candidates(void) {
    fprintf(stderr, "spotcmd: нет библиотеки со spotter_*; в прошивке:");
    int shown = 0;
    for (int i = 0; LIB_DIRS[i] && shown < 12; i++) {
        DIR *d = opendir(LIB_DIRS[i]);
        if (!d) continue;
        struct dirent *e;
        while ((e = readdir(d)) && shown < 12) {
            if (strstr(e->d_name, ".so") && interesting(e->d_name)) {
                fprintf(stderr, " %s/%s", LIB_DIRS[i], e->d_name);
                shown++;
            }
        }
        closedir(d);
    }
    fprintf(stderr, shown ? "\n" : " ничего похожего\n");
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
                        snprintf(probe, sizeof(probe), "%s/multiflags.txt", out);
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
    preload("libiconv.so");
    preload("libtflite.so");
    char used[512] = "";
    void *lib = open_spotter(used, sizeof(used));
    if (!lib) {
        list_candidates();
        return 2;
    }
    if (strcmp(used, LIBS "/libyandex_evil.so") != 0) fprintf(stderr, "spotcmd: библиотека %s\n", used);
    SYM(conf_read, "spotter_conf_read");
    SYM(conf_rate, "spotter_conf_native_sample_rate");
    SYM(conf_chans, "spotter_conf_get_required_channel_count");
    SYM(sp_create, "spotter_create_multichannel");
    *(void **)&sp_create_legacy = (void *)sp_create;
    SYM(sp_submit, "spotter_submit_raw_data");
    SYM(sp_next, "spotter_get_next_event");
    SYM(sp_phrase, "spotter_get_current_phrase");
    /* Older Station firmware exports the recognizer API without these diagnostic
     * helpers. failed() already handles their absence; do not disable recognition. */
    *(void **)&err_msg = dlsym(lib, "spotter_error_get_message");
    *(void **)&err_free = dlsym(lib, "spotter_error_free");
    *(void **)&sp_reset_timings = dlsym(lib, "spotter_reset_timings");
    /* Ограничиваем обход утечки конкретной библиотекой, независимо от каталога прошивки. */
    const char *base = strrchr(used, '/');
    if (strcmp(base ? base + 1 : used, "libyandex_spotter.so") == 0)
        *(void **)&sp_destroy = dlsym(lib, "spotter_destroy");

    P err = NULL;
    P conf = conf_read(model, &err);
    if (conf) {
        warn_err("модель", err);
    } else {
        failed_model(model, err);
    }
    if (!conf && argc <= 1 && strcmp(model, MODEL) != 0) {
        model = MODEL;
        err = NULL;
        conf = conf_read(model, &err);
        if (conf) {
            warn_err("модель", err);
        } else {
            failed_model(model, err);
        }
    }
    /* Код 3 — модель не подошла библиотеке: ядро попробует следующую. */
    if (!conf) return 3;
    err = NULL;
    int rate = conf_rate(conf, &err);
    failed("частота", err);

    /* Моно: обработанным микрофоном заполняем все каналы модели. Три канала: каждому типу — свой. */
    const char *ch3_env = getenv("JARVIS_SPOT_CH3");
    int ch3 = ch3_env && strcmp(ch3_env, "1") == 0;
    int in_ch = ch3 ? 3 : 1;
    int types[MAXCH], src[MAXCH], n = 0;
    for (int t = 0; t < TYPES; t++) {
        err = NULL;
        long c = conf_chans(conf, t, &err);
        if (failed("каналы", err)) continue;
        for (long i = 0; i < c && c < 8 && n < MAXCH; i++) {
            src[n] = !ch3 ? 0 : t == 3 ? 1 : t == 4 ? 2 : 0;
            types[n++] = t;
        }
    }
    if (n == 0) {
        src[n] = 0;
        types[n++] = 0;
    }
    P sp = create_spotter(conf, n, types, &err);
    if (sp) {
        warn_err("создание", err);
    } else {
        if (err) failed("создание", err);
        else fprintf(stderr, "spotcmd: создание: ?\n");
        return 4;
    }
    fprintf(stderr, "spotcmd: готов (%s, %d Гц, каналов %d, на входе %d)\n", model, rate, n, in_ch);

    short in[160 * 3], out[160 * MAXCH];
    /* Пауза 1,2 с — для одного и того же слова. Разные слова проходят: у модели «громче» порог
     * втрое ниже «тише», и ложное «громче» в начале «тише» не должно глушить само «тише». */
    char last_ph[8][32] = {{0}};
    long long last_t[8] = {0};
    long long prev_in = 0;
    /* На Миди libyandex_spotter удерживает около 45 МиБ за час даже на тишине.
     * Ограничиваем время жизни детектора по объёму звука на канал. Ждём паузу
     * в основном канале, но не дольше 30 с при постоянном фоновом шуме. */
    const size_t renew_after = 16000 * 300, max_wait = 16000 * 30;
    size_t samples = 0, quiet = 0;
    for (;;) {
        size_t got = fread(in, sizeof(short) * in_ch, 160, stdin);
        if (got == 0) break;
        long long t_now = now_ms();
        if (prev_in != 0 && t_now - prev_in > 2000 && sp_reset_timings) {
            err = NULL;
            sp_reset_timings(sp, &err);
            release_err(err);
        }
        prev_in = t_now;
        for (size_t i = 0; i < got; i++)
            for (int c = 0; c < n; c++) out[i * n + c] = in[i * in_ch + src[c]];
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
        if (sp_destroy && (samples += got) >= renew_after) {
            for (size_t i = 0; i < got; i++)
                quiet = abs(in[i * in_ch]) < 256 ? quiet + 1 : 0;
            if (quiet < 16000 / 2 && samples < renew_after + max_wait) continue;

            /* Сначала создаём замену. При ошибке продолжаем на старом
             * детекторе и повторяем через 30 с. Дедупликация фраз сохраняется. */
            P next = create_spotter(conf, n, types, &err);
            quiet = 0;
            if (next) {
                warn_err("обновление", err);
            } else {
                if (err) failed("обновление", err);
                else fprintf(stderr, "spotcmd: обновление: ?\n");
                samples = renew_after - max_wait;
                continue;
            }
            sp_destroy(sp);
            sp = next;
            samples = 0;
        }
    }
    return 0;
}
