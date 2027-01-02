/*
 * jarvis_vqe — автономный процесс захвата ALSA и шумоподавления/AEC (VQE) для Станции
 * в режиме без штатной Алисы (no-alice).
 *
 * Динамически загружает библиотеку VQE прошивки и libasound.so.2.
 * --raw-only обходит загрузку VQE целиком, в том числе при сбое внутри самой библиотеки.
 * Захватывает многоканальный поток (4 микрофона + 2 loopback-канала на Lite 1),
 * прогоняет через YandexVqe и рассылает по Unix DGRAM сокетам:
 *   - очищенный канал vqe_0 (kind=6, idx=0, 16 кГц mono s16le) -> --mic-sock
 *   - сырой микрофон raw_mic (kind=1, idx=0, 16 кГц mono s16le) -> --raw-sock
 *   - три канала, как у детектора слова штатной Алисы (16 кГц, s16le, кадры по 160 отсчётов,
 *     чередуются): основной vqe_0 (kind=6), шумоподавитель фона BNR (kind=8) и синхронный сырой
 *     главный микрофон (kind=2) -> --multi-sock. В резервном режиме второй канал
 *     содержит выделенную для детектора тихую речь с ограниченным усилением.
 * Управляющий DGRAM-сокет (--ctl-sock):
 *   VOL <0..10>, ASR <0|1>, MUTE <0|1>, STATUS, LOOPBACK_TEST.
 *
 * Внешний микрофонный тракт: --input-fifo <путь> (JARVIS_VQE_INPUT) — основной канал 16 кГц,
 * mono, s16le пишет в FIFO другой процесс, который уже обработал микрофоны (диаграмма и AEC
 * стокового ПО платы; библиотек VQE Яндекса на ней нет — например, порт на другом SoC).
 * ALSA и VQE при этом не открываются. Для такого тракта: --gain-db <дБ> — фиксированное
 * усиление, --hpf — срез нижних частот 300 Гц, --dump <файл> — диагностический отвод основного
 * канала; в переменных окружения — JARVIS_VQE_GAIN_DB, JARVIS_VQE_HPF.
 * Запись доступна только с --input-fifo, по явному --dump и в новый файл.
 */
#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <signal.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define QUASAR_LIBS "/system/vendor/quasar/libs/"
#define DEFAULT_PRESET "auto"
#define DEFAULT_DEVICE "multi_capture"
#define DEFAULT_MODELS "/system/vendor/quasar/vqe_models"
#define DEFAULT_MIC_SOCK "/tmp/jarvisd/mic.sock"
#define DEFAULT_RAW_SOCK "/tmp/jarvisd/raw_mic.sock"
#define DEFAULT_CTL_SOCK "/tmp/jarvisd/vqe.ctl"
#define DEFAULT_MULTI_SOCK "/tmp/jarvisd/multi.sock"
#define DEFAULT_REF_SOCK "/tmp/jarvisd/ref.sock"
/* Музыка, голос и сигнал поверх них: каждый процесс присылает свой звук. */
#define REF_SOURCES 4u
#define REF_RING_CAP 32768u
#define REF_RING_MASK (REF_RING_CAP - 1u)
#define REF_MAX_BACKLOG 24000u
#define PRESET_OVERRIDE_FILE "/data/opt/jarvisd/vqe-preset"
#define QUASAR_CFG "/system/vendor/quasar/quasar.cfg"

/* Минимальные константы и объявления ALSA PCM (без зависимости от target-заголовков). */
typedef struct _snd_pcm snd_pcm_t;
typedef struct _snd_pcm_hw_params snd_pcm_hw_params_t;
typedef unsigned long snd_pcm_uframes_t;
typedef long snd_pcm_sframes_t;

enum {
    ALSA_STREAM_CAPTURE = 1,
    ALSA_ACCESS_RW_INTERLEAVED = 3,
    ALSA_FORMAT_S16_LE = 2,
    ALSA_FORMAT_S32_LE = 10
};

typedef struct {
    const char *key;
    const char *val;
} vqe_kv_t;

/* Функции libyandex_evil.so (ARMv7 hard-float C ABI). */
static void *(*vqe_cfg_preset)(const char *, void **);
static void *(*vqe_cfg_json_preset)(const char *, const char *, void **);
static void (*vqe_cfg_free)(void *);
static uint32_t (*vqe_cfg_mics)(void *);
static int32_t (*vqe_cfg_speakers)(void *);
static uint32_t (*vqe_cfg_in_rate)(void *);
static uint32_t (*vqe_cfg_out_rate)(void *);
static int32_t (*vqe_cfg_in_chunk)(void *);

typedef enum {
    VQE_ABI_5 = 0,      /* (cfg, models_dir, n_kv, kv, &vqe) — 2025+ libyandex_evil.so */
    VQE_ABI_2 = 1,      /* (cfg, &vqe) — legacy libyandex_vqe.so without models_dir/kv */
    VQE_ABI_4 = 2,      /* (cfg, n_kv, kv, &vqe) — legacy kv-only (0/NULL covers both arg orders) */
    VQE_ABI_3_STR = 3,  /* (cfg, models_dir, &vqe) — models_dir without kv */
    VQE_ABI_3_NULL = 4, /* (cfg, NULL, &vqe) — nullable arg without kv */
    VQE_ABI_COUNT = 5
} vqe_create_abi_t;

static void *vqe_create_raw;

static const char *vqe_abi_name(vqe_create_abi_t abi) {
    switch (abi) {
        case VQE_ABI_5: return "v5";
        case VQE_ABI_2: return "v2";
        case VQE_ABI_4: return "v4";
        case VQE_ABI_3_STR: return "v3-str";
        case VQE_ABI_3_NULL: return "v3-null";
        default: return "unknown";
    }
}

static void *call_vqe_create(vqe_create_abi_t abi, void *cfg, const char *mdir,
                             size_t n_kv, const vqe_kv_t *kv, void **out_vqe) {
    switch (abi) {
        case VQE_ABI_5: {
            void *(*fn)(void *, const char *, size_t, const vqe_kv_t *, void **);
            *(void **)&fn = vqe_create_raw;
            return fn(cfg, mdir, n_kv, kv, out_vqe);
        }
        case VQE_ABI_2: {
            void *(*fn)(void *, void **);
            *(void **)&fn = vqe_create_raw;
            return fn(cfg, out_vqe);
        }
        case VQE_ABI_4: {
            void *(*fn)(void *, size_t, const vqe_kv_t *, void **);
            *(void **)&fn = vqe_create_raw;
            return fn(cfg, (size_t)0, (const vqe_kv_t *)NULL, out_vqe);
        }
        case VQE_ABI_3_STR: {
            void *(*fn)(void *, const char *, void **);
            *(void **)&fn = vqe_create_raw;
            return fn(cfg, mdir, out_vqe);
        }
        case VQE_ABI_3_NULL: {
            void *(*fn)(void *, const char *, void **);
            *(void **)&fn = vqe_create_raw;
            return fn(cfg, NULL, out_vqe);
        }
        default:
            return NULL;
    }
}
static void (*vqe_free)(void *);
static void *(*vqe_process)(void *, const float *, size_t, const float *, size_t);
static void *(*vqe_get_out)(void *, unsigned int, unsigned int, const float **, size_t *);
static void *(*vqe_get_doa)(void *, int32_t *);
static void *(*vqe_get_zone)(void *, uint32_t *);
static void *(*vqe_get_omni)(void *, uint32_t *);
static void *(*vqe_get_health)(void *, const float **, size_t *);
static void *(*vqe_get_shift)(void *, uint8_t[3], int32_t[3]);
static void *(*vqe_set_asr)(void *, uint8_t);
static void *(*vqe_set_vol)(void *, int32_t);
static void *(*vqe_is_degraded)(void *, uint8_t *);
static const char *(*vqe_err_msg)(void *);
static void (*vqe_err_free)(void *);

/* Опциональный анализатор loopback. */
static void *(*lb_create)(void **, const float *);
static void (*lb_free)(void *);
static void *(*lb_add)(void *, unsigned int, const float *, size_t);
static void *(*lb_process)(void *, void **);

/* Функции libasound.so.2. */
static int (*alsa_open)(snd_pcm_t **, const char *, int, int);
static int (*alsa_nonblock)(snd_pcm_t *, int);
static int (*alsa_close)(snd_pcm_t *);
static int (*alsa_hw_malloc)(snd_pcm_hw_params_t **);
static void (*alsa_hw_free)(snd_pcm_hw_params_t *);
static int (*alsa_hw_any)(snd_pcm_t *, snd_pcm_hw_params_t *);
static int (*alsa_hw_set_access)(snd_pcm_t *, snd_pcm_hw_params_t *, int);
static int (*alsa_hw_set_format)(snd_pcm_t *, snd_pcm_hw_params_t *, int);
static int (*alsa_hw_set_rate_near)(snd_pcm_t *, snd_pcm_hw_params_t *, unsigned int *, int *);
static int (*alsa_hw_set_channels)(snd_pcm_t *, snd_pcm_hw_params_t *, unsigned int);
static int (*alsa_hw_set_period_near)(snd_pcm_t *, snd_pcm_hw_params_t *, snd_pcm_uframes_t *, int *);
static int (*alsa_hw_set_buf_near)(snd_pcm_t *, snd_pcm_hw_params_t *, snd_pcm_uframes_t *);
static int (*alsa_hw)(snd_pcm_t *, snd_pcm_hw_params_t *);
static int (*alsa_prepare)(snd_pcm_t *);
static snd_pcm_sframes_t (*alsa_readi)(snd_pcm_t *, void *, snd_pcm_uframes_t);
static int (*alsa_recover)(snd_pcm_t *, int, int);
static const char *(*alsa_strerror)(int);

static volatile sig_atomic_t g_running = 1;

static void on_signal(int sig) {
    (void)sig;
    g_running = 0;
}

static void log_vqe_err(const char *what, void *err) {
    if (!err) return;
    const char *m = vqe_err_msg ? vqe_err_msg(err) : NULL;
    fprintf(stderr, "jarvis-vqe: %s: %s\n", what, m ? m : "?");
    if (vqe_err_free) vqe_err_free(err);
}

#define LOAD_SYM(lib, var, name)                                        \
    do {                                                                \
        *(void **)&(var) = dlsym((lib), (name));                        \
        if (!(var)) {                                                   \
            fprintf(stderr, "jarvis-vqe: нет символа %s\n", (name));    \
            return -1;                                                  \
        }                                                               \
    } while (0)

static const char *const LIB_DIRS[] = {
    "/system/vendor/quasar/libs",
    "/system/vendor/quasar/lib",
    "/system/vendor/lib64",
    "/system/vendor/lib",
    "/system/lib64",
    "/system/lib",
    "/usr/lib",
    NULL,
};

static void *open_lib_in(const char *dir, const char *name, char *used, size_t cap) {
    if (!dir || !*dir) return NULL;
    char p[512];
    snprintf(p, sizeof(p), "%s/%s", dir, name);
    if (access(p, R_OK) != 0) return NULL;
    void *lib = dlopen(p, RTLD_NOW | RTLD_GLOBAL);
    if (lib && used && cap > 0) snprintf(used, cap, "%s", p);
    return lib;
}

static void preload_lib(const char *name) {
    const char *env = getenv("JARVIS_QUASAR_LIBS");
    if (env && *env && open_lib_in(env, name, NULL, 0)) return;
    for (int i = 0; LIB_DIRS[i]; i++) {
        if (open_lib_in(LIB_DIRS[i], name, NULL, 0)) return;
    }
}

static void *with_vqe_api(void *lib) {
    if (lib && dlsym(lib, "YandexVqeC_Create")) return lib;
    if (lib) dlclose(lib);
    return NULL;
}

static int interesting_vqe_so(const char *name) {
    return strstr(name, "evil") || strstr(name, "vqe") || strstr(name, "spot") ||
           strstr(name, "voice");
}

static int file_contains_symbol(const char *path, const char *needle) {
    FILE *f = fopen(path, "rb");
    if (!f) return 0;
    size_t nlen = strlen(needle);
    char buf[65536];
    size_t carry = 0;
    int found = 0;
    while (!found) {
        size_t rd = fread(buf + carry, 1, sizeof(buf) - carry, f);
        size_t total = carry + rd;
        if (total < nlen) break;
        for (size_t i = 0; i + nlen <= total; i++) {
            if (memcmp(buf + i, needle, nlen) == 0) {
                found = 1;
                break;
            }
        }
        if (found || rd == 0) break;
        carry = nlen > 1 ? nlen - 1 : 0;
        if (carry > 0) memmove(buf, buf + total - carry, carry);
    }
    fclose(f);
    return found;
}

static void *scan_vqe_dir(const char *dir, char *used, size_t cap) {
    if (!dir || !*dir) return NULL;
    DIR *d = opendir(dir);
    if (!d) return NULL;
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        size_t n = strlen(e->d_name);
        const char *suffix = strstr(e->d_name, ".so");
        if (n < 4 || !suffix || (suffix[3] && suffix[3] != '.') || !interesting_vqe_so(e->d_name)) {
            continue;
        }
        char full[512];
        snprintf(full, sizeof(full), "%s/%s", dir, e->d_name);
        if (!file_contains_symbol(full, "YandexVqeC_Create")) {
            continue;
        }
        void *lib = with_vqe_api(open_lib_in(dir, e->d_name, used, cap));
        if (lib) {
            closedir(d);
            return lib;
        }
    }
    closedir(d);
    return NULL;
}

static void list_vqe_candidates(void) {
    fprintf(stderr, "jarvis-vqe: библиотека VQE не найдена; в прошивке:");
    int shown = 0;
    const char *scan_dirs[3] = { getenv("JARVIS_QUASAR_LIBS"), LIB_DIRS[0], LIB_DIRS[1] };
    for (int i = 0; i < 3 && shown < 12; i++) {
        const char *dir = scan_dirs[i];
        if (!dir || !*dir) continue;
        if (i == 1 && scan_dirs[0] && strcmp(scan_dirs[0], dir) == 0) continue;
        DIR *d = opendir(dir);
        if (!d) continue;
        struct dirent *e;
        while ((e = readdir(d)) != NULL && shown < 12) {
            if (strstr(e->d_name, ".so")) {
                fprintf(stderr, " %s/%s", dir, e->d_name);
                shown++;
            }
        }
        closedir(d);
    }
    fprintf(stderr, "%s\n", shown ? "" : " (каталоги недоступны или пусты)");
}

static int load_vqe_libs(void) {
    preload_lib("libiconv.so");
    preload_lib("libtflite.so");

    char used[512] = "";
    void *lib = NULL;
    const char *evil_override = getenv("JARVIS_EVIL_LIB");
    if (evil_override && *evil_override) {
        lib = with_vqe_api(dlopen(evil_override, RTLD_NOW | RTLD_GLOBAL));
        if (!lib) {
            const char *err = dlerror();
            fprintf(stderr, "jarvis-vqe: %s: %s\n", evil_override, err ? err : "нет YandexVqeC_Create");
            return -1;
        }
        snprintf(used, sizeof(used), "%s", evil_override);
    } else {
        const char *env_dir = getenv("JARVIS_QUASAR_LIBS");
        for (int i = -1; !lib && (i < 0 || LIB_DIRS[i]); i++) {
            const char *dir = i < 0 ? env_dir : LIB_DIRS[i];
            lib = with_vqe_api(open_lib_in(dir, "libyandex_evil.so", used, sizeof(used)));
            if (!lib) lib = with_vqe_api(open_lib_in(dir, "libyandex_vqe.so", used, sizeof(used)));
        }
        if (!lib && env_dir && *env_dir) {
            lib = scan_vqe_dir(env_dir, used, sizeof(used));
        }
        for (int i = 0; !lib && i < 4 && LIB_DIRS[i]; i++) {
            lib = scan_vqe_dir(LIB_DIRS[i], used, sizeof(used));
        }
        if (!lib) {
            const char *err = dlerror();
            if (err && *err) {
                fprintf(stderr, "jarvis-vqe: dlopen VQE: %s\n", err);
            }
            list_vqe_candidates();
            return -1;
        }
        if (strcmp(used, QUASAR_LIBS "libyandex_evil.so") != 0) {
            fprintf(stderr, "jarvis-vqe: библиотека %s\n", used);
        }
    }

    LOAD_SYM(lib, vqe_cfg_preset, "YandexVqeC_Config_CreateFromPreset");
    LOAD_SYM(lib, vqe_cfg_free, "YandexVqeC_Config_Free");
    LOAD_SYM(lib, vqe_cfg_mics, "YandexVqeC_Config_GetMicsCount");
    LOAD_SYM(lib, vqe_cfg_speakers, "YandexVqeC_Config_GetSpeakersCount");
    LOAD_SYM(lib, vqe_cfg_in_rate, "YandexVqeC_Config_GetInputSamplingRate");
    LOAD_SYM(lib, vqe_cfg_out_rate, "YandexVqeC_Config_GetOutputSamplingRate");
    LOAD_SYM(lib, vqe_cfg_in_chunk, "YandexVqeC_Config_GetInputChunkSize");
    vqe_create_raw = dlsym(lib, "YandexVqeC_Create");
    if (!vqe_create_raw) {
        fprintf(stderr, "jarvis-vqe: нет символа %s\n", "YandexVqeC_Create");
        return -1;
    }
    LOAD_SYM(lib, vqe_free, "YandexVqeC_Free");
    LOAD_SYM(lib, vqe_process, "YandexVqeC_Process");
    LOAD_SYM(lib, vqe_get_out, "YandexVqeC_GetOutputChannelData");
    *(void **)&vqe_err_msg = dlsym(lib, "YandexVqeC_Error_GetMessage");
    LOAD_SYM(lib, vqe_err_free, "YandexVqeC_Error_Free");

    *(void **)&vqe_cfg_json_preset = dlsym(lib, "YandexVqeC_Config_CreateFromJsonPreset");
    *(void **)&vqe_get_doa = dlsym(lib, "YandexVqeC_GetDoa");
    *(void **)&vqe_get_zone = dlsym(lib, "YandexVqeC_GetCurrentActiveZone");
    *(void **)&vqe_get_omni = dlsym(lib, "YandexVqeC_GetOmniMicIndex");
    *(void **)&vqe_get_health = dlsym(lib, "YandexVqeC_GetMicHealthConfidences");
    *(void **)&vqe_get_shift = dlsym(lib, "YandexVqeC_GetMicSpeakShift");
    *(void **)&vqe_set_asr = dlsym(lib, "YandexVqeC_SetASRMode");
    *(void **)&vqe_set_vol = dlsym(lib, "YandexVqeC_SetSpeakerVolume");
    *(void **)&vqe_is_degraded = dlsym(lib, "YandexVqeC_IsDegradationModeEnabled");

    *(void **)&lb_create = dlsym(lib, "YandexVqeC_LoopbackSineAnalyzer_Create");
    *(void **)&lb_free = dlsym(lib, "YandexVqeC_LoopbackSineAnalyzer_Free");
    *(void **)&lb_add = dlsym(lib, "YandexVqeC_LoopbackSineAnalyzer_AddChannelData");
    *(void **)&lb_process = dlsym(lib, "YandexVqeC_LoopbackSineAnalyzer_Process");
    return 0;
}

static int load_alsa_lib(void) {
    void *lib = dlopen("libasound.so.2", RTLD_NOW | RTLD_LOCAL);
    if (!lib) lib = dlopen("libasound.so", RTLD_NOW | RTLD_LOCAL);
    if (!lib) {
        const char *dir = getenv("JARVIS_QUASAR_LIBS");
        if (dir && *dir) {
            char p[512];
            snprintf(p, sizeof(p), "%s/libasound.so.2", dir);
            lib = dlopen(p, RTLD_NOW | RTLD_LOCAL);
            if (!lib) {
                snprintf(p, sizeof(p), "%s/libasound.so", dir);
                lib = dlopen(p, RTLD_NOW | RTLD_LOCAL);
            }
        }
    }
    for (int i = 0; !lib && LIB_DIRS[i]; i++) {
        char p[512];
        snprintf(p, sizeof(p), "%s/libasound.so.2", LIB_DIRS[i]);
        if (access(p, R_OK) == 0) lib = dlopen(p, RTLD_NOW | RTLD_LOCAL);
        if (!lib) {
            snprintf(p, sizeof(p), "%s/libasound.so", LIB_DIRS[i]);
            if (access(p, R_OK) == 0) lib = dlopen(p, RTLD_NOW | RTLD_LOCAL);
        }
    }
    if (!lib) {
        fprintf(stderr, "jarvis-vqe: dlopen libasound: %s\n", dlerror());
        return -1;
    }
    LOAD_SYM(lib, alsa_open, "snd_pcm_open");
    *(void **)&alsa_nonblock = dlsym(lib, "snd_pcm_nonblock");
    LOAD_SYM(lib, alsa_close, "snd_pcm_close");
    LOAD_SYM(lib, alsa_hw_malloc, "snd_pcm_hw_params_malloc");
    LOAD_SYM(lib, alsa_hw_free, "snd_pcm_hw_params_free");
    LOAD_SYM(lib, alsa_hw_any, "snd_pcm_hw_params_any");
    LOAD_SYM(lib, alsa_hw_set_access, "snd_pcm_hw_params_set_access");
    LOAD_SYM(lib, alsa_hw_set_format, "snd_pcm_hw_params_set_format");
    LOAD_SYM(lib, alsa_hw_set_rate_near, "snd_pcm_hw_params_set_rate_near");
    LOAD_SYM(lib, alsa_hw_set_channels, "snd_pcm_hw_params_set_channels");
    LOAD_SYM(lib, alsa_hw_set_period_near, "snd_pcm_hw_params_set_period_size_near");
    LOAD_SYM(lib, alsa_hw_set_buf_near, "snd_pcm_hw_params_set_buffer_size_near");
    LOAD_SYM(lib, alsa_hw, "snd_pcm_hw_params");
    LOAD_SYM(lib, alsa_prepare, "snd_pcm_prepare");
    LOAD_SYM(lib, alsa_readi, "snd_pcm_readi");
    LOAD_SYM(lib, alsa_recover, "snd_pcm_recover");
    LOAD_SYM(lib, alsa_strerror, "snd_strerror");
    return 0;
}

static int open_dgram_dest(const char *path, struct sockaddr_un *out, socklen_t *out_len) {
    if (!path || !*path || strlen(path) >= sizeof(out->sun_path)) return -1;
    memset(out, 0, sizeof(*out));
    out->sun_family = AF_UNIX;
    strcpy(out->sun_path, path);
    *out_len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(path) + 1);
    return socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
}

static int open_ctl_socket(const char *path) {
    if (!path || !*path || strlen(path) >= sizeof(((struct sockaddr_un *)0)->sun_path)) return -1;
    unlink(path);
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) return -1;
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, path);
    socklen_t len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(path) + 1);
    if (bind(fd, (struct sockaddr *)&addr, len) != 0) {
        fprintf(stderr, "jarvis-vqe: bind %s: %s\n", path, strerror(errno));
        close(fd);
        return -1;
    }
    chmod(path, 0660);
    return fd;
}

static int open_ref_socket(const char *path) {
    if (!path || !*path || strlen(path) >= sizeof(((struct sockaddr_un *)0)->sun_path)) return -1;
    unlink(path);
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) return -1;
    int rcvbuf = 262144;
    setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof(rcvbuf));
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, path);
    int passcred = 1; /* Linux подпишет пакеты номером процесса-отправителя */
    setsockopt(fd, SOL_SOCKET, SO_PASSCRED, &passcred, sizeof(passcred));
    socklen_t len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(path) + 1);
    if (bind(fd, (struct sockaddr *)&addr, len) != 0) {
        fprintf(stderr, "jarvis-vqe: bind ref %s: %s\n", path, strerror(errno));
        close(fd);
        return -1;
    }
    chmod(path, 0666);
    return fd;
}

/* Файл сокета, созданный этим процессом. Чужой (его создал новый экземпляр) не удаляем:
 * иначе старый jarvis-vqe, выходя позже нового, оставит новый без vqe.ctl. */
typedef struct {
    dev_t dev;
    ino_t ino;
    int set;
} sock_id_t;

static void sock_remember(const char *path, sock_id_t *id) {
    struct stat sb;
    id->set = path && *path && stat(path, &sb) == 0;
    if (id->set) {
        id->dev = sb.st_dev;
        id->ino = sb.st_ino;
    }
}

static int sock_is_ours(const char *path, const sock_id_t *id) {
    struct stat sb;
    return id->set && stat(path, &sb) == 0 && sb.st_dev == id->dev && sb.st_ino == id->ino;
}

static void sock_close(int fd, const char *path, const sock_id_t *id) {
    if (fd < 0) return;
    close(fd);
    if (sock_is_ours(path, id)) unlink(path);
}

/* Файл сокета удалили, а процесс жив: открываем заново. Без vqe.ctl ядро считает, что
 * jarvis-vqe нет, и выключает «Алису»/«Яндекс» и проверку микрофонов. Файл другого
 * экземпляра не трогаем, чтобы два процесса не отнимали его друг у друга. */
static int sock_restore(int fd, const char *path, sock_id_t *id,
                        int (*open_fn)(const char *), const char *what) {
    struct stat sb;
    if (!path || !*path || stat(path, &sb) == 0 || errno != ENOENT) return fd;
    int nfd = open_fn(path);
    if (nfd < 0) return fd;
    if (fd >= 0) close(fd);
    sock_remember(path, id);
    fprintf(stderr, "jarvis-vqe: %s пропал, открыл заново\n", what);
    return nfd;
}

/* Очередь одного отправителя. */
typedef struct {
    float ring[REF_RING_CAP];
    size_t rd;
    size_t count;
    pid_t pid;
    uint64_t last_rx_ms;
} ref_source_t;

/* Звуки, которые колонка играет одновременно, складываются. В общей очереди они встали бы друг
 * за другом: после щелчка поверх музыки опорный звук отставал от эха до полусекунды, и до конца
 * трека вычитать его было бесполезно. */
typedef struct {
    ref_source_t src[REF_SOURCES];
    double frac;
    float prev;
    uint64_t packets;
    uint64_t last_rx_ms;
} ref_ring_t;

static uint64_t monotonic_ms(void);

static ssize_t recv_ref(int fd, int16_t *buf, size_t size, pid_t *pid) {
    union {
        struct cmsghdr align;
        char data[CMSG_SPACE(sizeof(struct ucred))];
    } control;
    struct iovec iov = {buf, size};
    struct msghdr msg;
    memset(&msg, 0, sizeof(msg));
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = &control;
    msg.msg_controllen = sizeof(control);
    ssize_t n = recvmsg(fd, &msg, MSG_DONTWAIT);
    *pid = 0;
    if (n <= 0) return n;
    const struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
    if (c && c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_CREDENTIALS) {
        struct ucred cred;
        memcpy(&cred, CMSG_DATA(c), sizeof(cred));
        *pid = cred.pid;
    }
    return n;
}

/* Очередь этого процесса, иначе свободная, иначе та, что молчит дольше всех. */
static ref_source_t *ref_source(ref_ring_t *r, pid_t pid) {
    ref_source_t *best = NULL;
    for (size_t i = 0; i < REF_SOURCES; i++) {
        ref_source_t *s = &r->src[i];
        if (s->last_rx_ms && s->pid == pid) return s;
        if (!best || (best->count && (!s->count || s->last_rx_ms < best->last_rx_ms))) best = s;
    }
    best->pid = pid;
    best->rd = 0;
    best->count = 0;
    return best;
}

static void drain_ref_sock(int fd, ref_ring_t *r) {
    if (fd < 0 || !r) return;
    int16_t buf[2048];
    const float inv16 = 1.0f / 32768.0f;
    for (int iter = 0; iter < 64; iter++) {
        pid_t pid;
        ssize_t n = recv_ref(fd, buf, sizeof(buf), &pid);
        if (n <= 0) break;
        size_t samples = (size_t)n / sizeof(int16_t);
        if (samples > sizeof(buf) / sizeof(buf[0])) samples = sizeof(buf) / sizeof(buf[0]);
        if (samples == 0) continue;
        ref_source_t *s = ref_source(r, pid);
        r->packets++;
        r->last_rx_ms = s->last_rx_ms = monotonic_ms();
        if (s->count + samples > REF_MAX_BACKLOG) {
            size_t drop = (s->count + samples) - REF_MAX_BACKLOG;
            s->rd = (s->rd + drop) & REF_RING_MASK;
            s->count -= drop;
        }
        for (size_t i = 0; i < samples; i++) {
            size_t wr = (s->rd + s->count) & REF_RING_MASK;
            s->ring[wr] = (float)buf[i] * inv16;
            s->count++;
        }
    }
}

/* Следующий отсчёт: сумма всех, кто сейчас звучит. 0 — все очереди пусты. */
static int ref_next(ref_ring_t *r, float *out, int take) {
    float sum = 0.0f;
    int any = 0;
    for (size_t i = 0; i < REF_SOURCES; i++) {
        ref_source_t *s = &r->src[i];
        if (!s->count) continue;
        sum += s->ring[s->rd];
        any = 1;
        if (take) {
            s->rd = (s->rd + 1u) & REF_RING_MASK;
            s->count--;
        }
    }
    *out = sum > 1.0f ? 1.0f : (sum < -1.0f ? -1.0f : sum);
    return any;
}

static size_t pull_ref_samples(ref_ring_t *r, float *out_mono, uint32_t frames, unsigned int out_rate) {
    if (!r || !out_mono || frames == 0) return 0;
    size_t non_empty = 0;
    if (out_rate == 48000 || out_rate == 0) {
        for (uint32_t i = 0; i < frames; i++) {
            non_empty += (size_t)ref_next(r, &r->prev, 1);
            out_mono[i] = r->prev;
        }
        r->frac = 0.0;
    } else {
        double step = 48000.0 / (double)out_rate;
        for (uint32_t i = 0; i < frames; i++) {
            float next;
            non_empty += (size_t)ref_next(r, &next, 0);
            out_mono[i] = r->prev + (next - r->prev) * (float)r->frac;
            r->frac += step;
            while (r->frac >= 1.0) {
                r->frac -= 1.0;
                ref_next(r, &r->prev, 1);
            }
        }
    }
    return non_empty;
}

/* Канал динамика с карты точнее программного звука: тот громче (он до регулятора громкости) и
 * обгоняет динамик на задержку вывода. Подставленный в паузах речи, он сбивал эхоподавление,
 * и голос колонки оставался в микрофоне. Берём его, только если карта сама ничего не отдаёт. */
#define SOFT_REF_AFTER_US 1000000u
typedef struct {
    int hw_seen;
    uint64_t alone_us;
} ref_pick_t;

static int ref_sounds(const float *pcm, uint32_t frames) {
    for (uint32_t i = 0; i < frames; i++)
        if (fabsf(pcm[i]) > 0.001f) return 1;
    return 0;
}

static int use_soft_ref(ref_pick_t *p, int hw_active, const float *soft, uint32_t frames, unsigned int rate) {
    if (hw_active) p->hw_seen = 1;
    if (p->hw_seen) return 0;
    if (p->alone_us < SOFT_REF_AFTER_US && rate && ref_sounds(soft, frames))
        p->alone_us += (uint64_t)frames * 1000000u / rate;
    return p->alone_us >= SOFT_REF_AFTER_US;
}

/* Микрофоны выключены кнопкой, а колонка звучит. Обработка слышит динамик без эха, решает, что его
 * не бывает, и после включения микрофона уже не узнаёт голос колонки: она перебивала сама себя
 * до перезапуска. Пока микрофоны молчат, звук динамика ей не показываем. */
static void hide_speaker_from_dead_mics(float *spk, size_t samples, uint64_t silent_ms) {
    if (spk && silent_ms) memset(spk, 0, samples * sizeof(*spk));
}

static int16_t f32_to_s16(float x) {
    if (x != x) return 0;
    if (x >= 1.0f) return 32767;
    if (x <= -1.0f) return -32768;
    return (int16_t)(x * 32768.0f);
}

static int send_pcm_f32(int fd, const struct sockaddr_un *dst, socklen_t dlen,
                        const float *samples, size_t n, int muted) {
    if (fd < 0 || n == 0) return 0;
    int16_t pkt[160];
    int sent_any = 0;
    for (size_t off = 0; off < n;) {
        size_t c = n - off < 160 ? n - off : 160;
        if (muted) {
            memset(pkt, 0, c * sizeof(int16_t));
        } else {
            for (size_t i = 0; i < c; i++) pkt[i] = f32_to_s16(samples[off + i]);
        }
        if (sendto(fd, pkt, c * sizeof(int16_t), MSG_DONTWAIT | MSG_NOSIGNAL,
                   (const struct sockaddr *)dst, dlen) > 0) {
            sent_any = 1;
        }
        off += c;
    }
    return sent_any;
}

static int send_pcm_s16(int fd, const struct sockaddr_un *dst, socklen_t dlen,
                        const int16_t *samples, size_t n, int muted) {
    if (fd < 0 || n == 0) return 0;
    int16_t zeros[160];
    if (muted) memset(zeros, 0, sizeof(zeros));
    int sent_any = 0;
    for (size_t off = 0; off < n;) {
        size_t c = n - off < 160 ? n - off : 160;
        const int16_t *src = muted ? zeros : (samples + off);
        if (sendto(fd, src, c * sizeof(int16_t), MSG_DONTWAIT | MSG_NOSIGNAL,
                   (const struct sockaddr *)dst, dlen) > 0) {
            sent_any = 1;
        }
        off += c;
    }
    return sent_any;
}

/* Каналы для детекторов слова Яндекса: [основной, BNR, сырой главный] кадрами по 160. */
static int send_multi_f32(int fd, const struct sockaddr_un *dst, socklen_t dlen,
                          const float *main_ch, const float *bnr, const float *sync, size_t n, int muted, int raw) {
    if (fd < 0 || n == 0) return 0;
    int16_t pkt[160 * 3 + 2];
    int sent_any = 0;
    for (size_t off = 0; off < n;) {
        size_t c = n - off < 160 ? n - off : 160;
        if (muted) {
            memset(pkt, 0, c * 3 * sizeof(int16_t));
        } else {
            for (size_t i = 0; i < c; i++) {
                pkt[i * 3] = f32_to_s16(main_ch[off + i]);
                pkt[i * 3 + 1] = f32_to_s16(bnr[off + i]);
                pkt[i * 3 + 2] = f32_to_s16(sync[off + i]);
            }
        }
        // A four-byte trailer identifies direct ALSA. Older readers ignore partial six-byte frames.
        size_t bytes = c * 3 * sizeof(int16_t);
        if (raw) {
            memcpy(&pkt[c * 3], "RAW1", 4);
            bytes += 4;
        }
        if (sendto(fd, pkt, bytes, MSG_DONTWAIT | MSG_NOSIGNAL,
                   (const struct sockaddr *)dst, dlen) > 0) {
            sent_any = 1;
        }
        off += c;
    }
    return sent_any;
}

typedef struct {
    void *vqe;
    const char *preset;
    const char *device;
    const char *reason;
    unsigned int channels, mic_channels, speaker_channels, rate, pick;
    int direct_wake;
    uint64_t silent_ms;
    uint64_t reopens;
    int volume;
    int asr_mode;
    int muted;
    int fallback_raw;
    int ref_active;
    uint64_t ref_packets;
    uint64_t frames;
    uint64_t xruns;
} vqe_state_t;

/* Restrict both names in the status reply to short hardware identifiers. */
static int valid_audio_name(const char *s) {
    if (!s || !*s || strlen(s) >= 64) return 0;
    for (const char *p = s; *p; ++p) {
        if (!isalnum((unsigned char)*p) && !strchr("_-.:=,+", *p)) return 0;
    }
    return 1;
}

static void build_status_json(const vqe_state_t *st, char *buf, size_t sz, int loopback_mode) {
    int32_t doa = 0;
    int has_doa = 0;
    uint32_t zone = 0;
    int has_zone = 0;
    uint32_t omni = 0;
    int has_omni = 0;
    uint8_t degraded = 0;
    const float *health = NULL;
    size_t health_n = 0;
    uint8_t shift_valid[3] = {0, 0, 0};
    int32_t shifts[3] = {0, 0, 0};

    if (st->vqe) {
        if (vqe_get_doa) {
            void *e = vqe_get_doa(st->vqe, &doa);
            if (!e && doa >= 0 && doa <= 360) has_doa = 1;
            else if (e && vqe_err_free) vqe_err_free(e);
        }
        if (vqe_get_zone) {
            void *e = vqe_get_zone(st->vqe, &zone);
            if (!e) has_zone = 1;
            else if (vqe_err_free) vqe_err_free(e);
        }
        if (vqe_get_omni) {
            void *e = vqe_get_omni(st->vqe, &omni);
            if (!e) has_omni = 1;
            else if (vqe_err_free) vqe_err_free(e);
        }
        if (vqe_is_degraded) {
            void *e = vqe_is_degraded(st->vqe, &degraded);
            if (e && vqe_err_free) vqe_err_free(e);
        }
        if (vqe_get_health) {
            void *e = vqe_get_health(st->vqe, &health, &health_n);
            if (e) {
                if (vqe_err_free) vqe_err_free(e);
                health = NULL;
                health_n = 0;
            }
        }
        if (vqe_get_shift) {
            void *e = vqe_get_shift(st->vqe, shift_valid, shifts);
            if (e) {
                if (vqe_err_free) vqe_err_free(e);
                memset(shift_valid, 0, sizeof(shift_valid));
            }
        }
    }

    char health_s[128] = "[]";
    if (health && health_n > 0 && health_n <= 16) {
        size_t pos = (size_t)snprintf(health_s, sizeof(health_s), "[");
        for (size_t i = 0; i < health_n && pos + 16 < sizeof(health_s); i++) {
            double v = isfinite(health[i]) && fabsf(health[i]) <= 1000 ? health[i] : 0;
            pos += (size_t)snprintf(health_s + pos, sizeof(health_s) - pos, "%s%.3f", i ? "," : "", v);
        }
        snprintf(health_s + pos, sizeof(health_s) - pos, "]");
    }

    char shift_s[24] = "null";
    for (int i = 0; i < 3; i++) {
        if (shift_valid[i]) {
            snprintf(shift_s, sizeof(shift_s), "%d", (int)shifts[i]);
            break;
        }
    }

    const char *reason = st->reason ? st->reason : "";
    if (st->silent_ms >= 3000 || (st->vqe && !st->speaker_channels && !strcmp(reason, "no_reference") && !st->ref_active))
        degraded = 1;
    if (loopback_mode) {
        snprintf(buf, sz,
                 "{\"ok\":%s,\"mic_health\":%s,\"speak_shift_ms\":%s,\"degraded\":%s}",
                 st->vqe ? "true" : "false", health_s, shift_s, degraded ? "true" : "false");
    } else {
        char doa_s[24], zone_s[24], omni_s[24];
        if (has_doa) snprintf(doa_s, sizeof(doa_s), "%d", (int)doa);
        else snprintf(doa_s, sizeof(doa_s), "null");
        if (has_zone) snprintf(zone_s, sizeof(zone_s), "%u", (unsigned)zone);
        else snprintf(zone_s, sizeof(zone_s), "null");
        if (has_omni) snprintf(omni_s, sizeof(omni_s), "%u", (unsigned)omni);
        else snprintf(omni_s, sizeof(omni_s), "null");
        snprintf(buf, sz,
                 "{\"doa_deg\":%s,\"active_zone\":%s,\"omni_mic\":%s,\"mic_health\":%s,\"degraded\":%s,"
                 "\"speak_shift_ms\":%s,\"volume\":%d,\"asr_mode\":%s,"
                 "\"muted\":%s,\"fallback_raw\":%s,\"ref_active\":%s,\"ref_packets\":%llu,"
                 "\"frames\":%llu,\"xruns\":%llu,\"preset\":\"%s\","
                 "\"device\":\"%s\",\"channels\":%u,\"mic_channels\":%u,\"speaker_channels\":%u,"
                 "\"rate\":%u,\"pick\":%u,\"direct_wake\":%s,\"silent_ms\":%llu,\"reopens\":%llu,\"reason\":\"%s\"}",
                 doa_s, zone_s, omni_s, health_s, degraded ? "true" : "false",
                 shift_s, st->volume, st->asr_mode ? "true" : "false",
                 st->muted ? "true" : "false", st->fallback_raw ? "true" : "false",
                 st->ref_active ? "true" : "false", (unsigned long long)st->ref_packets,
                 (unsigned long long)st->frames, (unsigned long long)st->xruns,
                 valid_audio_name(st->preset) ? st->preset : "unknown",
                 valid_audio_name(st->device) ? st->device : "custom",
                 st->channels, st->mic_channels, st->speaker_channels, st->rate, st->pick,
                 st->direct_wake ? "true" : "false",
                 (unsigned long long)st->silent_ms, (unsigned long long)st->reopens, reason);
    }
}

static void poll_ctl(int ctl_fd, vqe_state_t *st) {
    if (ctl_fd < 0) return;
    char cmd[256];
    struct sockaddr_un peer;
    socklen_t plen;
    for (int iter = 0; iter < 16; iter++) {
        plen = sizeof(peer);
        ssize_t n = recvfrom(ctl_fd, cmd, sizeof(cmd) - 1, MSG_DONTWAIT,
                             (struct sockaddr *)&peer, &plen);
        if (n <= 0) break;
        cmd[n] = '\0';
        while (n > 0 && (cmd[n - 1] == '\n' || cmd[n - 1] == '\r' || cmd[n - 1] == ' '))
            cmd[--n] = '\0';

        char reply[1024];
        reply[0] = '\0';
        if (strncmp(cmd, "VOL ", 4) == 0 || strstr(cmd, "\"volume\"") != NULL) {
            const char *vp = strncmp(cmd, "VOL ", 4) == 0 ? cmd + 4 : strstr(cmd, "\"level\":");
            if (vp && *vp == '"') vp += 8;
            while (vp && (*vp == ' ' || *vp == ':')) vp++;
            int v = vp ? atoi(vp) : st->volume;
            if (v < 0) v = 0;
            if (v > 10) v = 10;
            st->volume = v;
            if (st->vqe && vqe_set_vol) {
                void *e = vqe_set_vol(st->vqe, v);
                log_vqe_err("SetSpeakerVolume", e);
            }
            snprintf(reply, sizeof(reply), "{\"ok\":true}\n");
        } else if (strncmp(cmd, "ASR ", 4) == 0 || strstr(cmd, "\"asr\"") != NULL) {
            int active = strncmp(cmd, "ASR ", 4) == 0
                             ? (atoi(cmd + 4) != 0)
                             : (strstr(cmd, "true") != NULL || strstr(cmd, ":1") != NULL);
            st->asr_mode = active;
            if (st->vqe && vqe_set_asr) {
                void *e = vqe_set_asr(st->vqe, (uint8_t)active);
                log_vqe_err("SetASRMode", e);
            }
            snprintf(reply, sizeof(reply), "{\"ok\":true}\n");
        } else if (strncmp(cmd, "MUTE ", 5) == 0 || strstr(cmd, "\"mute\"") != NULL) {
            st->muted = strncmp(cmd, "MUTE ", 5) == 0
                            ? (atoi(cmd + 5) != 0)
                            : (strstr(cmd, "true") != NULL || strstr(cmd, ":1") != NULL);
            snprintf(reply, sizeof(reply), "{\"ok\":true}\n");
        } else if (strcmp(cmd, "STATUS") == 0 || strstr(cmd, "\"status\"") != NULL) {
            build_status_json(st, reply, sizeof(reply), 0);
        } else if (strcmp(cmd, "LOOPBACK_TEST") == 0 || strstr(cmd, "\"loopback") != NULL) {
            build_status_json(st, reply, sizeof(reply), 1);
        } else {
            snprintf(reply, sizeof(reply), "{\"ok\":false,\"error\":\"unknown command\"}\n");
        }
        if (reply[0] && plen > (socklen_t)offsetof(struct sockaddr_un, sun_path)) {
            (void)sendto(ctl_fd, reply, strlen(reply), MSG_DONTWAIT | MSG_NOSIGNAL,
                         (const struct sockaddr *)&peer, plen);
        }
    }
}

static size_t read_file_text(const char *path, char *buf, size_t sz) {
    if (!buf || sz == 0) return 0;
    buf[0] = '\0';
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 0;
    size_t off = 0;
    while (off + 1 < sz) {
        ssize_t n = read(fd, buf + off, sz - 1 - off);
        if (n <= 0) break;
        off += (size_t)n;
    }
    close(fd);
    for (size_t i = 0; i < off; i++) {
        if (buf[i] == '\0') buf[i] = ' ';
    }
    buf[off] = '\0';
    return off;
}

static int extract_json_str(const char *json, const char *key, char *out, size_t out_sz) {
    if (!json || !key || !out || out_sz < 2) return 0;
    out[0] = '\0';
    char pat[64];
    snprintf(pat, sizeof(pat), "\"%s\"", key);
    size_t plen = strlen(pat);
    const char *p = json;
    while ((p = strstr(p, pat)) != NULL) {
        const char *cur = p + plen;
        while (*cur && isspace((unsigned char)*cur)) cur++;
        if (*cur != ':') {
            p += plen;
            continue;
        }
        cur++;
        while (*cur && isspace((unsigned char)*cur)) cur++;
        if (*cur != '"') {
            p += plen;
            continue;
        }
        cur++;
        const char *end = strchr(cur, '"');
        if (!end || end == cur) return 0;
        size_t len = (size_t)(end - cur);
        if (len >= out_sz) len = out_sz - 1;
        memcpy(out, cur, len);
        out[len] = '\0';
        return 1;
    }
    return 0;
}

static int str_contains_ci(const char *haystack, const char *needle) {
    if (!haystack || !needle || !*needle) return 0;
    size_t nlen = strlen(needle);
    for (const char *h = haystack; *h; h++) {
        size_t i = 0;
        while (i < nlen && h[i] &&
               tolower((unsigned char)h[i]) == tolower((unsigned char)needle[i])) {
            i++;
        }
        if (i == nlen) return 1;
    }
    return 0;
}

/* quasar.cfg contains several unrelated deviceName and preset keys. Read only
 * direct members of audiod.audioDevice, without linking another system ABI. */
typedef struct {
    char preset[64], device[64], models[512];
    char legacy[4][64];
    unsigned int mics, unknown, speakers, rate, period, bytes;
    int has_speakers;
} audio_profile_t;
static audio_profile_t profile;

static const char *skip_ws(const char *p) {
    while (*p && isspace((unsigned char)*p)) ++p;
    return p;
}

static const char *json_member(const char *obj, const char *key) {
    if (!obj || *obj != '{') return NULL;
    int depth = 1;
    size_t n = strlen(key);
    for (const char *p = obj + 1; *p && depth; ++p) {
        if (*p == '{' || *p == '[') ++depth;
        else if (*p == '}' || *p == ']') --depth;
        else if (*p == '"') {
            const char *name = ++p;
            while (*p && *p != '"') {
                if (*p == '\\' && p[1]) ++p;
                ++p;
            }
            if (!*p) return NULL;
            if (depth == 1 && (size_t)(p - name) == n && !memcmp(name, key, n)) {
                const char *colon = skip_ws(p + 1);
                if (*colon == ':') return skip_ws(colon + 1);
            }
        }
    }
    return NULL;
}

static int member_string(const char *obj, const char *key, char *out, size_t cap) {
    const char *p = json_member(obj, key);
    if (!p || *p != '"') return 0;
    ++p;
    size_t n = strcspn(p, "\"\\\n\r");
    if (!n || n >= cap || p[n] != '"') return 0;
    memcpy(out, p, n);
    out[n] = '\0';
    return 1;
}

static int member_uint(const char *obj, const char *key, unsigned int max, unsigned int *out) {
    const char *p = json_member(obj, key);
    if (!p || !isdigit((unsigned char)*p)) return 0;
    char *end;
    unsigned long v = strtoul(p, &end, 10);
    if (v > max || !strchr(",}", *skip_ws(end))) return 0;
    *out = (unsigned int)v;
    return 1;
}

static void read_audio_profile(void) {
    const char *path = getenv("JARVIS_QUASAR_CFG");
    const size_t cap = 512 * 1024;
    char *cfg = malloc(cap);
    if (!cfg) return;
    if (!read_file_text(path && *path ? path : QUASAR_CFG, cfg, cap)) {
        free(cfg);
        return;
    }
    const char *dev = json_member(json_member(skip_ws(cfg), "audiod"), "audioDevice");
    const char *vqe = json_member(dev, "vqe");
    member_string(vqe, "preset", profile.preset, sizeof(profile.preset));
    if (!valid_audio_name(profile.preset)) profile.preset[0] = 0;
    member_string(dev, "deviceName", profile.device, sizeof(profile.device));
    if (!valid_audio_name(profile.device)) profile.device[0] = 0;
    member_uint(dev, "micChannels", 16, &profile.mics);
    member_uint(dev, "micUnknownChannels", 8, &profile.unknown);
    profile.has_speakers = member_uint(dev, "spkChannels", 8, &profile.speakers);
    member_uint(dev, "inRate", 192000, &profile.rate);
    member_uint(dev, "periodSize", 16384, &profile.period);
    member_uint(dev, "sampleSize", 4, &profile.bytes);
    char models[400];
    if (member_string(vqe, "defaultModelStoragePath", models, sizeof(models)) && !strstr(models, "..")) {
        const char *prefix = "${QUASAR}/";
        if (strncmp(models, prefix, strlen(prefix)) == 0)
            snprintf(profile.models, sizeof(profile.models), "/system/vendor/quasar/%s", models + strlen(prefix));
        else if (!strncmp(models, "/system/vendor/", 15))
            snprintf(profile.models, sizeof(profile.models), "%s", models);
        if (access(profile.models, R_OK | X_OK) != 0) profile.models[0] = 0;
    }
    const char *keys[] = {"vqePreset", "vqe_preset", "vqeType", "deviceType"};
    for (int i = 0; i < 4; ++i)
        extract_json_str(cfg, keys[i], profile.legacy[i], sizeof(profile.legacy[i]));
    free(cfg);
}

static void push_preset(char cands[16][64], int *count, const char *raw) {
    if (!raw || !*raw || *count >= 16) return;
    while (*raw && isspace((unsigned char)*raw)) raw++;
    size_t len = strlen(raw);
    while (len > 0 && isspace((unsigned char)raw[len - 1])) len--;
    if (len == 0 || len >= 64) return;
    char tmp[64];
    memcpy(tmp, raw, len);
    tmp[len] = '\0';
    if (!valid_audio_name(tmp) || strcmp(tmp, "auto") == 0) return;
    for (int i = 0; i < *count; i++) {
        if (strcmp(cands[i], tmp) == 0) return;
    }
    memcpy(cands[*count], tmp, len + 1);
    (*count)++;
}

static void read_device_tree(char *dt, size_t sz) {
    if (!dt || sz == 0) return;
    const char *dt_paths[3] = {
        "/proc/device-tree/compatible",
        "/proc/device-tree/amlogic-dt-id",
        "/proc/device-tree/model"
    };
    size_t dt_pos = 0;
    dt[0] = '\0';
    for (int i = 0; i < 3 && dt_pos + 2 < sz; i++) {
        size_t n = read_file_text(dt_paths[i], dt + dt_pos, sz - dt_pos - 1);
        if (n > 0) {
            dt_pos += n;
            dt[dt_pos++] = ' ';
            dt[dt_pos] = '\0';
        }
    }
}

static int is_mini_board(const char *dt) {
    return str_contains_ci(dt, "axg_s420_v03") || str_contains_ci(dt, "station-mini") ||
           str_contains_ci(dt, "station mini") || str_contains_ci(dt, "yandexmini");
}

static int collect_preset_candidates(const char *explicit_preset, char cands[16][64]) {
    int count = 0;
    if (explicit_preset && *explicit_preset && strcmp(explicit_preset, "auto") != 0) {
        push_preset(cands, &count, explicit_preset);
        return count;
    }

    push_preset(cands, &count, getenv("JARVIS_VQE_PRESET"));

    char ov[128];
    if (read_file_text(PRESET_OVERRIDE_FILE, ov, sizeof(ov)) > 0) {
        char *nl = strpbrk(ov, "\r\n");
        if (nl) *nl = '\0';
        push_preset(cands, &count, ov);
    }

    push_preset(cands, &count, profile.preset);
    for (int i = 0; i < 4; ++i) push_preset(cands, &count, profile.legacy[i]);

    char dt[1024];
    read_device_tree(dt, sizeof(dt));

    if (str_contains_ci(dt, "blackthorn") || str_contains_ci(dt, "fiero"))
        push_preset(cands, &count, "blackthorn");
    if (str_contains_ci(dt, "cucumber")) {
        push_preset(cands, &count, "cucumber");
        push_preset(cands, &count, "yandexstation_midi");
    }
    if (str_contains_ci(dt, "pickle")) push_preset(cands, &count, "pickle");
    if (str_contains_ci(dt, "bergamot")) push_preset(cands, &count, "bergamot");
    if (str_contains_ci(dt, "orion")) push_preset(cands, &count, "orion");
    if (str_contains_ci(dt, "plum") || str_contains_ci(dt, "prune")) {
        push_preset(cands, &count, "plum");
        push_preset(cands, &count, "yandexmicro_2");
    }
    if (str_contains_ci(dt, "mango") || str_contains_ci(dt, "dmpv")) {
        push_preset(cands, &count, "mango");
    }
    if (str_contains_ci(dt, "station-mini2") || str_contains_ci(dt, "station-mini-2") ||
        str_contains_ci(dt, "yandexmini_2") || str_contains_ci(dt, "station mini 2")) {
        push_preset(cands, &count, "yandexmini_2");
    } else if (is_mini_board(dt)) push_preset(cands, &count, "yandexmini");
    if (str_contains_ci(dt, "station-midi") || str_contains_ci(dt, "yandexmidi") ||
        str_contains_ci(dt, "station midi")) {
        push_preset(cands, &count, "yandexmidi");
    }
    if (str_contains_ci(dt, "station-micro") || str_contains_ci(dt, "station micro") ||
        str_contains_ci(dt, "yandexmicro")) push_preset(cands, &count, "yandexmicro");
    if (str_contains_ci(dt, "tulip")) push_preset(cands, &count, "yandexstation");
    // Max revisions, DSP-only and partner devices require the firmware's exact
    // preset. A generic Lite geometry can mistake a speaker for a microphone.
    return count;
}

static void *init_vqe(const char *preset, const char *models_dir,
                      vqe_create_abi_t abi, int verbose,
                      uint32_t *out_mics, uint32_t *out_spks,
                      uint32_t *out_in_rate, uint32_t *out_out_rate,
                      uint32_t *out_chunk) {
    void *cfg = NULL;
    if (verbose) {
        fprintf(stderr, "jarvis-vqe: selftest stage=cfg_preset abi=%s preset=%s\n",
                vqe_abi_name(abi), preset);
    }
    void *err = vqe_cfg_preset(preset, &cfg);
    if (err || !cfg) {
        log_vqe_err("Config_CreateFromPreset", err);
        return NULL;
    }
    uint32_t mics = vqe_cfg_mics(cfg);
    int32_t spks = vqe_cfg_speakers(cfg);
    uint32_t in_rate = vqe_cfg_in_rate(cfg);
    uint32_t out_rate = vqe_cfg_out_rate(cfg);
    int32_t chunk = vqe_cfg_in_chunk(cfg);
    if (mics == 0 || mics > 16 || spks < 0 || spks > 8 || chunk <= 0 || chunk > 16384 ||
        in_rate < 8000 || in_rate > 192000 || out_rate != 16000) {
        fprintf(stderr, "jarvis-vqe: странная геометрия cfg: mics=%u spks=%d chunk=%d\n",
                mics, spks, chunk);
        vqe_cfg_free(cfg);
        return NULL;
    }
    if ((profile.mics && mics != profile.mics) ||
        (profile.has_speakers && (uint32_t)spks != profile.speakers) ||
        (profile.rate && in_rate != profile.rate)) {
        fprintf(stderr, "jarvis-vqe: preset %s не совпадает с audiod (%u+%d, %u Hz / %u+%u, %u Hz)\n",
                preset, mics, spks, in_rate, profile.mics, profile.speakers, profile.rate);
        vqe_cfg_free(cfg);
        return NULL;
    }

    const char *mdir = (models_dir && *models_dir) ? models_dir : "";
    char nr_nnet[512];
    vqe_kv_t kv[1];
    size_t n_kv = 0;
    if (abi == VQE_ABI_5 && *mdir) {
        snprintf(nr_nnet, sizeof(nr_nnet), "%s/noise_reducer/model_call.nnet", mdir);
        if (access(nr_nnet, R_OK) != 0) {
            snprintf(nr_nnet, sizeof(nr_nnet), "%s/noise_reducer/model.nnet", mdir);
        }
        if (access(nr_nnet, R_OK) == 0) {
            kv[0].key = "noise_reducer";
            kv[0].val = nr_nnet;
            n_kv = 1;
        }
    }

    if (verbose) {
        fprintf(stderr, "jarvis-vqe: selftest stage=create abi=%s preset=%s cfg=%u+%d@%u chunk=%d mdir=%s\n",
                vqe_abi_name(abi), preset, mics, spks, in_rate, chunk, *mdir ? mdir : "<empty>");
    }
    void *vqe = NULL;
    err = call_vqe_create(abi, cfg, mdir, (abi == VQE_ABI_5) ? n_kv : 0,
                          (abi == VQE_ABI_5 && n_kv) ? kv : NULL, &vqe);
    if ((err || !vqe) && abi == VQE_ABI_5 && n_kv > 0) {
        log_vqe_err("Create(kv)", err);
        char nr_dir[512];
        snprintf(nr_dir, sizeof(nr_dir), "%s/noise_reducer", mdir);
        kv[0].val = nr_dir;
        err = call_vqe_create(abi, cfg, mdir, 1, kv, &vqe);
    }
    if ((err || !vqe) && abi == VQE_ABI_5 && n_kv > 0) {
        log_vqe_err("Create(kv-dir)", err);
        n_kv = 0;
        err = call_vqe_create(abi, cfg, mdir, 0, NULL, &vqe);
    }
    if (!err && vqe)
        fprintf(stderr, "jarvis-vqe: шумоподавление прошивки: %s (abi=%s)\n",
                n_kv ? "модель загружена" : "без модели", vqe_abi_name(abi));
    vqe_cfg_free(cfg);
    if (err || !vqe) {
        log_vqe_err("YandexVqeC_Create", err);
        return NULL;
    }

    *out_mics = mics;
    *out_spks = (uint32_t)spks;
    *out_in_rate = in_rate;
    *out_out_rate = out_rate;
    *out_chunk = (uint32_t)chunk;
    return vqe;
}

static void copy_preset_name(char *dst, size_t dst_sz, const char *src) {
    if (!dst || dst_sz == 0) return;
    size_t n = 0;
    if (src) {
        while (src[n] != '\0' && n + 1 < dst_sz) {
            dst[n] = src[n];
            n++;
        }
    }
    dst[n] = '\0';
}

static void *init_vqe_auto(const char *explicit_preset, const char *models_dir,
                           vqe_create_abi_t abi, int verbose,
                           char *chosen_preset, size_t chosen_sz,
                           uint32_t *out_mics, uint32_t *out_spks,
                           uint32_t *out_in_rate, uint32_t *out_out_rate,
                           uint32_t *out_chunk) {
    char cands[16][64];
    int count = collect_preset_candidates(explicit_preset, cands);
    if (count > 0) {
        copy_preset_name(chosen_preset, chosen_sz, cands[0]);
    } else if (chosen_sz > 0) {
        copy_preset_name(chosen_preset, chosen_sz, "unknown");
        fprintf(stderr, "jarvis-vqe: в прошивке нет подходящего preset VQE\n");
    }
    for (int i = 0; i < count; i++) {
        fprintf(stderr, "jarvis-vqe: инициализация VQE (preset=%s)\n", cands[i]);
        void *vqe = init_vqe(cands[i], models_dir, abi, verbose,
                             out_mics, out_spks, out_in_rate, out_out_rate, out_chunk);
        if (vqe) {
            copy_preset_name(chosen_preset, chosen_sz, cands[i]);
            return vqe;
        }
    }
    return NULL;
}

/* Вспомогательный запуск ALSA capture с автоопределением S16_LE / S32_LE. */

/* Уровни микрофонов и динамика блоками по 0,5 с (как у штатных smart_volume и brokenMicDetector):
 * последние 20 с пишутся в STAT_PATH строками «mic0 .. micN spk» в dBFS, старые сверху.
 * Джарвис по ним меряет шум в комнате и замечает умерший микрофон. */
#define STAT_PATH "/tmp/jarvisd/mics.txt"
#define STAT_BLOCKS 40
#define STAT_MAX_MICS 8
typedef struct {
    double sum[STAT_MAX_MICS], sq[STAT_MAX_MICS], spk_sq;
    uint64_t n;
    float hist[STAT_BLOCKS][STAT_MAX_MICS + 1];
    int len, pos;
} mic_stat_t;
static mic_stat_t g_mic_stat;

static void mic_stat_write(const mic_stat_t *ms, uint32_t mics, unsigned int rate) {
    char tmp[64];
    snprintf(tmp, sizeof(tmp), "%s.tmp", STAT_PATH);
    FILE *f = fopen(tmp, "w");
    if (!f) return;
    fprintf(f, "# jarvis-vqe mics=%u rate=%u block_ms=500\n", mics, rate);
    for (int k = 0; k < ms->len; k++) {
        int i = (ms->pos - ms->len + k + STAT_BLOCKS) % STAT_BLOCKS;
        for (uint32_t c = 0; c <= mics; c++) fprintf(f, c ? " %.1f" : "%.1f", ms->hist[i][c]);
        fputc('\n', f);
    }
    fclose(f);
    rename(tmp, STAT_PATH);
}

static void mic_stat_feed(mic_stat_t *ms, const float *mic, uint32_t mics, const float *spk, uint32_t spks,
                          uint32_t frames, unsigned int rate) {
    uint32_t used = mics > STAT_MAX_MICS ? STAT_MAX_MICS : mics;
    for (uint32_t i = 0; i < frames; i++) {
        for (uint32_t c = 0; c < used; c++) {
            double v = mic[(size_t)i * mics + c];
            ms->sum[c] += v;
            ms->sq[c] += v * v;
        }
        for (uint32_t c = 0; spk && c < spks; c++) {
            double v = spk[(size_t)i * spks + c];
            ms->spk_sq += v * v;
        }
    }
    ms->n += frames;
    if (ms->n < rate / 2) return;
    float *row = ms->hist[ms->pos];
    for (uint32_t c = 0; c < used; c++) {
        double mean = ms->sum[c] / (double)ms->n;
        double var = ms->sq[c] / (double)ms->n - mean * mean;
        row[c] = (float)(10.0 * log10(var > 1e-14 ? var : 1e-14));
    }
    double sp = spks ? ms->spk_sq / ((double)ms->n * spks) : 0.0;
    row[used] = (float)(10.0 * log10(sp > 1e-14 ? sp : 1e-14));
    ms->pos = (ms->pos + 1) % STAT_BLOCKS;
    if (ms->len < STAT_BLOCKS) ms->len++;
    memset(ms->sum, 0, sizeof(ms->sum));
    memset(ms->sq, 0, sizeof(ms->sq));
    ms->spk_sq = 0;
    ms->n = 0;
    mic_stat_write(ms, used, rate);
}

static snd_pcm_t *open_alsa_capture(const char *dev, unsigned int *in_out_rate, unsigned int channels,
                                    snd_pcm_uframes_t period, int *out_fmt) {
    snd_pcm_t *pcm = NULL;
    // Busy PCM during a mode switch must not hang enumeration. Return to blocking
    // reads after opening so the sound card remains the capture clock.
    int rc = alsa_open(&pcm, dev, ALSA_STREAM_CAPTURE, alsa_nonblock ? 1 : 0);
    if (rc < 0 || !pcm) {
        fprintf(stderr, "jarvis-vqe: alsa open %s: %s\n", dev, alsa_strerror(rc));
        return NULL;
    }
    if (alsa_nonblock && alsa_nonblock(pcm, 0) < 0) {
        alsa_close(pcm);
        return NULL;
    }
    snd_pcm_hw_params_t *hw = NULL;
    if (alsa_hw_malloc(&hw) < 0 || !hw) {
        alsa_close(pcm);
        return NULL;
    }
    const int fmts[2] = {profile.bytes == 4 ? ALSA_FORMAT_S32_LE : ALSA_FORMAT_S16_LE,
                         profile.bytes == 4 ? ALSA_FORMAT_S16_LE : ALSA_FORMAT_S32_LE};
    int chosen = -1;
    unsigned int rate = in_out_rate && *in_out_rate ? *in_out_rate : 16000;
    for (int f = 0; f < 2; f++) {
        if (alsa_hw_any(pcm, hw) < 0) continue;
        if (alsa_hw_set_access(pcm, hw, ALSA_ACCESS_RW_INTERLEAVED) < 0) continue;
        if (alsa_hw_set_format(pcm, hw, fmts[f]) < 0) continue;
        unsigned int r = rate;
        int dir = 0;
        if (alsa_hw_set_rate_near(pcm, hw, &r, &dir) < 0 || r != rate) continue;
        if (alsa_hw_set_channels(pcm, hw, channels) < 0) continue;
        snd_pcm_uframes_t per = period;
        dir = 0;
        alsa_hw_set_period_near(pcm, hw, &per, &dir);
        snd_pcm_uframes_t buf_sz = per * 4;
        if (buf_sz < rate / 20) buf_sz = rate / 20;
        alsa_hw_set_buf_near(pcm, hw, &buf_sz);
        rc = alsa_hw(pcm, hw);
        if (rc == 0) {
            chosen = fmts[f];
            if (in_out_rate) *in_out_rate = r;
            break;
        }
    }
    alsa_hw_free(hw);
    if (chosen < 0 || alsa_prepare(pcm) < 0) {
        fprintf(stderr, "jarvis-vqe: alsa hw_params failed on %s (ch=%u rate=%u)\n", dev, channels, rate);
        alsa_close(pcm);
        return NULL;
    }
    *out_fmt = chosen;
    return pcm;
}

static int do_selftest(const char *preset, const char *models_dir, vqe_create_abi_t abi, int report) {
    uint32_t mics = 0, spks = 0, in_rate = 0, out_rate = 0, chunk = 0;
    char chosen_preset[64] = {0};
    void *vqe = init_vqe_auto(preset, models_dir, abi, report, chosen_preset, sizeof(chosen_preset),
                              &mics, &spks, &in_rate, &out_rate, &chunk);
    if (!vqe) {
        return 1;
    }

    float *mic_buf = calloc((size_t)mics * chunk, sizeof(float));
    float *spk_buf = spks ? calloc((size_t)spks * chunk, sizeof(float)) : NULL;
    if (!mic_buf || (spks && !spk_buf)) {
        vqe_free(vqe);
        free(mic_buf);
        free(spk_buf);
        return 2;
    }

    float peak_raw = 0.0f, peak_vqe = 0.0f;
    size_t raw_frames = 0, vqe_frames = 0;
    uint64_t sample_idx = 0;
    if (report) fprintf(stderr, "jarvis-vqe: selftest stage=process\n");
    for (int f = 0; f < 25; f++) {
        for (uint32_t s = 0; s < chunk; s++, sample_idx++) {
            float val = 0.5f * sinf(2.0f * 3.14159265f * 440.0f * (float)sample_idx / (float)in_rate);
            mic_buf[(size_t)s * mics] = val;
            for (uint32_t c = 1; c < mics; c++) mic_buf[(size_t)s * mics + c] = val * 0.25f;
        }
        void *err = vqe_process(vqe, mic_buf, (size_t)mics * chunk,
                                spk_buf ? spk_buf : mic_buf, (size_t)spks * chunk);
        if (err) {
            log_vqe_err("selftest Process", err);
            vqe_free(vqe);
            free(mic_buf);
            free(spk_buf);
            return 3;
        }
        const float *rp = NULL;
        size_t rn = 0;
        err = vqe_get_out(vqe, 1, 0, &rp, &rn);
        if (!err && rp && rn > 0 && rn <= 4096) {
            raw_frames = rn;
            for (size_t i = 0; i < rn; i++) {
                float a = fabsf(rp[i]);
                if (a > peak_raw) peak_raw = a;
            }
        } else if (err && vqe_err_free) vqe_err_free(err);

        const float *vp = NULL;
        size_t vn = 0;
        err = vqe_get_out(vqe, 6, 0, &vp, &vn);
        if (!err && vp && vn > 0 && vn <= 4096) {
            vqe_frames = vn;
            for (size_t i = 0; i < vn; i++) {
                float a = fabsf(vp[i]);
                if (a > peak_vqe) peak_vqe = a;
            }
        } else if (err && vqe_err_free) vqe_err_free(err);
    }

    if (vqe_set_vol) {
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(set_vol)\n");
        void *e = vqe_set_vol(vqe, 5);
        if (e) log_vqe_err("selftest SetSpeakerVolume", e);
    }
    if (vqe_set_asr) {
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(set_asr)\n");
        void *e = vqe_set_asr(vqe, 1);
        if (e) log_vqe_err("selftest SetASRMode", e);
    }

    int32_t doa = -1;
    if (vqe_get_doa) {
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(get_doa)\n");
        void *e = vqe_get_doa(vqe, &doa);
        if (e && vqe_err_free) vqe_err_free(e);
    }
    if (vqe_get_zone) {
        uint32_t zone = 0;
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(get_zone)\n");
        void *e = vqe_get_zone(vqe, &zone);
        if (e && vqe_err_free) vqe_err_free(e);
    }
    if (vqe_get_omni) {
        uint32_t omni = 0;
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(get_omni)\n");
        void *e = vqe_get_omni(vqe, &omni);
        if (e && vqe_err_free) vqe_err_free(e);
    }
    if (vqe_is_degraded) {
        uint8_t deg = 0;
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(is_degraded)\n");
        void *e = vqe_is_degraded(vqe, &deg);
        if (e && vqe_err_free) vqe_err_free(e);
    }
    const float *health = NULL;
    size_t health_n = 0;
    if (vqe_get_health) {
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(get_health)\n");
        void *e = vqe_get_health(vqe, &health, &health_n);
        if (e) {
            if (vqe_err_free) vqe_err_free(e);
            health = NULL;
            health_n = 0;
        }
    }
    if (vqe_get_shift) {
        uint8_t shift_valid[3] = {0, 0, 0};
        int32_t shifts[3] = {0, 0, 0};
        if (report) fprintf(stderr, "jarvis-vqe: selftest stage=optional(get_shift)\n");
        void *e = vqe_get_shift(vqe, shift_valid, shifts);
        if (e && vqe_err_free) vqe_err_free(e);
    }

    // Some firmware exposes the processed channel only. It is sufficient for capture.
    int ok = vqe_frames > 0 && (!report || (raw_frames > 0 && peak_raw > 0.01f));
    if (report) fprintf(stderr, "jarvis-vqe: selftest stage=free\n");
    if (report) printf("{\"ok\":%s,\"abi\":\"%s\",\"preset\":\"%s\",\"mics\":%u,\"spks\":%u,\"in_rate\":%u,"
           "\"out_rate\":%u,\"chunk\":%u,\"raw_frames\":%u,\"vqe_frames\":%u,"
           "\"peak_raw\":%.4f,\"peak_vqe\":%.4f,\"doa\":%d,\"health_count\":%u}\n",
           ok ? "true" : "false", vqe_abi_name(abi), chosen_preset, mics, spks, in_rate, out_rate, chunk,
           (unsigned)raw_frames, (unsigned)vqe_frames, peak_raw, peak_vqe,
           (int)doa, (unsigned)health_n);

    vqe_free(vqe);
    free(mic_buf);
    free(spk_buf);
    return ok ? 0 : 4;
}

/* A firmware library can export the right names but crash in a call. Test it
 * before dlopen in the capture process. The child never opens an audio device. */
static int probe_vqe_one(const char *preset, const char *models, vqe_create_abi_t abi, int report) {
    pid_t parent = getpid();
    pid_t child = fork();
    if (child < 0) {
        fprintf(stderr, "jarvis-vqe: ошибка запуска самотеста: %s\n", strerror(errno));
        return 2;
    }
    if (child == 0) {
        struct rlimit no_core = {0, 0};
        setrlimit(RLIMIT_CORE, &no_core);
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        if (getppid() != parent) _exit(2);
        int rc = load_vqe_libs() == 0 ? do_selftest(preset, models, abi, report) : 2;
        if (report) fflush(stdout);
        _exit(rc);
    }
    int status;
    for (int i = 0; g_running && i < 200; ++i) {
        pid_t done = waitpid(child, &status, WNOHANG);
        if (done == child) {
            if (WIFEXITED(status)) return WEXITSTATUS(status);
            if (WIFSIGNALED(status)) {
                int sig = WTERMSIG(status);
                fprintf(stderr, "jarvis-vqe: сбой самотеста VQE (сигнал %d, код %d)\n", sig, 128 + sig);
                return 128 + sig;
            }
        } else if (done < 0 && errno != EINTR) {
            return 2;
        }
        usleep(25000);
    }
    kill(child, SIGKILL);
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    if (g_running) fprintf(stderr, "jarvis-vqe: за 5 секунд самотест VQE не завершился\n");
    return 124;
}

/* The older libyandex_vqe.so on Midi takes four arguments. Avoid two
 * crashing child probes at boot. This is only an ordering hint: still
 * isolate the calls and try all ABIs if the firmware differs. */
static int prefer_vqe_v4(void) {
    const char *override = getenv("JARVIS_EVIL_LIB");
    if (override && *override) {
        const char *base = strrchr(override, '/');
        return !strcmp(base ? base + 1 : override, "libyandex_vqe.so");
    }
    const char *env_dir = getenv("JARVIS_QUASAR_LIBS");
    for (int i = -1; i < 0 || LIB_DIRS[i]; ++i) {
        const char *dir = i < 0 ? env_dir : LIB_DIRS[i];
        if (!dir || !*dir) continue;
        char path[512];
        snprintf(path, sizeof(path), "%s/libyandex_evil.so", dir);
        if (!access(path, R_OK)) return 0;
        snprintf(path, sizeof(path), "%s/libyandex_vqe.so", dir);
        if (!access(path, R_OK)) return 1;
    }
    return 0;
}

static int probe_vqe(const char *preset, const char *models, int report, vqe_create_abi_t *out_abi) {
    int first_rc = -1;
    if (out_abi) *out_abi = VQE_ABI_5;
    int v4_first = prefer_vqe_v4();
    for (int i = 0; i < VQE_ABI_COUNT && g_running; i++) {
        vqe_create_abi_t abi = (vqe_create_abi_t)i;
        if (v4_first && i <= VQE_ABI_4)
            abi = i == 0 ? VQE_ABI_4 : (vqe_create_abi_t)(i - 1);
        int rc = probe_vqe_one(preset, models, abi, report);
        if (rc == 0) {
            if (out_abi) *out_abi = abi;
            if (abi != VQE_ABI_5) {
                fprintf(stderr, "jarvis-vqe: выбран ABI YandexVqeC_Create (%s)\n",
                        vqe_abi_name(abi));
            }
            return 0;
        }
        if (first_rc < 0) first_rc = rc;
        if (rc == 2 || rc == 124 || !g_running) break;
    }
    if (report && first_rc == 1) {
        printf("{\"ok\":false,\"error\":\"init_vqe failed\"}\n");
    }
    return first_rc >= 0 ? first_rc : 1;
}

static void mark_seen_once(int *seen_written, const char *seen_path,
                           const char *preset, const char *used_dev,
                           unsigned int total_ch, unsigned int in_rate,
                           int fallback_raw, unsigned int pick) {
    if (*seen_written || !seen_path || !seen_path[0]) return;
    int sfd = open(seen_path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    if (sfd >= 0) {
        char line[256];
        int ln = snprintf(line, sizeof(line),
                          "vqe %s dev=%s ch=%u rate=%u fallback=%d pick=%u\n",
                          preset ? preset : "", used_dev ? used_dev : "",
                          total_ch, in_rate, fallback_raw, pick);
        if (ln > 0) {
            size_t wlen = (size_t)ln < sizeof(line) ? (size_t)ln : sizeof(line) - 1;
            ssize_t wr = write(sfd, line, wlen);
            (void)wr;
        }
        close(sfd);
    }
    *seen_written = 1;
}

/* Fixed digital gain of the main channel, --gain-db (may be negative): the wake model of
 * Jarvis needs speech around -47...-32 dBFS, and a chain in front of jarvis-vqe can deliver
 * any level. Applied to the main channel only (raw and --input-fifo modes). */
static float mic_gain = 1.0f;

static float mic_gain_from_db(const char *db) {
    char *end = NULL;
    float value = strtof(db, &end);
    if (end == db || *end || !isfinite(value) || value < -60 || value > 30) return 0;
    return powf(10.0f, value / 20.0f);
}

static void mic_apply_gain(int16_t *pcm, size_t n) {
    if (mic_gain == 1.0f) return;
    for (size_t i = 0; i < n; i++) {
        float x = (float)pcm[i] * mic_gain;
        if (x < -32768.0f) x = -32768.0f;
        if (x > 32767.0f) x = 32767.0f;
        pcm[i] = (int16_t)lrintf(x);
    }
}

/* --hpf: 300 Hz high-pass (fourth order) for the main channel of a capture without the
 * firmware's processing. Such a capture can carry mains hum and LF rumble 20-30 dB above
 * the rest of the spectrum; the wake model's low mel bands drown in it (VK Capsula Mini:
 * a wake word from across the room scored 0.13 at any gain, 0.96-0.99 with this filter).
 * Off by default. */
static const float mic_hpf_b[2][3] = {
    { 0.857246085f, -1.714492170f, 0.857246085f },
    { 1.0f, -2.0f, 1.0f },
};
static const float mic_hpf_a[2][2] = { /* a0 is normalised to 1 */
    { -1.791587697f, 0.804092844f },
    { -1.900646564f, 0.913912934f },
};
static float mic_hpf_z[2][2];
static int mic_hpf_on;

static void mic_hpf(int16_t *pcm, size_t n) {
    if (!mic_hpf_on) return;
    for (size_t i = 0; i < n; i++) {
        float x = (float)pcm[i];
        for (int s = 0; s < 2; s++) {
            float *z = mic_hpf_z[s];
            float y = mic_hpf_b[s][0] * x + z[0];
            z[0] = mic_hpf_b[s][1] * x - mic_hpf_a[s][0] * y + z[1];
            z[1] = mic_hpf_b[s][2] * x - mic_hpf_a[s][1] * y;
            x = y;
        }
        if (x < -32768.0f) x = -32768.0f;
        if (x > 32767.0f) x = 32767.0f;
        pcm[i] = (int16_t)lrintf(x);
    }
}

/* --input-fifo: the main channel comes from a FIFO (16 kHz, mono, s16le) written by another
 * process that has already processed the microphones (beamforming, AEC of the board's stock
 * software) instead of ALSA. Nothing is opened on the card. The FIFO stays open for the whole
 * run: a writer that is gone (no data yet, or EOF after the last one left) is just a wait, and
 * the next one is picked up on the same descriptor. */
static const char *fifo_path;
static int mic_fifo_fd = -1;

/* Opens without waiting for a writer, so that the process stops by signal even when there is
 * none; the waiting is done in mic_fifo_read. */
static int mic_fifo_open(const char *path) {
    int fd;
    struct stat st;
    if (!path || !*path) return -1;
    if (mkfifo(path, 0600) != 0 && errno != EEXIST) return -1;
    if (lstat(path, &st) || !S_ISFIFO(st.st_mode)) return -1;
    do fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    while (fd < 0 && errno == EINTR);
    if (fd < 0) return -1;
    struct stat opened;
    if (fstat(fd, &opened) || !S_ISFIFO(opened.st_mode) ||
        st.st_dev != opened.st_dev || st.st_ino != opened.st_ino) {
        close(fd);
        return -1;
    }
    return fd;
}

/* Return to poll_ctl while idle. Never splice a partial sample across writers.
 * External writers must write whole 10 ms frames (multiples of 320 bytes)
 * sequentially and must not overlap concurrently on the same FIFO. */
static snd_pcm_sframes_t mic_fifo_read(void *buf, snd_pcm_uframes_t frames, int muted) {
    static size_t have;
    static int was_muted;
    const size_t need = (size_t)frames * 2;
    if (was_muted != muted) {
        was_muted = muted;
        have = 0;
        memset(mic_hpf_z, 0, sizeof(mic_hpf_z));
    }
    ssize_t r = read(mic_fifo_fd, (char *)buf + have, need - have);
    if (r <= 0) {
        if (r < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR) return -1;
        if (r == 0) {
            have = 0;
            memset(mic_hpf_z, 0, sizeof(mic_hpf_z));
        }
        usleep(10000);
        return 0;
    }
    have += (size_t)r;
    if (have < need) return 0;
    have = 0;
    if (muted) memset(buf, 0, need);
    return (snd_pcm_sframes_t)frames;
}

/* --dump=<file>: diagnostic tap for a port with quiet microphones. Keeps the 16 kHz mono main
 * channel (what goes to --mic-sock, after --gain-db and --hpf) as raw s16le. Off unless set.
 * Five minutes at most: it writes 32 KB/s, usually into a tmpfs. */
#define MIC_DUMP_MAX_BYTES (300u * 16000u * 2u)
static size_t mic_dump_left;

static int mic_dump_open(const char *path) {
    if (!path || !*path) return -1;
    mic_dump_left = MIC_DUMP_MAX_BYTES;
    return open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0600);
}

static void mic_dump_write(int fd, const int16_t *pcm, size_t n) {
    if (fd < 0 || !pcm || !n || !mic_dump_left) return;
    size_t bytes = n * sizeof(int16_t);
    if (bytes > mic_dump_left) bytes = mic_dump_left;
    const char *data = (const char *)pcm;
    while (bytes) {
        ssize_t wr = write(fd, data, bytes);
        if (wr < 0 && errno == EINTR) continue;
        if (wr <= 0) { mic_dump_left = 0; break; }
        bytes -= (size_t)wr;
        mic_dump_left -= (size_t)wr;
        data += wr;
    }
}

/* Raw ALSA lacks the firmware's level control. Give the second wake detector
 * a speech-band signal without changing the primary mic, recording or call. */
typedef struct {
    float prev, high, peak;
} raw_wake_filter_t;

static float raw_wake_sample(raw_wake_filter_t *state, float x) {
    // At 16 kHz: remove DC and low rumble (~100 Hz), track peaks with a 0.5 s release.
    state->high = x - state->prev + 0.96f * state->high;
    state->prev = x;
    state->peak = fmaxf(fabsf(state->high), state->peak * 0.999875f);
    // Boost quiet input by at most 18 dB. Loud speech needs no extra gain.
    float gain = 0.1f / fmaxf(state->peak, 0.0125f);
    return state->high * fmaxf(1.0f, gain);
}

/* On legacy Midi both normal channels pass through the same firmware
 * filter. Give the second detector an independent 16 kHz mic signal in
 * quiet playback gaps. The primary channel always keeps echo cancellation. */
static void midi_wake_samples(raw_wake_filter_t *filter, const float *mic, size_t mics,
                              unsigned int ratio, float *out, size_t n) {
    for (size_t i = 0; i < n; ++i) {
        float sum = 0;
        for (unsigned int j = 0; j < ratio; ++j)
            sum += mic[(i * ratio + j) * mics];
        out[i] = raw_wake_sample(filter, sum / (float)ratio);
    }
}

static void send_raw_wake(int fd, const struct sockaddr_un *dst, socklen_t len,
                          raw_wake_filter_t *state, const int16_t *pcm, size_t n, int muted) {
    if (fd < 0) return;
    if (muted) *state = (raw_wake_filter_t){0};
    float raw[160], wake[160];
    for (size_t off = 0; off < n; off += 160) {
        size_t count = n - off < 160 ? n - off : 160;
        for (size_t i = 0; i < count; ++i) {
            raw[i] = muted ? 0.0f : pcm[off + i] / 32768.0f;
            wake[i] = raw_wake_sample(state, raw[i]);
        }
        send_multi_f32(fd, dst, len, raw, wake, raw, count, muted, 1);
    }
}

static void probe_capture(snd_pcm_t *p, int fmt, unsigned int ch, unsigned int mics, unsigned int rate,
                          unsigned int *best_ch, uint32_t *best_peak) {
    *best_ch = 0;
    *best_peak = 0;
    if (!p || mics == 0 || mics > 16 || mics > ch || ch > 24) return;
    snd_pcm_uframes_t period = rate >= 100 ? rate / 100 : 160;
    if (period == 0) period = 160;
    size_t bps = (fmt == ALSA_FORMAT_S32_LE) ? 4 : 2;
    uint8_t *buf = malloc((size_t)period * ch * bps);
    if (!buf) return;

    int32_t lo[16], hi[16];
    for (unsigned int c = 0; c < mics; c++) { lo[c] = INT32_MAX; hi[c] = INT32_MIN; }
    int errs = 0;
    for (int chunk_i = 0; g_running && chunk_i < 10; chunk_i++) {
        snd_pcm_sframes_t got = alsa_readi(p, buf, period);
        if (got < 0) {
            errs++;
            int rec = alsa_recover(p, (int)got, 1);
            if (rec < 0) {
                usleep(10000);
                alsa_prepare(p);
            }
            if (errs >= 10) break;
            continue;
        }
        if (got == 0) continue;
        unsigned long frames = (unsigned long)got;
        for (unsigned long f = 0; f < frames; f++) {
            for (unsigned int c = 0; c < mics; c++) {
                size_t i = (size_t)f * ch + c;
                int32_t v = fmt == ALSA_FORMAT_S32_LE ? ((const int32_t *)buf)[i] >> 16
                                                      : ((const int16_t *)buf)[i];
                if (v < lo[c]) lo[c] = v;
                if (v > hi[c]) hi[c] = v;
            }
        }
    }
    free(buf);

    for (unsigned int c = 0; c < mics; c++) {
        if (hi[c] > lo[c] && (uint32_t)(hi[c] - lo[c]) > *best_peak) {
            *best_peak = (uint32_t)(hi[c] - lo[c]);
            *best_ch = c;
        }
    }
}

/* Между микрофонами и динамиком бывают неиспользуемые каналы (Мини 1: 4 + 2 + 2). */
static unsigned int wide_channels(unsigned int mics, unsigned int spks) {
    return mics + (spks ? profile.unknown : 0) + spks;
}

static unsigned int speaker_offset(unsigned int channels, unsigned int mics, unsigned int spks) {
    return spks && channels >= wide_channels(mics, spks) ? mics + profile.unknown : mics;
}

static unsigned int speaker_count(unsigned int channels, unsigned int mics, unsigned int spks) {
    unsigned int at = speaker_offset(channels, mics, spks);
    return channels > at ? channels - at : 0;
}

/* Preserve the native mic + speaker layout for the Yandex filter. A valid
 * hw_params result is not proof of capture: some Mini images accept six
 * channels on default yet return constant zeros, even with live loopback. */
static snd_pcm_t *open_native_capture(const char *device, unsigned int rate, unsigned int mics,
                                      unsigned int spks, unsigned int chunk, int muted,
                                      const char **used, unsigned int *channels, int *format) {
    struct {
        const char *name;
        int direct;
    } cands[] = {
        {device, 0},
        {"multi_capture", 0},
        {"dmicarray", 0},
        {"default", 0},
        {"plug:multi_capture", 0},
        {"dmicarray", 1},
        {"mics", 1},
    };
    const char *silent = NULL;
    const unsigned int wide = wide_channels(mics, spks);
    unsigned int silent_ch = wide;
    unsigned int period = profile.period ? profile.period : chunk;
    for (size_t i = 0; g_running && i < sizeof(cands) / sizeof(*cands); ++i) {
        const char *name = cands[i].name;
        if (!name || !*name) continue;
        int direct = cands[i].direct;
        unsigned int ch = direct ? mics : wide;
        int duplicate = 0;
        for (size_t j = 0; j < i; ++j) {
            unsigned int prev_ch = cands[j].direct ? mics : wide;
            if (cands[j].name && !strcmp(name, cands[j].name) && ch == prev_ch) {
                duplicate = 1;
                break;
            }
        }
        if (duplicate) continue;
        snd_pcm_t *p = open_alsa_capture(name, &rate, ch, period, format);
        if (!p && !direct && wide > mics + spks) {
            ch = mics + spks;
            p = open_alsa_capture(name, &rate, ch, period, format);
        }
        if (!p) continue;
        unsigned int pick = 0;
        uint32_t peak = 0;
        if (!muted) probe_capture(p, *format, ch, mics, rate, &pick, &peak);
        if (muted || peak) {
            *used = name;
            *channels = ch;
            return p;
        }
        fprintf(stderr, "jarvis-vqe: %s (%u+%u) даёт постоянный уровень на всех микрофонах\n",
                name, mics, ch > mics ? ch - mics : 0);
        if (!silent && !direct) {
            silent = name;
            silent_ch = ch;
        }
        alsa_close(p);
    }
    // A cold codec can start later. Keep the firmware route open in this
    // case and report the absence of input separately from the VQE state.
    if (!g_running || !silent) return NULL;
    *used = silent;
    *channels = silent_ch;
    return open_alsa_capture(silent, &rate, *channels, period, format);
}

static uint64_t monotonic_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return 0;
    return (uint64_t)ts.tv_sec * 1000u + (uint64_t)(ts.tv_nsec / 1000000);
}

static int chunk_mics_flat(const void *buf, int fmt, unsigned int frames,
                           unsigned int total_ch, unsigned int mics) {
    if (!buf || frames == 0 || mics == 0 || mics > total_ch || mics > 16) return 0;
    int32_t lo[16], hi[16];
    for (unsigned int c = 0; c < mics; c++) {
        lo[c] = INT32_MAX;
        hi[c] = INT32_MIN;
    }
    if (fmt == ALSA_FORMAT_S32_LE) {
        const int32_t *src = (const int32_t *)buf;
        for (unsigned int i = 0; i < frames; i++) {
            for (unsigned int c = 0; c < mics; c++) {
                int32_t v = src[(size_t)i * total_ch + c];
                if (v < lo[c]) lo[c] = v;
                if (v > hi[c]) hi[c] = v;
            }
        }
    } else {
        const int16_t *src = (const int16_t *)buf;
        for (unsigned int i = 0; i < frames; i++) {
            for (unsigned int c = 0; c < mics; c++) {
                int32_t v = src[(size_t)i * total_ch + c];
                if (v < lo[c]) lo[c] = v;
                if (v > hi[c]) hi[c] = v;
            }
        }
    }
    for (unsigned int c = 0; c < mics; c++) {
        if (hi[c] > lo[c]) return 0;
    }
    return 1;
}

static int reopen_native_alsa(const char *pref_dev, const char *why,
                              unsigned int in_rate, uint32_t mics, uint32_t spks, uint32_t chunk,
                              snd_pcm_t **pcm, const char **used_dev,
                              unsigned int *total_ch, int *alsa_fmt,
                              size_t *raw_bytes_per_sample, vqe_state_t *st) {
    if (*pcm) {
        alsa_close(*pcm);
        *pcm = NULL;
    }
    unsigned int next_ch = mics + spks;
    int next_fmt = ALSA_FORMAT_S16_LE;
    const char *next_dev = *used_dev ? *used_dev : pref_dev;
    fprintf(stderr, "jarvis-vqe: переоткрытие ALSA (%s, device=%s)\n", why, pref_dev);
    snd_pcm_t *next = open_native_capture(pref_dev, in_rate, mics, spks, chunk, st->muted,
                                          &next_dev, &next_ch, &next_fmt);
    if (!next) return -1;
    *pcm = next;
    *used_dev = next_dev;
    *total_ch = next_ch;
    *alsa_fmt = next_fmt;
    *raw_bytes_per_sample = (next_fmt == ALSA_FORMAT_S32_LE) ? 4 : 2;
    st->device = next_dev;
    st->channels = next_ch;
    st->speaker_channels = speaker_count(next_ch, mics, spks);
    st->reason = (spks > 0 && next_ch <= mics) ? "no_reference" : "ok";
    st->reopens++;
    st->silent_ms = 0;
    return 0;
}

int main(int argc, char **argv) {
    const char *preset = DEFAULT_PRESET;
    const char *device = DEFAULT_DEVICE;
    const char *models = DEFAULT_MODELS;
    const char *mic_sock_path = DEFAULT_MIC_SOCK;
    const char *raw_sock_path = DEFAULT_RAW_SOCK;
    const char *ctl_sock_path = DEFAULT_CTL_SOCK;
    const char *multi_sock_path = DEFAULT_MULTI_SOCK;
    const char *ref_sock_path = DEFAULT_REF_SOCK;
    const char *log_path = NULL;
    int selftest = 0;
    int raw_only = 0;
    int parent_die = 0;
    int dev_explicit = 0;
    int models_explicit = 0;
    int gain_explicit = 0;
    int hpf_explicit = 0;
    const char *dump_path = NULL;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--selftest") == 0) selftest = 1;
        else if (strcmp(argv[i], "--raw-only") == 0) raw_only = 1;
        else if (strcmp(argv[i], "--parent-die") == 0) parent_die = 1;
        else if (strcmp(argv[i], "--preset") == 0 && i + 1 < argc) preset = argv[++i];
        else if (strcmp(argv[i], "--device") == 0 && i + 1 < argc) {
            device = argv[++i];
            dev_explicit = 1;
        }
        else if (strcmp(argv[i], "--models") == 0 && i + 1 < argc) {
            models = argv[++i];
            models_explicit = 1;
        }
        else if (strcmp(argv[i], "--mic-sock") == 0 && i + 1 < argc) mic_sock_path = argv[++i];
        else if (strcmp(argv[i], "--raw-sock") == 0 && i + 1 < argc) raw_sock_path = argv[++i];
        else if (strcmp(argv[i], "--ctl-sock") == 0 && i + 1 < argc) ctl_sock_path = argv[++i];
        else if (strcmp(argv[i], "--multi-sock") == 0 && i + 1 < argc) multi_sock_path = argv[++i];
        else if (strcmp(argv[i], "--ref-sock") == 0 && i + 1 < argc) ref_sock_path = argv[++i];
        else if (strcmp(argv[i], "--log") == 0 && i + 1 < argc) log_path = argv[++i];
        else if (strcmp(argv[i], "--input-fifo") == 0) {
            if (++i == argc || !*argv[i]) return 2;
            fifo_path = argv[i];
        }
        else if (strcmp(argv[i], "--gain-db") == 0 && i + 1 < argc) {
            mic_gain = mic_gain_from_db(argv[++i]);
            gain_explicit = 1;
        }
        else if (strcmp(argv[i], "--hpf") == 0) {
            mic_hpf_on = 1;
            hpf_explicit = 1;
        }
        else if (strcmp(argv[i], "--dump") == 0 && i + 1 < argc) dump_path = argv[++i];
    }
    /* The options of the external mic path also come from the environment: for start scripts
     * that do not assemble the command line (an OpenRC /etc/conf.d file). */
    if (!fifo_path || !*fifo_path) {
        fifo_path = getenv("JARVIS_VQE_INPUT");
        if (fifo_path && !*fifo_path) fifo_path = NULL;
    }
    if (!gain_explicit) {
        const char *v = getenv("JARVIS_VQE_GAIN_DB");
        if (v && *v) mic_gain = mic_gain_from_db(v);
    }
    if (!hpf_explicit) {
        const char *v = getenv("JARVIS_VQE_HPF");
        mic_hpf_on = v && atoi(v) > 0;
    }
    if (!mic_gain || (dump_path && !fifo_path)) return 2;
    if (fifo_path) raw_only = 1;

    if (log_path && *log_path) {
        if (!freopen(log_path, "a", stderr)) {
            /* keep existing stderr if log path unavailable */
        }
    }
    setvbuf(stderr, NULL, _IOLBF, 0);

    read_audio_profile();

    if (!dev_explicit) {
        const char *env_dev = getenv("JARVIS_VQE_DEVICE");
        if (env_dev && *env_dev) {
            device = env_dev;
            dev_explicit = 1;
        }
    }
    if (!dev_explicit && profile.device[0]) {
        device = profile.device;
    }
    if (!models_explicit) {
        if (profile.models[0]) models = profile.models;
        else if (access(models, R_OK | X_OK) != 0) models = "";
    }

    if (parent_die) {
        pid_t ppid = getppid();
        if (prctl(PR_SET_PDEATHSIG, SIGTERM) == 0 && getppid() != ppid) _exit(1);
    }

    signal(SIGTERM, on_signal);
    signal(SIGINT, on_signal);
    signal(SIGPIPE, SIG_IGN);

    vqe_create_abi_t vqe_abi = VQE_ABI_5;
    if (selftest) return probe_vqe(preset, models, 1, &vqe_abi);
    if (!raw_only) {
        int rc = probe_vqe(preset, models, 0, &vqe_abi);
        if (!g_running) return 0;
        if (rc != 0) {
            fprintf(stderr, "jarvis-vqe: самотест VQE не прошёл (код %d), перехожу на ALSA\n", rc);
            raw_only = 1;
        }
    }
    int vqe_lib_ok = !raw_only && load_vqe_libs() == 0;

    /* За чужой обработкой микрофона на плате ничего не открывается — libasound не нужна. */
    if (fifo_path) {
        mic_fifo_fd = mic_fifo_open(fifo_path);
        if (mic_fifo_fd < 0) return 2;
    }
    int dump_fd = mic_dump_open(dump_path);
    if (dump_path && dump_fd < 0) return 2;
    if (mic_fifo_fd < 0 && load_alsa_lib() != 0) return 2;

    uint32_t mics = 4, spks = 2, in_rate = 48000, out_rate = 16000, chunk = 512;
    char chosen_preset[64] = {0};
    void *vqe = NULL;
    if (vqe_lib_ok) {
        vqe = init_vqe_auto(preset, models, vqe_abi, 0, chosen_preset, sizeof(chosen_preset),
                            &mics, &spks, &in_rate, &out_rate, &chunk);
    } else {
        snprintf(chosen_preset, sizeof(chosen_preset), "raw");
    }

    int fallback_raw = 0;
    unsigned int total_ch = mics + spks;
    int alsa_fmt = ALSA_FORMAT_S16_LE;
    const char *used_dev = device;
    snd_pcm_t *pcm = NULL;
    unsigned int probed_ch = 0;
    uint32_t probed_peak = 0;

    if (mic_fifo_fd >= 0) {
        fallback_raw = 1;
        mics = total_ch = 1;
        spks = 0;
        used_dev = "fifo";
        in_rate = 16000;
        chunk = 160;
    }
    if (vqe) {
        fprintf(stderr, "jarvis-vqe: открываю ALSA %s (ch=%u rate=%u)\n", device, wide_channels(mics, spks), in_rate);
        pcm = open_native_capture(device, in_rate, mics, spks, chunk, 0, &used_dev, &total_ch, &alsa_fmt);
    }

    if (!pcm && mic_fifo_fd < 0) {
        if (vqe) {
            fprintf(stderr, "jarvis-vqe: не удалось открыть %u каналов ALSA, fallback raw capture\n", total_ch);
            vqe_free(vqe);
            vqe = NULL;
        } else if (raw_only) {
            fprintf(stderr, "jarvis-vqe: резервный захват ALSA без загрузки VQE\n");
        } else {
            fprintf(stderr, "jarvis-vqe: VQE init не удался — переход в сырой ALSA capture 16 кГц\n");
        }
        fallback_raw = 1;
        mics = 1;
        spks = 0;

        char dt[1024];
        read_device_tree(dt, sizeof(dt));
        int mini_board = is_mini_board(dt);
        int direct_mics = str_contains_ci(dt, "cucumber") || str_contains_ci(dt, "pickle") ||
                          str_contains_ci(dt, "bergamot") || mini_board ||
                          str_contains_ci(dt, "capsula-mini"); /* VK Capsula Mini (A113X, mainline port) */
        // On Mini 1 (axg_s420_v03, Linux 4.9.68), reopening dmicarray (ALSA loopback)
        // can hit "invalid toddr src" and hang the kernel. Try direct mics before dmicarray.
        const char *raw_devs[] = {
            dev_explicit ? device : NULL,
            mini_board ? "mics" : (direct_mics ? "dmicarray" : NULL),
            mini_board ? "plughw:0,1" : (direct_mics ? "mics" : device),
            mini_board ? "hw:0,1" : (direct_mics ? "plughw:0,1" : "mics"),
            mini_board ? "dmicarray" : (direct_mics ? "hw:0,1" : "dmicarray"),
            direct_mics ? device : "default",
            direct_mics ? "default" : "plughw:0,1",
            "hw:0,1", "plughw:0,0", "hw:0,0"
        };
        const unsigned int raw_rates[2] = { 16000, 48000 };
        const unsigned int mic_chs[5] = { 4, 2, 1, 8, 6 };
        const unsigned int std_chs[5] = { 1, 2, 4, 6, 8 };

        const char *silent_dev = NULL;
        unsigned int silent_rate = 0, silent_ch = 0;
        int has_silent_fb = 0;

        for (size_t di = 0; g_running && di < sizeof(raw_devs) / sizeof(*raw_devs) && !pcm; di++) {
            const char *cand = raw_devs[di];
            if (!cand || !*cand) continue;
            int dup = 0;
            for (size_t dj = 0; dj < di; dj++) {
                if (raw_devs[dj] && strcmp(raw_devs[dj], cand) == 0) {
                    dup = 1;
                    break;
                }
            }
            if (dup) continue;
            int mic_dev = direct_mics && (strcmp(cand, "mics") == 0 ||
                                          strcmp(cand, "plughw:0,1") == 0 ||
                                          strcmp(cand, "hw:0,1") == 0);
            const unsigned int *chs = mic_dev ? mic_chs : std_chs;
            for (int ri = 0; g_running && ri < 2 && !pcm; ri++) {
                for (int ci = 0; g_running && ci < 5 && !pcm; ci++) {
                    unsigned int try_rate = raw_rates[ri];
                    unsigned int try_ch = chs[ci];
                    snd_pcm_uframes_t try_period = try_rate / 100;
                    int try_fmt = ALSA_FORMAT_S16_LE;
                    snd_pcm_t *p = open_alsa_capture(cand, &try_rate, try_ch, try_period, &try_fmt);
                    if (!p) continue;
                    unsigned int best_ch = 0;
                    uint32_t best_peak = 0;
                    probe_capture(p, try_fmt, try_ch, try_ch, try_rate, &best_ch, &best_peak);
                    if (best_peak > 0) {
                        pcm = p;
                        used_dev = cand;
                        in_rate = try_rate;
                        total_ch = try_ch;
                        alsa_fmt = try_fmt;
                        probed_ch = best_ch;
                        probed_peak = best_peak;
                    } else {
                        fprintf(stderr, "jarvis-vqe: fallback %s (ch=%u rate=%u) дал тишину, пробую следующее\n",
                                cand, try_ch, try_rate);
                        if (!has_silent_fb) {
                            silent_dev = cand;
                            silent_rate = try_rate;
                            silent_ch = try_ch;
                            has_silent_fb = 1;
                        }
                        alsa_close(p);
                    }
                }
            }
        }
        if (!g_running) return 0;
        if (!pcm && has_silent_fb) {
            unsigned int reopen_rate = silent_rate;
            pcm = open_alsa_capture(silent_dev, &reopen_rate, silent_ch, silent_rate / 100, &alsa_fmt);
            if (pcm) {
                used_dev = silent_dev;
                in_rate = reopen_rate;
                total_ch = silent_ch;
                fprintf(stderr, "jarvis-vqe: fallback все кандидаты дали тишину, оставляю %s (ch=%u rate=%u)\n",
                        used_dev, total_ch, in_rate);
            }
        }
        if (!pcm) return 3;
        unsigned int r0 = in_rate >= 16000 ? (in_rate / 16000) : 1;
        if (r0 == 0) r0 = 1;
        chunk = 160 * r0;
    }

    unsigned int raw_ch = 0;
    int raw_ch_explicit = 0;
    const char *env_raw_ch = getenv("JARVIS_VQE_RAW_CH");
    if (env_raw_ch && *env_raw_ch) {
        int rc_idx = atoi(env_raw_ch);
        if (rc_idx >= 0 && (unsigned int)rc_idx < total_ch) {
            raw_ch = (unsigned int)rc_idx;
            raw_ch_explicit = 1;
        }
    } else if (fallback_raw && probed_peak > 0 && probed_ch < total_ch) {
        raw_ch = probed_ch;
    }

    struct sockaddr_un mic_dst, raw_dst, multi_dst;
    socklen_t mic_len = 0, raw_len = 0, multi_len = 0;
    int mic_fd = open_dgram_dest(mic_sock_path, &mic_dst, &mic_len);
    int raw_fd = open_dgram_dest(raw_sock_path, &raw_dst, &raw_len);
    int multi_fd = open_dgram_dest(multi_sock_path, &multi_dst, &multi_len);
    int ctl_fd = open_ctl_socket(ctl_sock_path);
    int ref_fd = open_ref_socket(ref_sock_path);
    sock_id_t ctl_id = {0}, ref_id = {0};
    if (ctl_fd >= 0) sock_remember(ctl_sock_path, &ctl_id);
    if (ref_fd >= 0) sock_remember(ref_sock_path, &ref_id);
    uint64_t sock_check_ms = monotonic_ms();
    ref_ring_t *ref_ring = calloc(1, sizeof(ref_ring_t));
    if (!ref_ring) return 4;
    ref_pick_t ref_pick = {0};

    char seen_path[256] = {0};
    size_t mlen = strlen(mic_sock_path);
    if (mlen > 0 && mlen + 6 <= sizeof(seen_path)) {
        memcpy(seen_path, mic_sock_path, mlen);
        memcpy(seen_path + mlen, ".seen", 6);
        unlink(seen_path);
    }
    int seen_written = 0;

    size_t raw_bytes_per_sample = (alsa_fmt == ALSA_FORMAT_S32_LE) ? 4 : 2;
    unsigned int mic_stat_ch = vqe ? mics : (total_ch < STAT_MAX_MICS ? total_ch : STAT_MAX_MICS);
    /* После переоткрытия раскладка может стать шире: буфер сразу под самую широкую. */
    const unsigned int widest = wide_channels(mics, spks);
    unsigned int buf_ch = total_ch > widest ? total_ch : widest;
    uint8_t *alsa_buf = malloc((size_t)chunk * buf_ch * sizeof(int32_t));
    float *mic_buf = malloc((size_t)(vqe ? mics : mic_stat_ch) * chunk * sizeof(float));
    float *spk_buf = spks ? malloc((size_t)spks * chunk * sizeof(float)) : NULL;
    float *ref_mono_buf = malloc((size_t)chunk * sizeof(float));
    int16_t *down_buf = malloc((size_t)chunk * sizeof(int16_t));
    if (!alsa_buf || !mic_buf || (spks && !spk_buf) || !ref_mono_buf || !down_buf) return 4;

    const char *reason = fallback_raw
        ? (raw_only ? "raw_only" : "fallback_raw")
        : (vqe && spks > 0 && total_ch <= mics ? "no_reference" : "ok");
    vqe_state_t st = {
        .vqe = vqe,
        .preset = chosen_preset,
        .device = used_dev,
        .reason = reason,
        .channels = total_ch,
        .mic_channels = vqe ? mics : total_ch,
        .speaker_channels = vqe ? speaker_count(total_ch, mics, spks) : 0,
        .rate = in_rate,
        .pick = raw_ch,
        .volume = 5,
        .asr_mode = 0,
        .muted = 0,
        .fallback_raw = fallback_raw,
    };
    fprintf(stderr, "jarvis-vqe: запущен (preset=%s, alsa=%s ch=%u rate=%u fmt=%s, fallback=%d, pick=%u)\n",
            chosen_preset, used_dev, total_ch, in_rate,
            alsa_fmt == ALSA_FORMAT_S32_LE ? "s32" : "s16", fallback_raw, raw_ch);

    unsigned int ratio = in_rate >= 16000 ? (in_rate / 16000) : 1;
    if (ratio == 0) ratio = 1;
    int raw_active = (probed_peak > 0);
    uint32_t raw_peaks[16] = {0};
    uint32_t raw_probe_frames = 0;
    raw_wake_filter_t raw_wake = {0};
    int legacy_midi = vqe && vqe_abi == VQE_ABI_4 && !strcmp(chosen_preset, "cucumber")
        && in_rate == 96000 && mics == 4;
    uint64_t echo_until = 0;
    float wake_buf[480]; /* 30 ms at 16 kHz */
    unsigned int consecutive_read_errs = 0;
    uint64_t last_reopen_ms = 0;

    while (g_running) {
        poll_ctl(ctl_fd, &st);
        if (monotonic_ms() - sock_check_ms >= 5000) {
            sock_check_ms = monotonic_ms();
            ctl_fd = sock_restore(ctl_fd, ctl_sock_path, &ctl_id, open_ctl_socket, "управляющий сокет");
            ref_fd = sock_restore(ref_fd, ref_sock_path, &ref_id, open_ref_socket, "сокет звука для эхоподавления");
        }

        snd_pcm_sframes_t got = mic_fifo_fd >= 0 ? mic_fifo_read(alsa_buf, chunk, st.muted) : alsa_readi(pcm, alsa_buf, chunk);
        if (got < 0 && mic_fifo_fd >= 0) break; /* из FIFO читают до сигнала остановки или фатальной ошибки */
        if (got < 0) {
            st.xruns++;
            consecutive_read_errs++;
            int rec = alsa_recover(pcm, (int)got, 1);
            if (rec < 0) {
                usleep(20000);
                rec = alsa_prepare(pcm);
            }
            if (st.vqe && (rec < 0 || consecutive_read_errs >= 10)) {
                uint64_t now = monotonic_ms();
                if (last_reopen_ms == 0 || now - last_reopen_ms >= 15000) {
                    last_reopen_ms = now;
                    if (reopen_native_alsa(device, "ошибка чтения ALSA", in_rate, mics, spks, chunk,
                                           &pcm, &used_dev, &total_ch, &alsa_fmt,
                                           &raw_bytes_per_sample, &st) != 0) {
                        fprintf(stderr, "jarvis-vqe: не удалось переоткрыть ALSA после ошибки чтения\n");
                        break;
                    }
                    consecutive_read_errs = 0;
                }
            }
            continue;
        }
        if (got == 0) continue;
        consecutive_read_errs = 0;
        uint32_t got_frames = (uint32_t)got;
        if (got_frames > chunk) got_frames = chunk;
        if (st.vqe && got_frames != chunk) {
            uint32_t filled = got_frames;
            int read_errs = 0;
            while (filled < chunk && g_running && read_errs < 4) {
                snd_pcm_sframes_t more = alsa_readi(
                    pcm,
                    alsa_buf + (size_t)filled * total_ch * raw_bytes_per_sample,
                    chunk - filled
                );
                if (more <= 0) {
                    read_errs++;
                    if (more < 0) alsa_recover(pcm, (int)more, 1);
                    else usleep(2000);
                    continue;
                }
                filled += (uint32_t)more;
            }
            if (filled < chunk) {
                consecutive_read_errs++;
                continue;
            }
            got_frames = chunk;
        }
        st.frames++;

        /* Measure the ADC before the software mute. No audio leaves a muted
         * capture. This counter lets Mini report the physical button release. */
        if (chunk_mics_flat(alsa_buf, alsa_fmt, got_frames, total_ch, mic_stat_ch)) {
            uint64_t add_ms = ((uint64_t)got_frames * 1000u) / (in_rate ? in_rate : 16000u);
            st.silent_ms += add_ms ? add_ms : 1u;
        } else {
            st.silent_ms = 0;
        }
        if (st.vqe) {
            if (!st.muted && st.silent_ms >= 5000) {
                    uint64_t now = monotonic_ms();
                    if (last_reopen_ms == 0 || now - last_reopen_ms >= 15000) {
                        fprintf(stderr, "jarvis-vqe: микрофоны дают постоянный уровень %llu мс\n",
                                (unsigned long long)st.silent_ms);
                        last_reopen_ms = now;
                        if (reopen_native_alsa(device, "тишина микрофонов", in_rate, mics, spks, chunk,
                                               &pcm, &used_dev, &total_ch, &alsa_fmt,
                                               &raw_bytes_per_sample, &st) != 0) {
                            fprintf(stderr, "jarvis-vqe: не удалось переоткрыть ALSA после тишины\n");
                            break;
                        }
                        continue;
                    }
            }
            const uint32_t spk_at = speaker_offset(total_ch, mics, spks);
            const float inv16 = 1.0f / 32768.0f;
            const float inv32 = 1.0f / 2147483648.0f;
            if (alsa_fmt == ALSA_FORMAT_S32_LE) {
                const int32_t *src = (const int32_t *)alsa_buf;
                for (uint32_t i = 0; i < chunk; i++) {
                    for (uint32_t c = 0; c < mics; c++)
                        mic_buf[(size_t)i * mics + c] = (float)src[(size_t)i * total_ch + c] * inv32;
                    for (uint32_t c = 0; c < spks; c++)
                        spk_buf[(size_t)i * spks + c] = (spk_at + c < total_ch) ? (float)src[(size_t)i * total_ch + spk_at + c] * inv32 : 0.0f;
                }
            } else {
                const int16_t *src = (const int16_t *)alsa_buf;
                for (uint32_t i = 0; i < chunk; i++) {
                    for (uint32_t c = 0; c < mics; c++)
                        mic_buf[(size_t)i * mics + c] = (float)src[(size_t)i * total_ch + c] * inv16;
                    for (uint32_t c = 0; c < spks; c++)
                        spk_buf[(size_t)i * spks + c] = (spk_at + c < total_ch) ? (float)src[(size_t)i * total_ch + spk_at + c] * inv16 : 0.0f;
                }
            }

            drain_ref_sock(ref_fd, ref_ring);
            size_t ref_samples = pull_ref_samples(ref_ring, ref_mono_buf, chunk, in_rate);
            uint64_t now_ref_ms = monotonic_ms();
            st.ref_packets = ref_ring->packets;
            st.ref_active = ref_ring->last_rx_ms > 0 && now_ref_ms >= ref_ring->last_rx_ms && (now_ref_ms - ref_ring->last_rx_ms) < 1000u;
            int hw_spk_active = 0;
            if (spks > 0 && spk_buf) {
                if (total_ch > mics) {
                    double sum = 0.0, sq = 0.0;
                    size_t n_spk = (size_t)chunk * spks;
                    for (size_t i = 0; i < n_spk; i++) {
                        double s = spk_buf[i];
                        sum += s;
                        sq += s * s;
                    }
                    double mean = sum / (double)n_spk;
                    double var = sq / (double)n_spk - mean * mean;
                    if (var > 1e-8) hw_spk_active = 1;
                }
                /* Карту переоткрыли без канала динамика: дальше только программный звук. */
                if (total_ch <= mics) ref_pick = (ref_pick_t){.alone_us = SOFT_REF_AFTER_US};
                if (use_soft_ref(&ref_pick, hw_spk_active, ref_mono_buf, chunk, in_rate) && ref_samples > 0) {
                    for (uint32_t i = 0; i < chunk; i++) {
                        float v = ref_mono_buf[i];
                        for (uint32_t c = 0; c < spks; c++) {
                            spk_buf[(size_t)i * spks + c] = v;
                        }
                    }
                }
            }

            mic_stat_feed(&g_mic_stat, mic_buf, mics, spk_buf, spks, chunk, in_rate);
            hide_speaker_from_dead_mics(spk_buf, (size_t)spks * chunk, st.silent_ms);

            if (hw_spk_active || st.ref_active || ref_samples || st.asr_mode)
                echo_until = now_ref_ms + 600;
            st.direct_wake = legacy_midi && !st.muted && now_ref_ms >= echo_until
                && chunk % ratio == 0 && chunk / ratio <= sizeof(wake_buf) / sizeof(*wake_buf);
            if (st.direct_wake) {
                midi_wake_samples(&raw_wake, mic_buf, mics, ratio, wake_buf, chunk / ratio);
            } else {
                raw_wake = (raw_wake_filter_t){0};
            }

            void *err = vqe_process(st.vqe, mic_buf, (size_t)mics * chunk,
                                    spk_buf ? spk_buf : mic_buf, (size_t)spks * chunk);
            if (err) {
                log_vqe_err("Process", err);
                continue;
            }

            const float *vqe0 = NULL;
            size_t vqe0_n = 0;
            err = vqe_get_out(st.vqe, 6, 0, &vqe0, &vqe0_n);
            if (!err && vqe0 && vqe0_n > 0 && vqe0_n <= 4096) {
                if (vqe0_n != chunk / ratio) st.direct_wake = 0;
                if (multi_fd >= 0) {
                    const float *bnr = NULL, *sync = NULL;
                    size_t bnr_n = 0, sync_n = 0;
                    void *e2 = vqe_get_out(st.vqe, 8, 0, &bnr, &bnr_n);
                    if (e2) {
                        if (vqe_err_free) vqe_err_free(e2);
                        bnr = NULL;
                    }
                    e2 = vqe_get_out(st.vqe, 2, 0, &sync, &sync_n);
                    if (e2) {
                        if (vqe_err_free) vqe_err_free(e2);
                        sync = NULL;
                    }
                    send_multi_f32(multi_fd, &multi_dst, multi_len, vqe0,
                                   st.direct_wake ? wake_buf : (bnr && bnr_n == vqe0_n ? bnr : vqe0),
                                   sync && sync_n == vqe0_n ? sync : vqe0, vqe0_n, st.muted, st.direct_wake);
                }
                /* The main packet wakes the consumer of both queues. */
                if (send_pcm_f32(mic_fd, &mic_dst, mic_len, vqe0, vqe0_n, st.muted)) {
                    mark_seen_once(&seen_written, seen_path, chosen_preset, used_dev, total_ch, in_rate, fallback_raw, 0);
                }
            } else if (err && vqe_err_free) vqe_err_free(err);

            if (raw_fd >= 0) {
                const float *raw0 = NULL;
                size_t raw0_n = 0;
                err = vqe_get_out(st.vqe, 1, 0, &raw0, &raw0_n);
                if (!err && raw0 && raw0_n > 0 && raw0_n <= 4096) {
                    send_pcm_f32(raw_fd, &raw_dst, raw_len, raw0, raw0_n, st.muted);
                } else if (err && vqe_err_free) vqe_err_free(err);
            }
        } else {
            drain_ref_sock(ref_fd, ref_ring);
            st.ref_packets = ref_ring->packets;
            uint64_t now_ref_ms = monotonic_ms();
            st.ref_active = ref_ring->last_rx_ms > 0 && now_ref_ms >= ref_ring->last_rx_ms && (now_ref_ms - ref_ring->last_rx_ms) < 1000u;
            const float inv16 = 1.0f / 32768.0f;
            const float inv32 = 1.0f / 2147483648.0f;
            if (alsa_fmt == ALSA_FORMAT_S32_LE) {
                const int32_t *src = (const int32_t *)alsa_buf;
                for (uint32_t i = 0; i < got_frames; i++) {
                    for (uint32_t c = 0; c < mic_stat_ch; c++) {
                        mic_buf[(size_t)i * mic_stat_ch + c] = (float)src[(size_t)i * total_ch + c] * inv32;
                    }
                    if (!raw_active && !raw_ch_explicit && total_ch > 1) {
                        unsigned int track_ch = total_ch < 16 ? total_ch : 16;
                        for (unsigned int c = 0; c < track_ch; c++) {
                            int32_t v = src[(size_t)i * total_ch + c] >> 16;
                            uint32_t av = (uint32_t)(v < 0 ? -v : v);
                            if (av > raw_peaks[c]) raw_peaks[c] = av;
                        }
                    }
                }
            } else {
                const int16_t *src = (const int16_t *)alsa_buf;
                for (uint32_t i = 0; i < got_frames; i++) {
                    for (uint32_t c = 0; c < mic_stat_ch; c++) {
                        mic_buf[(size_t)i * mic_stat_ch + c] = (float)src[(size_t)i * total_ch + c] * inv16;
                    }
                    if (!raw_active && !raw_ch_explicit && total_ch > 1) {
                        unsigned int track_ch = total_ch < 16 ? total_ch : 16;
                        for (unsigned int c = 0; c < track_ch; c++) {
                            int32_t v = src[(size_t)i * total_ch + c];
                            uint32_t av = (uint32_t)(v < 0 ? -v : v);
                            if (av > raw_peaks[c]) raw_peaks[c] = av;
                        }
                    }
                }
            }

            if (!raw_active && !raw_ch_explicit && total_ch > 1) {
                raw_probe_frames += got_frames;
                if (raw_peaks[raw_ch] > 0) {
                    raw_active = 1;
                } else if (raw_probe_frames >= in_rate) {
                    unsigned int track_ch = total_ch < 16 ? total_ch : 16;
                    unsigned int best = raw_ch;
                    uint32_t best_pk = 0;
                    for (unsigned int c = 0; c < track_ch; c++) {
                        if (raw_peaks[c] > best_pk) {
                            best_pk = raw_peaks[c];
                            best = c;
                        }
                    }
                    if (best_pk > 16 && best != raw_ch) {
                        raw_ch = best;
                        st.pick = raw_ch;
                        raw_active = 1;
                        seen_written = 0;
                        fprintf(stderr, "jarvis-vqe: fallback переключился на активный канал %u (peak=%u)\n",
                                raw_ch, best_pk);
                    }
                    memset(raw_peaks, 0, sizeof(raw_peaks));
                    raw_probe_frames = 0;
                }
            }

            if (mic_fifo_fd < 0) mic_stat_feed(&g_mic_stat, mic_buf, mic_stat_ch, NULL, 0, got_frames, in_rate);

            size_t out_n = 0;
            if (alsa_fmt == ALSA_FORMAT_S32_LE) {
                const int32_t *src = (const int32_t *)alsa_buf;
                for (uint32_t i = 0; i + ratio <= got_frames; i += ratio) {
                    int64_t sum = 0;
                    for (uint32_t k = 0; k < ratio; k++) {
                        sum += (int64_t)(src[(size_t)(i + k) * total_ch + raw_ch] >> 16);
                    }
                    int64_t avg = sum / (int64_t)ratio;
                    if (avg > 32767) avg = 32767;
                    if (avg < -32768) avg = -32768;
                    down_buf[out_n++] = (int16_t)avg;
                }
            } else {
                const int16_t *src = (const int16_t *)alsa_buf;
                for (uint32_t i = 0; i + ratio <= got_frames; i += ratio) {
                    int64_t sum = 0;
                    for (uint32_t k = 0; k < ratio; k++) {
                        sum += (int64_t)src[(size_t)(i + k) * total_ch + raw_ch];
                    }
                    int64_t avg = sum / (int64_t)ratio;
                    if (avg > 32767) avg = 32767;
                    if (avg < -32768) avg = -32768;
                    down_buf[out_n++] = (int16_t)avg;
                }
            }
            mic_apply_gain(down_buf, out_n);
            mic_hpf(down_buf, out_n);
            send_raw_wake(multi_fd, &multi_dst, multi_len, &raw_wake, down_buf, out_n, st.muted);
            if (!st.muted) mic_dump_write(dump_fd, down_buf, out_n);
            if (send_pcm_s16(mic_fd, &mic_dst, mic_len, down_buf, out_n, st.muted)) {
                mark_seen_once(&seen_written, seen_path, chosen_preset, used_dev, total_ch, in_rate, fallback_raw, raw_ch);
            }
            send_pcm_s16(raw_fd, &raw_dst, raw_len, down_buf, out_n, st.muted);
        }
    }

    sock_close(ctl_fd, ctl_sock_path, &ctl_id);
    sock_close(ref_fd, ref_sock_path, &ref_id);
    if (mic_fd >= 0) close(mic_fd);
    if (raw_fd >= 0) close(raw_fd);
    if (multi_fd >= 0) close(multi_fd);
    if (pcm) alsa_close(pcm);
    if (mic_fifo_fd >= 0) close(mic_fifo_fd);
    if (dump_fd >= 0) close(dump_fd);
    if (vqe) vqe_free(vqe);
    free(alsa_buf);
    free(mic_buf);
    free(spk_buf);
    free(ref_mono_buf);
    free(ref_ring);
    free(down_buf);
    return 0;
}
