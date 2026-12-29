/*
 * jarvis_bio — локальный голосовой анализ и контрактивация на базе штатного TFLite Станции.
 *
 * Динамически загружает /system/vendor/quasar/libs/libtflite.so (и libiconv.so).
 * Модели берутся только с устройства (в репозиторий не включаются):
 *   --bio : stdin [u32_le n][s16le 16кГц mono] или raw s16le -> JSON {"ok":true,"emb":[...],"age":...,"gender":...,"frames":...}
 *   --ca [<raw_pcm>] : без аргумента — stdin [u32_le n][vqe n*i16][raw n*i16]; с файлом — stdin (vqe) + raw_pcm -> JSON {"ok":true,"score":...}
 *   --selftest : проверка загрузки и инференса всех моделей, вывод форм тензоров в JSON.
 * Если в прошивке нет библиотеки или модель ей не подходит, берёт libtflite.so и bio_lingware/ рядом с собой
 * и модель, которую скачала Алиса. Почему не вышло, пишет в stderr строкой «jarvis-bio: …».
 */
#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <dlfcn.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define QUASAR_LIBS "/system/vendor/quasar/libs/"
#ifndef DEFAULT_BIO_DIR
#define DEFAULT_BIO_DIR "/system/vendor/quasar/bio_lingware"
#endif
/* Сюда Алиса скачивает модель поновее, в папку со случайным именем. */
#ifndef CUSTOM_BIO_DIR
#define CUSTOM_BIO_DIR "/data/quasar/data/custom_bio_lingware"
#endif
#define FRONTEND "/tflite-online-ecapa-tdnn-frontend"
#define DEFAULT_CA_MODEL "/system/vendor/quasar/spotter_models/counteractivation/counteractivation-features/local-ab1-tiny-husky-53.tflite"

typedef void *TfModel;
typedef void *TfOpts;
typedef void *TfResolver;
typedef void *TfInterp;
typedef void *TfTensor;

static TfModel (*tf_model_file)(const char *);
static void (*tf_model_del)(TfModel);
static TfOpts (*tf_opts_new)(void);
static void (*tf_opts_threads)(TfOpts, int32_t);
static void (*tf_opts_del)(TfOpts);
static TfResolver (*tf_resolver_new)(const char *);
static void (*tf_resolver_add_custom)(TfResolver);
static void (*tf_resolver_del)(TfResolver);
/* Порядок аргументов подтверждён в libtflite.so @ 001468a8: (model, custom_resolver, options) */
static TfInterp (*tf_interp_custom)(TfModel, TfResolver, TfOpts);
static TfInterp (*tf_interp_new)(TfModel, TfOpts);
static void (*tf_interp_del)(TfInterp);
static int (*tf_alloc)(TfInterp);
static int (*tf_resize)(TfInterp, int32_t, const int32_t *, int32_t);
static int (*tf_invoke)(TfInterp);
static int32_t (*tf_in_count)(TfInterp);
static TfTensor (*tf_in_tensor)(TfInterp, int32_t);
static int32_t (*tf_out_count)(TfInterp);
static const void *(*tf_out_tensor)(TfInterp, int32_t);
static int (*tf_t_type)(const void *);
static int32_t (*tf_t_ndims)(const void *);
static int32_t (*tf_t_dim)(const void *, int32_t);
static size_t (*tf_t_bytes)(const void *);
static int (*tf_t_copy_in)(TfTensor, const void *, size_t);
static int (*tf_t_copy_out)(const void *, void *, size_t);

#define TFL_SYM(v, name, req)                                              \
    do {                                                                   \
        *(void **)&(v) = dlsym(lib, (name));                               \
        if ((req) && !(v)) {                                               \
            fprintf(stderr, "jarvis-bio: нет символа %s\n", (name));       \
            return -1;                                                     \
        }                                                                  \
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

/* Ответ программы. Библиотека пишет свои ошибки и в stdout, поэтому ответ идёт отдельно от них. */
static FILE *out;
/* Папка самой программы: туда владелец может положить свою библиотеку и модель. */
static char own_dir[400];
static char lib_path[512], lib_error[400];

static void find_own_dir(void) {
    ssize_t n = readlink("/proc/self/exe", own_dir, sizeof(own_dir) - 1);
    own_dir[n > 0 ? n : 0] = '\0';
    char *slash = strrchr(own_dir, '/');
    if (slash) *slash = '\0';
}

static void *open_lib_in(const char *dir, const char *name) {
    if (!dir || !*dir) return NULL;
    char p[512];
    snprintf(p, sizeof(p), "%s/%s", dir, name);
    if (access(p, R_OK) != 0) return NULL;
    void *lib = dlopen(p, RTLD_NOW | RTLD_GLOBAL);
    if (strcmp(name, "libtflite.so") == 0) {
        if (lib) snprintf(lib_path, sizeof(lib_path), "%s", p);
        else if (!lib_error[0]) snprintf(lib_error, sizeof(lib_error), "%s", dlerror());
    }
    return lib;
}

static int load_tflite(void) {
    const char *dir = getenv("JARVIS_QUASAR_LIBS");
    if (!(dir && *dir && open_lib_in(dir, "libiconv.so"))) {
        for (int i = 0; LIB_DIRS[i]; i++) {
            if (open_lib_in(LIB_DIRS[i], "libiconv.so")) break;
        }
    }

    void *lib = NULL;
    const char *override = getenv("JARVIS_TFLITE_LIB");
    if (override && *override) {
        lib = dlopen(override, RTLD_NOW | RTLD_GLOBAL);
        if (!lib) {
            fprintf(stderr, "jarvis-bio: dlopen %s: %s\n", override, dlerror());
            return -1;
        }
        snprintf(lib_path, sizeof(lib_path), "%s", override);
    } else {
        if (dir && *dir) lib = open_lib_in(dir, "libtflite.so");
        for (int i = 0; !lib && LIB_DIRS[i]; i++) {
            lib = open_lib_in(LIB_DIRS[i], "libtflite.so");
        }
        if (!lib && (lib = dlopen("libtflite.so", RTLD_NOW | RTLD_GLOBAL))) snprintf(lib_path, sizeof(lib_path), "libtflite.so");
        if (!lib) lib = open_lib_in(own_dir, "libtflite.so");
        if (!lib) {
            if (lib_error[0]) fprintf(stderr, "jarvis-bio: libtflite.so не открылась: %s\n", lib_error);
            else fprintf(stderr, "jarvis-bio: в прошивке этой колонки нет libtflite.so, без неё голос не узнать. Свою можно положить в %s\n", own_dir);
            return -1;
        }
    }

    TFL_SYM(tf_model_file, "TfLiteModelCreateFromFile", 1);
    TFL_SYM(tf_model_del, "TfLiteModelDelete", 1);
    TFL_SYM(tf_opts_new, "TfLiteInterpreterOptionsCreate", 1);
    TFL_SYM(tf_opts_threads, "TfLiteInterpreterOptionsSetNumThreads", 1);
    TFL_SYM(tf_opts_del, "TfLiteInterpreterOptionsDelete", 1);
    TFL_SYM(tf_interp_new, "TfLiteInterpreterCreate", 1);
    TFL_SYM(tf_interp_del, "TfLiteInterpreterDelete", 1);
    TFL_SYM(tf_alloc, "TfLiteInterpreterAllocateTensors", 1);
    TFL_SYM(tf_resize, "TfLiteInterpreterResizeInputTensor", 1);
    TFL_SYM(tf_invoke, "TfLiteInterpreterInvoke", 1);
    TFL_SYM(tf_in_count, "TfLiteInterpreterGetInputTensorCount", 1);
    TFL_SYM(tf_in_tensor, "TfLiteInterpreterGetInputTensor", 1);
    TFL_SYM(tf_out_count, "TfLiteInterpreterGetOutputTensorCount", 1);
    TFL_SYM(tf_out_tensor, "TfLiteInterpreterGetOutputTensor", 1);
    TFL_SYM(tf_t_type, "TfLiteTensorType", 1);
    TFL_SYM(tf_t_ndims, "TfLiteTensorNumDims", 1);
    TFL_SYM(tf_t_dim, "TfLiteTensorDim", 1);
    TFL_SYM(tf_t_bytes, "TfLiteTensorByteSize", 1);
    TFL_SYM(tf_t_copy_in, "TfLiteTensorCopyFromBuffer", 1);
    TFL_SYM(tf_t_copy_out, "TfLiteTensorCopyToBuffer", 1);

    TFL_SYM(tf_resolver_new, "TfLiteCustomOpResolverCreate", 0);
    TFL_SYM(tf_resolver_add_custom, "TfLiteAddCustomOpsRegistrators", 0);
    TFL_SYM(tf_resolver_del, "TfLiteCustomOpResolverDelete", 0);
    TFL_SYM(tf_interp_custom, "TfLiteInterpreterCreateWithCustomResolver", 0);
    return 0;
}

typedef struct {
    TfModel model;
    TfResolver resolver;
    TfOpts opts;
    TfInterp interp;
} tf_bundle_t;

static void tf_bundle_free(tf_bundle_t *b) {
    if (!b) return;
    if (b->interp) tf_interp_del(b->interp);
    if (b->opts) tf_opts_del(b->opts);
    if (b->resolver && tf_resolver_del) tf_resolver_del(b->resolver);
    if (b->model) tf_model_del(b->model);
    memset(b, 0, sizeof(*b));
}

static int tf_bundle_open(tf_bundle_t *b, const char *path, const char *resolver_tag) {
    memset(b, 0, sizeof(*b));
    if (!path || access(path, R_OK) != 0) return -1;
    b->model = tf_model_file(path);
    if (!b->model) return -2;
    b->opts = tf_opts_new();
    if (b->opts) tf_opts_threads(b->opts, 1);

    /* Yandex libtflite.so: TfLiteInterpreterCreate имеет stub fn_146208 (*resolver=0), поэтому
     * всегда используем TfLiteCustomOpResolverCreate(tag) + TfLiteInterpreterCreateWithCustomResolver. */
    if (b->opts && tf_resolver_add_custom) tf_resolver_add_custom(b->opts);
    if (tf_resolver_new && tf_interp_custom) {
        b->resolver = tf_resolver_new(resolver_tag);
        if (!b->resolver && resolver_tag != NULL) b->resolver = tf_resolver_new(NULL);
        if (!b->resolver && (resolver_tag == NULL || strcmp(resolver_tag, "next") != 0)) {
            b->resolver = tf_resolver_new("next");
        }
        if (b->resolver) b->interp = tf_interp_custom(b->model, b->resolver, b->opts);
    }
    if (!b->interp) {
        tf_bundle_free(b);
        return -3;
    }
    if (tf_alloc(b->interp) != 0) {
        tf_bundle_free(b);
        return -4;
    }
    return 0;
}

typedef struct {
    char dir[400];
    char tag[65]; /* метка модели: голоса, записанные разными моделями, сравнивать нельзя */
    int stock;    /* модель из прошивки */
} bio_model_t;

static size_t read_text(const char *dir, const char *name, char *buf, size_t cap) {
    char p[512];
    snprintf(p, sizeof(p), "%s%s", dir, name);
    FILE *f = fopen(p, "rb");
    size_t n = f ? fread(buf, 1, cap - 1, f) : 0;
    if (f) fclose(f);
    buf[n] = '\0';
    return n;
}

/* Значение ключа в плоском JSON из прошивки. NULL, если ключа нет. */
static const char *json_value(const char *text, const char *key) {
    char quoted[64];
    snprintf(quoted, sizeof(quoted), "\"%s\"", key);
    const char *at = strstr(text, quoted);
    at = at ? strchr(at + strlen(quoted), ':') : NULL;
    return at ? at + 1 + strspn(at + 1, " \t\r\n") : NULL;
}

static void read_tag(bio_model_t *m) {
    char text[4096];
    read_text(m->dir, FRONTEND "/config.json", text, sizeof(text));
    const char *v = json_value(text, "compatibility-tag");
    size_t n = 0;
    if (v && *v == '"') {
        for (v++; n < sizeof(m->tag) - 1 && (isalnum((unsigned char)*v) || strchr("._-", *v)) && *v; v++) m->tag[n++] = *v;
    }
    m->tag[n] = '\0';
}

/* Кадры считаем только по 40 мс через 24 мс: с другими модель вернёт бессмыслицу. */
static int frames_fit(const char *dir) {
    char text[4096];
    read_text(dir, "/features_config.json", text, sizeof(text));
    const char *length = json_value(text, "frame-length"), *shift = json_value(text, "frame-shift");
    return (!length || strtod(length, NULL) == 40.0) && (!shift || strtod(shift, NULL) == 24.0);
}

static int has_models(const char *dir) {
    char p[512];
    snprintf(p, sizeof(p), "%s" FRONTEND "/body.tflite", dir);
    if (access(p, R_OK) != 0) return 0;
    snprintf(p, sizeof(p), "%s" FRONTEND "/head.tflite", dir);
    return access(p, R_OK) == 0;
}

/* Самая новая модель из скачанных Алисой. */
static void newest_custom(char *dir, size_t cap) {
    dir[0] = '\0';
    DIR *d = opendir(CUSTOM_BIO_DIR);
    if (!d) return;
    time_t newest = 0;
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        char p[400];
        struct stat st;
        if (strcmp(e->d_name, "..") == 0) continue;
        if (snprintf(p, sizeof(p), "%s/%s", CUSTOM_BIO_DIR, e->d_name) >= (int)sizeof(p)) continue;
        if (!has_models(p) || stat(p, &st) != 0 || (dir[0] && st.st_mtime <= newest)) continue;
        newest = st.st_mtime;
        snprintf(dir, cap, "%s", p);
    }
    closedir(d);
}

/* Открыть первую подходящую модель: владельца, прошивки, скачанную Алисой. На колонке, где всё работало,
 * папки владельца нет, и модель остаётся прежней.
 * 0 — открыта, -2 — подходящей нет, -7 — не хватило памяти: другую модель из-за этого не берём. */
static int open_models(const char *only, bio_model_t *m, tf_bundle_t *body, tf_bundle_t *head) {
    char dirs[3][400] = {{0}};
    char why[600] = "";
    int count = 1;
    if (only) {
        snprintf(dirs[0], sizeof(dirs[0]), "%s", only);
    } else {
        count = 3;
        if (own_dir[0]) snprintf(dirs[0], sizeof(dirs[0]), "%.380s/bio_lingware", own_dir);
        snprintf(dirs[1], sizeof(dirs[1]), "%s", DEFAULT_BIO_DIR);
        newest_custom(dirs[2], sizeof(dirs[2]));
    }
    for (int i = 0; i < count; i++) {
        const char *dir = dirs[i], *reason = NULL;
        if (!dir[0] || !has_models(dir)) continue;
        int stock = strcmp(dir, DEFAULT_BIO_DIR) == 0;
        if (!only && !stock && !frames_fit(dir)) {
            reason = "рассчитана на другие кадры";
        } else {
            char p[512];
            snprintf(p, sizeof(p), "%.380s" FRONTEND "/body.tflite", dir);
            int rc = tf_bundle_open(body, p, "next");
            snprintf(p, sizeof(p), "%.380s" FRONTEND "/head.tflite", dir);
            if (rc == 0) rc = tf_bundle_open(head, p, "next");
            const void *in = rc == 0 ? tf_in_tensor(body->interp, 0) : NULL;
            if (rc == 0 && (stock || (tf_t_ndims(in) > 0 && tf_t_dim(in, tf_t_ndims(in) - 1) == 80))) {
                snprintf(m->dir, sizeof(m->dir), "%.380s", dir);
                m->stock = stock;
                read_tag(m);
                return 0;
            }
            tf_bundle_free(body);
            tf_bundle_free(head);
            if (rc == -4) {
                fprintf(stderr, "jarvis-bio: модели голоса не хватило памяти\n");
                return -7;
            }
            reason = rc == 0 ? "ждёт другой звук" : "не подходит этой libtflite.so";
        }
        size_t used = strlen(why);
        snprintf(why + used, sizeof(why) - used, "%s%.150s %s", used ? "; " : "", dir, reason);
    }
    fprintf(stderr, "jarvis-bio: модель голоса не открылась: %s\n", why[0] ? why : "на колонке её нет");
    return -2;
}

/* Калибровочное / Kaldi log-mel Fbank преобразование для 16 кГц моно. */
static float hz_to_mel(float hz) { return 1127.0f * logf(1.0f + hz / 700.0f); }
static float mel_to_hz(float mel) { return 700.0f * (expf(mel / 1127.0f) - 1.0f); }

static void fft_radix2(float *re, float *im, int n) {
    int j = 0;
    for (int i = 0; i < n; i++) {
        if (i < j) {
            float tr = re[i], ti = im[i];
            re[i] = re[j]; im[i] = im[j];
            re[j] = tr; im[j] = ti;
        }
        int m = n >> 1;
        while (m >= 1 && j >= m) { j -= m; m >>= 1; }
        j += m;
    }
    for (int len = 2; len <= n; len <<= 1) {
        float ang = -2.0f * 3.14159265358979f / (float)len;
        float wlen_r = cosf(ang), wlen_i = sinf(ang);
        for (int i = 0; i < n; i += len) {
            float wr = 1.0f, wi = 0.0f;
            for (int k = 0; k < len / 2; k++) {
                int u = i + k, v = i + k + len / 2;
                float vr = re[v] * wr - im[v] * wi;
                float vi = re[v] * wi + im[v] * wr;
                re[v] = re[u] - vr; im[v] = im[u] - vi;
                re[u] += vr; im[u] += vi;
                float nwr = wr * wlen_r - wi * wlen_i;
                wi = wr * wlen_i + wi * wlen_r;
                wr = nwr;
            }
        }
    }
}

static int compute_fbank(const int16_t *pcm, size_t n_samples,
                         int frame_len, int frame_shift, int n_mels,
                         float low_hz, float high_hz,
                         float **out_feats, int *out_frames) {
    if (!pcm || n_samples < (size_t)frame_len || n_mels <= 0 || n_mels > 128) return 0;
    int n_frames = (int)((n_samples - (size_t)frame_len) / (size_t)frame_shift) + 1;
    if (n_frames <= 0) return 0;

    int fft_n = 512;
    while (fft_n < frame_len) fft_n <<= 1;
    int n_bins = fft_n / 2 + 1;

    float *feats = malloc((size_t)n_frames * (size_t)n_mels * sizeof(float));
    float *win = malloc((size_t)frame_len * sizeof(float));
    float *re = malloc((size_t)fft_n * sizeof(float));
    float *im = malloc((size_t)fft_n * sizeof(float));
    float *pow_spec = malloc((size_t)n_bins * sizeof(float));
    float *mel_pts = malloc((size_t)(n_mels + 2) * sizeof(float));
    if (!feats || !win || !re || !im || !pow_spec || !mel_pts) {
        free(feats); free(win); free(re); free(im); free(pow_spec); free(mel_pts);
        return -1;
    }

    for (int i = 0; i < frame_len; i++) {
        win[i] = 0.54f - 0.46f * cosf(2.0f * 3.14159265358979f * (float)i / (float)(frame_len - 1));
    }
    float mel_lo = hz_to_mel(low_hz);
    float mel_hi = hz_to_mel(high_hz);
    for (int m = 0; m < n_mels + 2; m++) {
        mel_pts[m] = mel_to_hz(mel_lo + (mel_hi - mel_lo) * (float)m / (float)(n_mels + 1));
    }

    const float fft_bin_hz = 16000.0f / (float)fft_n;
    for (int f = 0; f < n_frames; f++) {
        size_t start = (size_t)f * (size_t)frame_shift;
        float mean = 0.0f;
        for (int i = 0; i < frame_len; i++) mean += (float)pcm[start + i];
        mean /= (float)frame_len;

        float prev = (float)pcm[start] - mean;
        for (int i = 0; i < frame_len; i++) {
            float cur = (float)pcm[start + i] - mean;
            float pre = (i == 0) ? cur * (1.0f - 0.97f) : (cur - 0.97f * prev);
            prev = cur;
            re[i] = pre * win[i];
            im[i] = 0.0f;
        }
        for (int i = frame_len; i < fft_n; i++) { re[i] = 0.0f; im[i] = 0.0f; }

        fft_radix2(re, im, fft_n);
        for (int k = 0; k < n_bins; k++) {
            pow_spec[k] = re[k] * re[k] + im[k] * im[k];
        }
        for (int m = 0; m < n_mels; m++) {
            float f_lo = mel_pts[m], f_ctr = mel_pts[m + 1], f_hi = mel_pts[m + 2];
            double energy = 1e-7;
            for (int k = 1; k < n_bins - 1; k++) {
                float hz = (float)k * fft_bin_hz;
                if (hz >= f_lo && hz <= f_hi) {
                    float w = (hz <= f_ctr) ? ((hz - f_lo) / (f_ctr - f_lo + 1e-6f))
                                            : ((f_hi - hz) / (f_hi - f_ctr + 1e-6f));
                    if (w > 0.0f) energy += (double)(pow_spec[k] * w);
                }
            }
            feats[(size_t)f * (size_t)n_mels + (size_t)m] = (float)log(energy);
        }
    }

    /* Простая нормализация средних по времени (CMN) для устойчивости. */
    for (int m = 0; m < n_mels; m++) {
        double sum = 0.0;
        for (int f = 0; f < n_frames; f++) sum += feats[(size_t)f * (size_t)n_mels + (size_t)m];
        float avg = (float)(sum / (double)n_frames);
        for (int f = 0; f < n_frames; f++) feats[(size_t)f * (size_t)n_mels + (size_t)m] -= avg;
    }

    free(win); free(re); free(im); free(pow_spec); free(mel_pts);
    *out_feats = feats;
    *out_frames = n_frames;
    return n_frames;
}

static size_t read_all_bytes(FILE *fp, uint8_t **out_buf) {
    size_t cap = 16000 * 16;
    size_t len = 0;
    uint8_t *buf = malloc(cap);
    if (!buf) return 0;
    for (;;) {
        if (len + 8192 > cap) {
            size_t ncap = cap * 2;
            if (ncap > 16000 * 60 * 4 + 64) {
                ncap = 16000 * 60 * 4 + 64;
                if (len >= ncap) break;
            }
            uint8_t *nbuf = realloc(buf, ncap);
            if (!nbuf) break;
            buf = nbuf;
            cap = ncap;
        }
        size_t r = fread(buf + len, 1, cap - len, fp);
        if (r == 0) break;
        len += r;
    }
    *out_buf = buf;
    return len;
}

static size_t read_bio_pcm(FILE *fp, int16_t **out_pcm) {
    uint8_t *raw = NULL;
    size_t nbytes = read_all_bytes(fp, &raw);
    if (!raw || nbytes < 2) {
        free(raw);
        *out_pcm = NULL;
        return 0;
    }
    size_t off = 0;
    size_t samples = nbytes / 2;
    if (nbytes >= 4) {
        uint32_t hdr = (uint32_t)raw[0] | ((uint32_t)raw[1] << 8) |
                       ((uint32_t)raw[2] << 16) | ((uint32_t)raw[3] << 24);
        if (hdr > 0 && nbytes == 4 + (size_t)hdr * 2) {
            off = 4;
            samples = (size_t)hdr;
        }
    }
    int16_t *pcm = malloc(samples * sizeof(int16_t));
    if (!pcm) {
        free(raw);
        *out_pcm = NULL;
        return 0;
    }
    memcpy(pcm, raw + off, samples * sizeof(int16_t));
    free(raw);
    *out_pcm = pcm;
    return samples;
}

static int read_ca_stdin(FILE *fp, int16_t **out_vqe, size_t *out_vn,
                         int16_t **out_raw, size_t *out_rn) {
    uint8_t *raw = NULL;
    size_t nbytes = read_all_bytes(fp, &raw);
    if (!raw || nbytes < 8) {
        free(raw);
        return -1;
    }
    uint32_t hdr = (uint32_t)raw[0] | ((uint32_t)raw[1] << 8) |
                   ((uint32_t)raw[2] << 16) | ((uint32_t)raw[3] << 24);
    if (hdr == 0 || nbytes < 4 + (size_t)hdr * 4) {
        free(raw);
        return -2;
    }
    size_t bytes = (size_t)hdr * sizeof(int16_t);
    int16_t *vqe_pcm = malloc(bytes);
    int16_t *raw_pcm = malloc(bytes);
    if (!vqe_pcm || !raw_pcm) {
        free(vqe_pcm);
        free(raw_pcm);
        free(raw);
        return -3;
    }
    memcpy(vqe_pcm, raw + 4, bytes);
    memcpy(raw_pcm, raw + 4 + bytes, bytes);
    free(raw);
    *out_vqe = vqe_pcm;
    *out_raw = raw_pcm;
    *out_vn = (size_t)hdr;
    *out_rn = (size_t)hdr;
    return 0;
}

static void l2_normalize(float *v, size_t n) {
    double sq = 0.0;
    for (size_t i = 0; i < n; i++) sq += (double)v[i] * (double)v[i];
    if (sq > 1e-12) {
        float inv = (float)(1.0 / sqrt(sq));
        for (size_t i = 0; i < n; i++) v[i] *= inv;
    }
}

static int run_bio_pipeline(const char *bio_dir, bio_model_t *model, const int16_t *pcm, size_t samples,
                            float **out_emb, size_t *out_emb_dim,
                            float *out_age, float *out_gender, int *out_frames) {
    tf_bundle_t body = {0}, head = {0}, age = {0}, gen = {0};
    int opened = open_models(bio_dir, model, &body, &head);
    if (opened != 0) return opened;

    char p_age[512], p_gen[512];
    snprintf(p_age, sizeof(p_age), "%s/tflite-linear-age-classifier/age_classifier.tflite", model->dir);
    snprintf(p_gen, sizeof(p_gen), "%s/tflite-linear-gender-classifier/gender_classifier.tflite", model->dir);

    float *feats = NULL;
    int frames = 0;
    if (compute_fbank(pcm, samples, 640, 384, 80, 20.0f, 7600.0f, &feats, &frames) <= 0 || !feats) {
        tf_bundle_free(&body);
        tf_bundle_free(&head);
        return -1;
    }

    /* По ECAPA frontend config: чанки по 20 кадров ([1, 20, 80] -> [1, 20, 128]), затем head([1, T, 128] -> [1, 512]). */
    const void *in0 = tf_in_tensor(body.interp, 0);
    int chunk_frames = (tf_t_ndims(in0) >= 2 && tf_t_dim(in0, 1) > 0) ? tf_t_dim(in0, 1) : 20;
    int n_chunks = frames / chunk_frames;
    if (n_chunks < 1) n_chunks = 1;
    if (n_chunks * chunk_frames > 300) n_chunks = 300 / chunk_frames;
    int total_body_frames = n_chunks * chunk_frames;

    const void *bo_proto = tf_out_tensor(body.interp, 0);
    int mid_dim = (tf_t_ndims(bo_proto) >= 1 && tf_t_dim(bo_proto, tf_t_ndims(bo_proto) - 1) > 0)
                      ? tf_t_dim(bo_proto, tf_t_ndims(bo_proto) - 1)
                      : 128;
    float *mid_all = calloc((size_t)total_body_frames * (size_t)mid_dim, sizeof(float));
    float *chunk_in = calloc((size_t)chunk_frames * 80, sizeof(float));
    float *chunk_out = calloc((size_t)chunk_frames * (size_t)mid_dim, sizeof(float));
    if (!mid_all || !chunk_in || !chunk_out) {
        free(feats); free(mid_all); free(chunk_in); free(chunk_out);
        tf_bundle_free(&body); tf_bundle_free(&head);
        return -3;
    }

    for (int c = 0; c < n_chunks; c++) {
        memset(chunk_in, 0, (size_t)chunk_frames * 80 * sizeof(float));
        int off = c * chunk_frames;
        int avail = frames - off;
        if (avail > chunk_frames) avail = chunk_frames;
        if (avail > 0) memcpy(chunk_in, feats + (size_t)off * 80, (size_t)avail * 80 * sizeof(float));
        TfTensor bi = tf_in_tensor(body.interp, 0);
        size_t bi_bytes = tf_t_bytes(bi);
        size_t want_bytes = (size_t)chunk_frames * 80 * sizeof(float);
        if (tf_t_copy_in(bi, chunk_in, bi_bytes < want_bytes ? bi_bytes : want_bytes) != 0 ||
            tf_invoke(body.interp) != 0) {
            free(feats); free(mid_all); free(chunk_in); free(chunk_out);
            tf_bundle_free(&body); tf_bundle_free(&head);
            return -3;
        }
        const void *bo = tf_out_tensor(body.interp, 0);
        size_t bo_bytes = tf_t_bytes(bo);
        size_t want_out = (size_t)chunk_frames * (size_t)mid_dim * sizeof(float);
        if (tf_t_copy_out(bo, chunk_out, bo_bytes < want_out ? bo_bytes : want_out) != 0) {
            free(feats); free(mid_all); free(chunk_in); free(chunk_out);
            tf_bundle_free(&body); tf_bundle_free(&head);
            return -4;
        }
        memcpy(mid_all + (size_t)c * (size_t)chunk_frames * (size_t)mid_dim,
               chunk_out, want_out);
    }
    free(feats);
    free(chunk_in);
    free(chunk_out);
    tf_bundle_free(&body);

    const void *head_in0 = tf_in_tensor(head.interp, 0);
    if (tf_t_ndims(head_in0) == 3 && tf_t_dim(head_in0, 1) != total_body_frames) {
        int32_t hdims[3] = {1, total_body_frames, mid_dim};
        if (tf_resize(head.interp, 0, hdims, 3) == 0 && tf_alloc(head.interp) != 0) {
            free(mid_all);
            tf_bundle_free(&head);
            return -7;
        }
    }
    TfTensor hi0 = tf_in_tensor(head.interp, 0);
    int actual_head_frames = (tf_t_ndims(hi0) == 3 && tf_t_dim(hi0, 1) > 0) ? tf_t_dim(hi0, 1) : total_body_frames;
    size_t hi0_bytes = tf_t_bytes(hi0);
    size_t mid_bytes = (size_t)total_body_frames * (size_t)mid_dim * sizeof(float);
    if (actual_head_frames == 1 && total_body_frames > 1 && hi0_bytes == (size_t)mid_dim * sizeof(float)) {
        /* Если вход head фиксирован как [1, 1, 128], усредняем чанки body по времени. */
        float *mean_mid = calloc((size_t)mid_dim, sizeof(float));
        if (!mean_mid) { free(mid_all); tf_bundle_free(&head); return -7; }
        for (int t = 0; t < total_body_frames; t++) {
            for (int d = 0; d < mid_dim; d++) {
                mean_mid[d] += mid_all[(size_t)t * (size_t)mid_dim + (size_t)d];
            }
        }
        for (int d = 0; d < mid_dim; d++) mean_mid[d] /= (float)total_body_frames;
        tf_t_copy_in(hi0, mean_mid, hi0_bytes);
        free(mean_mid);
    } else if (mid_bytes >= hi0_bytes) {
        tf_t_copy_in(hi0, mid_all, hi0_bytes);
    } else {
        void *tmp = calloc(1, hi0_bytes);
        if (!tmp) { free(mid_all); tf_bundle_free(&head); return -7; }
        memcpy(tmp, mid_all, mid_bytes);
        tf_t_copy_in(hi0, tmp, hi0_bytes);
        free(tmp);
    }
    free(mid_all);

    if (tf_invoke(head.interp) != 0) {
        tf_bundle_free(&head);
        return -5;
    }

    const void *head_out = tf_out_tensor(head.interp, 0);
    size_t emb_bytes = tf_t_bytes(head_out);
    size_t emb_dim = emb_bytes / sizeof(float);
    float *emb = calloc(emb_dim, sizeof(float));
    if (!emb || tf_t_copy_out(head_out, emb, emb_bytes) != 0) {
        free(emb);
        tf_bundle_free(&head);
        return -6;
    }
    l2_normalize(emb, emb_dim);
    tf_bundle_free(&head);

    float age_prob = 0.0f, gender_prob = 0.0f;
    if (tf_bundle_open(&age, p_age, "BIO_CLASSIFIER") == 0) {
        TfTensor ai = tf_in_tensor(age.interp, 0);
        size_t ab = tf_t_bytes(ai);
        if (ab <= emb_bytes && tf_t_copy_in(ai, emb, ab) == 0 && tf_invoke(age.interp) == 0) {
            const void *ao = tf_out_tensor(age.interp, 0);
            float outv[4] = {0};
            size_t ob = tf_t_bytes(ao);
            if (ob <= sizeof(outv) && tf_t_copy_out(ao, outv, ob) == 0) age_prob = outv[0];
        }
        tf_bundle_free(&age);
    }
    if (tf_bundle_open(&gen, p_gen, "BIO_CLASSIFIER") == 0) {
        TfTensor gi = tf_in_tensor(gen.interp, 0);
        size_t gb = tf_t_bytes(gi);
        if (gb <= emb_bytes && tf_t_copy_in(gi, emb, gb) == 0 && tf_invoke(gen.interp) == 0) {
            const void *go = tf_out_tensor(gen.interp, 0);
            float outv[4] = {0};
            size_t ob = tf_t_bytes(go);
            if (ob <= sizeof(outv) && tf_t_copy_out(go, outv, ob) == 0) gender_prob = outv[0];
        }
        tf_bundle_free(&gen);
    }

    *out_emb = emb;
    *out_emb_dim = emb_dim;
    *out_age = age_prob;
    *out_gender = gender_prob;
    *out_frames = frames;
    return 0;
}

static int run_ca_pipeline(const char *ca_model, const int16_t *vqe_pcm, size_t vqe_n,
                           const int16_t *raw_pcm, size_t raw_n, float *out_score) {
    tf_bundle_t ca;
    if (tf_bundle_open(&ca, ca_model, "COUNTERACTIVATION") != 0) return -1;

    const void *in0 = tf_in_tensor(ca.interp, 0);
    int32_t nd = tf_t_ndims(in0);
    int32_t feat_dim = (nd >= 1) ? tf_t_dim(in0, nd - 1) : 74;
    if (feat_dim <= 0 || feat_dim > 256) feat_dim = 74;

    float *fv = NULL, *fr = NULL;
    int nf_v = 0, nf_r = 0;
    size_t common = vqe_n < raw_n ? vqe_n : raw_n;
    if (compute_fbank(vqe_pcm, common, 400, 160, 23, 20.0f, 7600.0f, &fv, &nf_v) <= 0 ||
        compute_fbank(raw_pcm, common, 400, 160, 23, 20.0f, 7600.0f, &fr, &nf_r) <= 0) {
        free(fv); free(fr);
        tf_bundle_free(&ca);
        return -2;
    }
    int nf = nf_v < nf_r ? nf_v : nf_r;
    if (nd == 3 && tf_t_dim(in0, 1) > 0 && tf_t_dim(in0, 1) != nf) {
        int32_t dims[3] = {1, nf, feat_dim};
        if (tf_resize(ca.interp, 0, dims, 3) == 0) tf_alloc(ca.interp);
    }

    TfTensor ci = tf_in_tensor(ca.interp, 0);
    size_t cbytes = tf_t_bytes(ci);
    size_t cfloats = cbytes / sizeof(float);
    float *buf = calloc(cfloats, sizeof(float));
    if (!buf) {
        free(fv); free(fr);
        tf_bundle_free(&ca);
        return -2;
    }
    if (nd == 2 && tf_t_dim(in0, 0) == 1 && nf > 0) {
        /* Векторный вход [1, 74]: усредняем Fbank кадров по omni[0..23] и raw[23..46]. */
        for (int t = 0; t < nf; t++) {
            for (int k = 0; k < 23 && k < feat_dim; k++) {
                buf[k] += fv[(size_t)t * 23 + (size_t)k];
            }
            if (feat_dim >= 46) {
                for (int k = 0; k < 23; k++) {
                    buf[23 + k] += fr[(size_t)t * 23 + (size_t)k];
                }
            }
        }
        float inv_n = 1.0f / (float)nf;
        for (int k = 0; k < 46 && (size_t)k < cfloats; k++) buf[k] *= inv_n;
        if (feat_dim >= 49 && cfloats > 48) buf[48] = 1.0f; /* yandexmicro device bit */
    } else {
        int model_frames = (feat_dim > 0) ? (int)(cfloats / (size_t)feat_dim) : nf;
        int use_frames = nf < model_frames ? nf : model_frames;
        for (int t = 0; t < use_frames; t++) {
            float *row = buf + (size_t)t * (size_t)feat_dim;
            int c0 = feat_dim < 23 ? feat_dim : 23;
            memcpy(row, fv + (size_t)t * 23, (size_t)c0 * sizeof(float));
            if (feat_dim >= 46) memcpy(row + 23, fr + (size_t)t * 23, 23 * sizeof(float));
            if (feat_dim >= 49) row[48] = 1.0f;
        }
    }
    free(fv);
    free(fr);

    int rc = tf_t_copy_in(ci, buf, cbytes);
    free(buf);
    if (rc != 0 || tf_invoke(ca.interp) != 0) {
        tf_bundle_free(&ca);
        return -3;
    }

    const void *co = tf_out_tensor(ca.interp, 0);
    float outv[8] = {0};
    size_t ob = tf_t_bytes(co);
    if (ob > 0 && ob <= sizeof(outv) && tf_t_copy_out(co, outv, ob) == 0) {
        float x = outv[0];
        /* Контрактивационная модель выдаёт logit; переводим в вероятность [0, 1] для порога 0.5. */
        *out_score = 1.0f / (1.0f + expf(-x));
    } else {
        tf_bundle_free(&ca);
        return -4;
    }
    tf_bundle_free(&ca);
    return 0;
}

static void print_tensor_shapes(const char *tag, const char *path, const char *resolver_tag) {
    tf_bundle_t b;
    int rc = tf_bundle_open(&b, path, resolver_tag);
    fprintf(out, "\"%s\":{\"rc\":%d", tag, rc);
    if (rc == 0) {
        fprintf(out, ",\"in\":[");
        int32_t ic = tf_in_count(b.interp);
        for (int32_t i = 0; i < ic; i++) {
            const void *t = tf_in_tensor(b.interp, i);
            fprintf(out, "%s{\"type\":%d,\"dims\":[", i ? "," : "", tf_t_type(t));
            int32_t nd = tf_t_ndims(t);
            for (int32_t d = 0; d < nd; d++) fprintf(out, "%s%d", d ? "," : "", tf_t_dim(t, d));
            fprintf(out, "]}");
        }
        fprintf(out, "],\"out\":[");
        int32_t oc = tf_out_count(b.interp);
        for (int32_t i = 0; i < oc; i++) {
            const void *t = tf_out_tensor(b.interp, i);
            fprintf(out, "%s{\"type\":%d,\"dims\":[", i ? "," : "", tf_t_type(t));
            int32_t nd = tf_t_ndims(t);
            for (int32_t d = 0; d < nd; d++) fprintf(out, "%s%d", d ? "," : "", tf_t_dim(t, d));
            fprintf(out, "]}");
        }
        fprintf(out, "]");
        tf_bundle_free(&b);
    }
    fprintf(out, "}");
}

/* Путь в JSON. С непривычными символами не печатаем: ответ должен остаться разборчивым. */
static void print_path(const char *key, const char *path) {
    int plain = 1;
    for (const char *c = path; *c; c++) plain &= isalnum((unsigned char)*c) || strchr("/._-", *c) != NULL;
    fprintf(out, "\"%s\":\"%s\",", key, plain ? path : "?");
}

static int do_selftest(const char *bio_dir, const char *ca_model) {
    size_t n = 16000 * 3;
    int16_t *pcm = malloc(n * sizeof(int16_t));
    if (!pcm) return 4;
    for (size_t i = 0; i < n; i++) {
        pcm[i] = (int16_t)(8000.0f * sinf(2.0f * 3.14159265f * 220.0f * (float)i / 16000.0f));
    }

    bio_model_t model = {0};
    float *emb = NULL;
    size_t emb_dim = 0;
    float age_p = 0.0f, gen_p = 0.0f, ca_score = -1.0f;
    int frames = 0;
    int bio_rc = run_bio_pipeline(bio_dir, &model, pcm, n, &emb, &emb_dim, &age_p, &gen_p, &frames);
    free(emb);
    int ca_rc = run_ca_pipeline(ca_model, pcm, n, pcm, n, &ca_score);
    free(pcm);

    const char *dir = model.dir[0] ? model.dir : bio_dir ? bio_dir : DEFAULT_BIO_DIR;
    char path[512];
    fprintf(out, "{");
    snprintf(path, sizeof(path), "%.380s" FRONTEND "/body.tflite", dir);
    print_tensor_shapes("body", path, "next"); fprintf(out, ",");
    snprintf(path, sizeof(path), "%.380s" FRONTEND "/head.tflite", dir);
    print_tensor_shapes("head", path, "next"); fprintf(out, ",");
    snprintf(path, sizeof(path), "%.380s/tflite-linear-age-classifier/age_classifier.tflite", dir);
    print_tensor_shapes("age", path, "BIO_CLASSIFIER"); fprintf(out, ",");
    snprintf(path, sizeof(path), "%.380s/tflite-linear-gender-classifier/gender_classifier.tflite", dir);
    print_tensor_shapes("gender", path, "BIO_CLASSIFIER"); fprintf(out, ",");
    print_tensor_shapes("ca", ca_model, "COUNTERACTIVATION"); fprintf(out, ",");
    print_path("lib", lib_path);
    print_path("dir", model.dir);

    /* Контрактивация — отдельная возможность: без её модели голос узнаётся как обычно. */
    int ok = bio_rc == 0 && emb_dim >= 128;
    fprintf(out, "\"model\":\"%s\",\"bio_rc\":%d,\"emb_dim\":%u,\"frames\":%d,\"age_prob\":%.4f,\"gender_prob\":%.4f,"
           "\"ca_rc\":%d,\"ca_score\":%.4f,\"ok\":%s}\n",
           model.tag, bio_rc, (unsigned)emb_dim, frames, age_p, gen_p, ca_rc, ca_score, ok ? "true" : "false");
    return ok ? 0 : 4;
}

int main(int argc, char **argv) {
    const char *bio_dir = NULL;
    const char *ca_model = DEFAULT_CA_MODEL;
    const char *ca_raw_path = NULL;
    int mode_bio = 0, mode_ca = 0, mode_selftest = 0;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--selftest") == 0) mode_selftest = 1;
        else if (strcmp(argv[i], "--bio") == 0) mode_bio = 1;
        else if (strcmp(argv[i], "--ca") == 0) {
            mode_ca = 1;
            if (i + 1 < argc && argv[i + 1][0] != '-') ca_raw_path = argv[++i];
        }
        else if (strcmp(argv[i], "--models") == 0 && i + 1 < argc) bio_dir = argv[++i];
        else if (strcmp(argv[i], "--ca-model") == 0 && i + 1 < argc) ca_model = argv[++i];
    }

    if (!mode_selftest && !mode_bio && !mode_ca) {
        fprintf(stderr, "usage: jarvis-bio [--selftest | --bio | --ca [raw.pcm]]\n");
        return 1;
    }

    int answer = dup(STDOUT_FILENO);
    out = answer >= 0 ? fdopen(answer, "w") : NULL;
    if (!out) return 1;
    dup2(STDERR_FILENO, STDOUT_FILENO);
    find_own_dir();
    if (load_tflite() != 0) return 2;
    if (mode_selftest) return do_selftest(bio_dir, ca_model);

    if (mode_bio) {
        int16_t *pcm = NULL;
        size_t n = read_bio_pcm(stdin, &pcm);
        float *emb = NULL;
        size_t dim = 0;
        float age_p = 0.0f, gen_p = 0.0f;
        int frames = 0;
        bio_model_t model = {0};
        int rc = (n > 0) ? run_bio_pipeline(bio_dir, &model, pcm, n, &emb, &dim, &age_p, &gen_p, &frames) : -1;
        free(pcm);
        if (rc != 0 || !emb) {
            free(emb);
            fprintf(out, "{\"ok\":false,\"rc\":%d}\n", rc);
            return 3;
        }
        fprintf(out, "{\"ok\":true,\"emb\":[");
        for (size_t i = 0; i < dim; i++) fprintf(out, "%s%.6f", i ? "," : "", emb[i]);
        fprintf(out, "],\"age\":%.4f,\"gender\":%.4f,\"frames\":%d,\"model\":\"%s\",\"stock\":%s}\n",
                age_p, gen_p, frames, model.tag, model.stock ? "true" : "false");
        free(emb);
        return 0;
    }

    if (mode_ca) {
        int16_t *vqe_pcm = NULL, *raw_pcm = NULL;
        size_t vn = 0, rn = 0;
        if (ca_raw_path) {
            vn = read_bio_pcm(stdin, &vqe_pcm);
            FILE *rf = fopen(ca_raw_path, "rb");
            if (!rf) { free(vqe_pcm); fprintf(out, "{\"ok\":false}\n"); return 3; }
            rn = read_bio_pcm(rf, &raw_pcm);
            fclose(rf);
        } else if (read_ca_stdin(stdin, &vqe_pcm, &vn, &raw_pcm, &rn) != 0) {
            fprintf(out, "{\"ok\":false}\n");
            return 3;
        }
        float score = 0.0f;
        int rc = run_ca_pipeline(ca_model, vqe_pcm, vn, raw_pcm, rn, &score);
        free(vqe_pcm);
        free(raw_pcm);
        if (rc != 0) {
            fprintf(out, "{\"ok\":false,\"rc\":%d}\n", rc);
            return 4;
        }
        fprintf(out, "{\"ok\":true,\"score\":%.4f}\n", score);
        return 0;
    }

    return 1;
}
