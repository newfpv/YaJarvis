/*
 * jarvis-vqe-android — нативный захват 8-кан. PDM микрофонов для Android 9 (Yandex Station Max)
 * через libtinyalsa.so и Yandex VQE (libyandex_vqe.so) для автономного режима YaJarvis без Алисы.
 *
 * Отдаёт очищенный канал vqe_0 (16 кГц mono s16le) пакетами по 320 байт (10 мс) в Unix DGRAM
 * сокет (--mic-sock) и принимает команды управления (JSON и текстовые) на --ctl-sock.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#ifndef M_PI
#define M_PI 3.14159265358979323846
#endif

#define DEFAULT_MIC_SOCK "/data/local/tmp/jarvisd/mic.sock"
#define DEFAULT_CTL_SOCK "/data/local/tmp/jarvisd/vqe.ctl"
#define DEFAULT_MODELS "/data/quasar_1149/vqe_models"

/* AOSP Android 9 tinyalsa struct pcm_config */
struct pcm_config {
    unsigned int channels;
    unsigned int rate;
    unsigned int period_size;
    unsigned int period_count;
    unsigned int format; /* 0 = PCM_FORMAT_S16_LE */
    unsigned int start_threshold;
    unsigned int stop_threshold;
    unsigned int silence_threshold;
    unsigned int silence_size;
    unsigned int avail_min;
};

#define PCM_IN 0x10000000u
#define PCM_FORMAT_S16_LE 0u

struct pcm;

/* libyandex_vqe.so symbols */
static void *(*vqe_cfg_preset)(const char *, void **);
static void (*vqe_cfg_free)(void *);
static uint32_t (*vqe_cfg_mics)(void *);
static int32_t (*vqe_cfg_speakers)(void *);
static uint32_t (*vqe_cfg_in_rate)(void *);
static uint32_t (*vqe_cfg_out_rate)(void *);
static int32_t (*vqe_cfg_in_chunk)(void *);
static void *(*vqe_create)(void *, void **);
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

/* libtinyalsa.so symbols */
static struct pcm *(*t_pcm_open)(unsigned int card, unsigned int device, unsigned int flags, const struct pcm_config *config);
static int (*t_pcm_is_ready)(const struct pcm *pcm);
static int (*t_pcm_read)(struct pcm *pcm, void *data, unsigned int count);
static int (*t_pcm_close)(struct pcm *pcm);
static const char *(*t_pcm_get_error)(const struct pcm *pcm);
static unsigned int (*t_pcm_frames_to_bytes)(const struct pcm *pcm, unsigned int frames);

static volatile sig_atomic_t g_stop = 0;

static void on_sig(int s) {
    (void)s;
    g_stop = 1;
}

#define LOAD_SYM(lib, var, name)                                     \
    do {                                                             \
        *(void **)&(var) = dlsym((lib), (name));                     \
        if (!(var)) {                                                \
            fprintf(stderr, "vqe-android: no sym %s\n", (name));     \
            return -1;                                               \
        }                                                            \
    } while (0)

static void *dlopen_any(const char *const *paths) {
    for (int i = 0; paths[i]; i++) {
        void *h = dlopen(paths[i], RTLD_NOW | RTLD_LOCAL);
        if (h) return h;
    }
    return NULL;
}

static int load_vqe(void) {
    const char *cands[] = {
        "/data/quasar_1149/libs/libyandex_vqe.so",
        "/system/vendor/quasar/libs/libyandex_vqe.so",
        "/vendor/quasar/libs/libyandex_vqe.so",
        "libyandex_vqe.so",
        NULL
    };
    void *lib = dlopen_any(cands);
    if (!lib) {
        fprintf(stderr, "vqe-android: dlopen libyandex_vqe failed: %s\n", dlerror());
        return -1;
    }
    LOAD_SYM(lib, vqe_cfg_preset, "YandexVqeC_Config_CreateFromPreset");
    LOAD_SYM(lib, vqe_cfg_free, "YandexVqeC_Config_Free");
    LOAD_SYM(lib, vqe_cfg_mics, "YandexVqeC_Config_GetMicsCount");
    LOAD_SYM(lib, vqe_cfg_speakers, "YandexVqeC_Config_GetSpeakersCount");
    LOAD_SYM(lib, vqe_cfg_in_rate, "YandexVqeC_Config_GetInputSamplingRate");
    LOAD_SYM(lib, vqe_cfg_out_rate, "YandexVqeC_Config_GetOutputSamplingRate");
    LOAD_SYM(lib, vqe_cfg_in_chunk, "YandexVqeC_Config_GetInputChunkSize");
    LOAD_SYM(lib, vqe_create, "YandexVqeC_Create");
    LOAD_SYM(lib, vqe_free, "YandexVqeC_Free");
    LOAD_SYM(lib, vqe_process, "YandexVqeC_Process");
    LOAD_SYM(lib, vqe_get_out, "YandexVqeC_GetOutputChannelData");
    LOAD_SYM(lib, vqe_err_msg, "YandexVqeC_Error_GetMessage");
    LOAD_SYM(lib, vqe_err_free, "YandexVqeC_Error_Free");

    *(void **)&vqe_get_doa = dlsym(lib, "YandexVqeC_GetDoa");
    *(void **)&vqe_get_zone = dlsym(lib, "YandexVqeC_GetCurrentActiveZone");
    *(void **)&vqe_get_omni = dlsym(lib, "YandexVqeC_GetOmniMicIndex");
    *(void **)&vqe_get_health = dlsym(lib, "YandexVqeC_GetMicHealthConfidences");
    *(void **)&vqe_get_shift = dlsym(lib, "YandexVqeC_GetMicSpeakShift");
    *(void **)&vqe_set_asr = dlsym(lib, "YandexVqeC_SetASRMode");
    *(void **)&vqe_set_vol = dlsym(lib, "YandexVqeC_SetSpeakerVolume");
    *(void **)&vqe_is_degraded = dlsym(lib, "YandexVqeC_IsDegradationModeEnabled");
    return 0;
}

static int load_tinyalsa(void) {
    const char *cands[] = {
        "/system/lib64/libtinyalsa.so",
        "/vendor/lib64/libtinyalsa.so",
        "libtinyalsa.so",
        NULL
    };
    void *lib = dlopen_any(cands);
    if (!lib) {
        fprintf(stderr, "vqe-android: dlopen libtinyalsa failed: %s\n", dlerror());
        return -1;
    }
    LOAD_SYM(lib, t_pcm_open, "pcm_open");
    LOAD_SYM(lib, t_pcm_is_ready, "pcm_is_ready");
    LOAD_SYM(lib, t_pcm_read, "pcm_read");
    LOAD_SYM(lib, t_pcm_close, "pcm_close");
    LOAD_SYM(lib, t_pcm_get_error, "pcm_get_error");
    LOAD_SYM(lib, t_pcm_frames_to_bytes, "pcm_frames_to_bytes");
    return 0;
}

static void log_vqe_err(const char *what, void *err) {
    if (!err) return;
    const char *m = vqe_err_msg ? vqe_err_msg(err) : "?";
    fprintf(stderr, "vqe-android: %s: %s\n", what, m ? m : "?");
    if (vqe_err_free) vqe_err_free(err);
}

static void *init_vqe(const char *explicit_preset, const char *models_dir,
                      char *chosen, size_t chosen_sz,
                      uint32_t *out_mics, uint32_t *out_spks,
                      uint32_t *out_in_rate, uint32_t *out_out_rate,
                      uint32_t *out_chunk) {
    (void)models_dir;
    const char *presets[5] = {
        explicit_preset,
        "yandexstation_2_rev1",
        "yandexstation_2",
        "yandexmidi",
        NULL
    };

    for (int i = 0; i < 4; i++) {
        const char *p = presets[i];
        if (!p || !*p) continue;
        void *cfg = NULL;
        void *err = vqe_cfg_preset(p, &cfg);
        if (err || !cfg) {
            log_vqe_err("CreateFromPreset", err);
            continue;
        }
        uint32_t mics = vqe_cfg_mics(cfg);
        int32_t spks = vqe_cfg_speakers(cfg);
        uint32_t in_rate = vqe_cfg_in_rate(cfg);
        uint32_t out_rate = vqe_cfg_out_rate(cfg);
        int32_t chunk = vqe_cfg_in_chunk(cfg);
        if (mics == 0 || mics > 16 || spks < 0 || spks > 8 || chunk <= 0 || chunk > 16384) {
            vqe_cfg_free(cfg);
            continue;
        }
        void *vqe = NULL;
        err = vqe_create(cfg, &vqe);
        vqe_cfg_free(cfg);
        if (err || !vqe) {
            log_vqe_err("VqeCreate", err);
            continue;
        }
        snprintf(chosen, chosen_sz, "%s", p);
        *out_mics = mics;
        *out_spks = (uint32_t)spks;
        *out_in_rate = in_rate;
        *out_out_rate = out_rate;
        *out_chunk = (uint32_t)chunk;
        return vqe;
    }
    return NULL;
}

static int do_selftest(const char *preset, const char *models_dir) {
    char chosen[64] = {0};
    uint32_t mics = 0, spks = 0, in_rate = 0, out_rate = 0, chunk = 0;
    void *vqe = init_vqe(preset, models_dir, chosen, sizeof(chosen), &mics, &spks, &in_rate, &out_rate, &chunk);
    if (!vqe) {
        fprintf(stderr, "{\"ok\":false,\"error\":\"init_vqe failed\"}\n");
        return 1;
    }
    float *mic = calloc((size_t)mics * chunk, sizeof(float));
    float *spk = spks ? calloc((size_t)spks * chunk, sizeof(float)) : NULL;
    if (!mic || (spks && !spk)) return 2;

    size_t out_total = 0;
    float peak_vqe = 0.0f;
    float peak_ch[9] = {0}, peak_asr1[9] = {0};
    double rms_sum_a[9] = {0}, rms_sum_b[9] = {0};
    size_t cnt_a[9] = {0}, cnt_b[9] = {0};
    float peak_after_ch6 = 0.0f;
    uint64_t sample_idx = 0;

    for (int phase = 0; phase < 3; phase++) {
        if (phase == 1) {
            if (vqe_set_vol) { void *e = vqe_set_vol(vqe, 0); if (e && vqe_err_free) vqe_err_free(e); }
            if (vqe_set_asr) { void *e = vqe_set_asr(vqe, 1); if (e && vqe_err_free) vqe_err_free(e); }
        } else if (phase == 2) {
            if (vqe_set_asr) { void *e = vqe_set_asr(vqe, 0); if (e && vqe_err_free) vqe_err_free(e); }
            if (vqe_set_vol) { void *e = vqe_set_vol(vqe, 5); if (e && vqe_err_free) vqe_err_free(e); }
        }
        for (int f = 0; f < 10; f++) {
            for (uint32_t i = 0; i < chunk; i++, sample_idx++) {
                float val = 0.15f * sinf(2.0f * (float)M_PI * 1000.0f * (float)sample_idx / (float)in_rate);
                for (uint32_t c = 0; c < mics; c++) mic[(size_t)i * mics + c] = val;
            }
            void *err = vqe_process(vqe, mic, (size_t)mics * chunk, spk ? spk : mic, (size_t)spks * chunk);
            if (err) {
                log_vqe_err("Process", err);
                vqe_free(vqe);
                free(mic);
                free(spk);
                return 3;
            }
            for (unsigned int t = 2; t <= 8; t++) {
                if (phase == 2 && t != 6) continue;
                const float *out = NULL;
                size_t n = 0;
                err = vqe_get_out(vqe, t, 0, &out, &n);
                if (!err && out && n > 0) {
                    if (phase == 0 && t == 6) out_total += n;
                    for (size_t i = 0; i < n; i++) {
                        float a = fabsf(out[i]);
                        if (phase == 0) {
                            if (a > peak_ch[t]) peak_ch[t] = a;
                            rms_sum_a[t] += (double)out[i] * (double)out[i];
                            cnt_a[t]++;
                            if (t == 6 && a > peak_vqe) peak_vqe = a;
                        } else if (phase == 1) {
                            if (a > peak_asr1[t]) peak_asr1[t] = a;
                            rms_sum_b[t] += (double)out[i] * (double)out[i];
                            cnt_b[t]++;
                        } else if (phase == 2 && t == 6) {
                            if (a > peak_after_ch6) peak_after_ch6 = a;
                        }
                    }
                } else if (err && vqe_err_free) {
                    vqe_err_free(err);
                }
            }
        }
    }
    printf("{\"ok\":true,\"preset\":\"%s\",\"mics\":%u,\"spks\":%u,\"in_rate\":%u,\"out_rate\":%u,\"chunk\":%u,"
           "\"vqe_frames\":%zu,\"peak_vqe\":%.4f,\"peak_after_ch6\":%.4f,\"ch_a\":[",
           chosen, mics, spks, in_rate, out_rate, chunk, out_total, peak_vqe, peak_after_ch6);
    for (int t = 2; t <= 8; t++) {
        double r = cnt_a[t] ? sqrt(rms_sum_a[t] / (double)cnt_a[t]) : -1.0;
        printf("%s{\"t\":%d,\"peak\":%.4f,\"rms\":%.4f}", t > 2 ? "," : "", t, peak_ch[t], r);
    }
    printf("],\"ch_b\":[");
    for (int t = 2; t <= 8; t++) {
        double r = cnt_b[t] ? sqrt(rms_sum_b[t] / (double)cnt_b[t]) : -1.0;
        printf("%s{\"t\":%d,\"peak\":%.4f,\"rms\":%.4f}", t > 2 ? "," : "", t, peak_asr1[t], r);
    }
    printf("]}\n");
    vqe_free(vqe);
    free(mic);
    free(spk);
    return (out_total > 0 && peak_vqe > 0.001f) ? 0 : 4;
}

static const uint32_t STATION_MAX_MIC_MAP[7] = {3, 4, 5, 0, 1, 2, 6};

#define DECIM_TAPS 21

typedef struct {
    float coeff[DECIM_TAPS];
    float hist[8][DECIM_TAPS];
    uint32_t pos[8];
} decim3_fir_t;

static void decim3_fir_init(decim3_fir_t *d) {
    memset(d, 0, sizeof(*d));
    const double fc = 7200.0 / 48000.0;
    const int center = (DECIM_TAPS - 1) / 2;
    double sum = 0.0;
    for (int i = 0; i < DECIM_TAPS; i++) {
        int m = i - center;
        double s = (m == 0) ? (2.0 * fc) : (sin(2.0 * M_PI * fc * (double)m) / (M_PI * (double)m));
        double w = 0.42 - 0.5 * cos(2.0 * M_PI * (double)i / (double)(DECIM_TAPS - 1))
                        + 0.08 * cos(4.0 * M_PI * (double)i / (double)(DECIM_TAPS - 1));
        d->coeff[i] = (float)(s * w);
        sum += (double)d->coeff[i];
    }
    if (sum > 0.0) {
        float inv_sum = (float)(1.0 / sum);
        for (int i = 0; i < DECIM_TAPS; i++) d->coeff[i] *= inv_sum;
    }
}

static void decim3_fir_chunk(decim3_fir_t *d, const int16_t *raw, uint32_t hw_ch,
                             uint32_t chunk, uint32_t mics, float *mic_out) {
    const float inv16 = 1.0f / 32768.0f;
    uint32_t nch = (mics <= 8u) ? mics : 8u;
    for (uint32_t i = 0; i < chunk; i++) {
        size_t base = (size_t)(i * 3u) * hw_ch;
        for (uint32_t c = 0; c < nch; c++) {
            uint32_t p = d->pos[c];
            for (uint32_t k = 0; k < 3u; k++) {
                d->hist[c][p] = (float)raw[base + (size_t)k * hw_ch + c] * inv16;
                p++;
                if (p == DECIM_TAPS) p = 0;
            }
            d->pos[c] = p;
            float acc = 0.0f;
            for (int t = 0; t < DECIM_TAPS; t++) {
                uint32_t idx = (p + DECIM_TAPS - 1u - (uint32_t)t) % DECIM_TAPS;
                acc += d->hist[c][idx] * d->coeff[t];
            }
            uint32_t dst_ch = (mics == 7u) ? STATION_MAX_MIC_MAP[c] : c;
            mic_out[(size_t)i * mics + dst_ch] = acc;
        }
        for (uint32_t c = nch; c < mics; c++) {
            mic_out[(size_t)i * mics + c] = 0.0f;
        }
    }
}

static void mic_map_1x_chunk(const int16_t *raw, uint32_t hw_ch,
                             uint32_t chunk, uint32_t mics, float *mic_out) {
    const float inv16 = 1.0f / 32768.0f;
    for (uint32_t i = 0; i < chunk; i++) {
        for (uint32_t c = 0; c < mics; c++) {
            uint32_t dst_ch = (mics == 7u && c < 7u) ? STATION_MAX_MIC_MAP[c] : c;
            mic_out[(size_t)i * mics + dst_ch] = (float)raw[(size_t)i * hw_ch + c] * inv16;
        }
    }
}

static int do_diag(const char *preset, const char *models_dir) {
    char chosen[64] = {0};
    uint32_t mics = 0, spks = 0, in_rate = 0, out_rate = 0, chunk = 0;
    void *vqe = init_vqe(preset, models_dir, chosen, sizeof(chosen), &mics, &spks, &in_rate, &out_rate, &chunk);
    if (!vqe) {
        fprintf(stderr, "{\"ok\":false,\"error\":\"init_vqe failed\"}\n");
        return 1;
    }
    const unsigned int hw_ch = (mics > 8) ? mics : 8u;
    int16_t *raw = malloc((size_t)chunk * 3u * hw_ch * sizeof(int16_t));
    float *mic = malloc((size_t)chunk * mics * sizeof(float));
    float *spk = spks ? calloc((size_t)chunk * spks, sizeof(float)) : NULL;
    if (!raw || !mic || (spks && !spk)) return 2;

    struct pcm_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.channels = hw_ch;
    cfg.rate = 48000u;
    cfg.period_size = chunk * 3u;
    cfg.period_count = 4;
    cfg.format = PCM_FORMAT_S16_LE;
    uint32_t decim = 3u;
    struct pcm *pcm = t_pcm_open(0, 1, PCM_IN, &cfg);
    if (!pcm || !t_pcm_is_ready(pcm)) {
        if (pcm) t_pcm_close(pcm);
        cfg.rate = in_rate;
        cfg.period_size = chunk;
        decim = 1u;
        pcm = t_pcm_open(0, 1, PCM_IN, &cfg);
    }
    if (!pcm || !t_pcm_is_ready(pcm)) {
        fprintf(stderr, "{\"ok\":false,\"error\":\"pcm_open(0,1) failed\"}\n");
        if (pcm) t_pcm_close(pcm);
        vqe_free(vqe);
        free(raw); free(mic); free(spk);
        return 3;
    }

    double raw_sum[8] = {0};
    double raw_peak[8] = {0};
    uint64_t raw_cnt = 0;
    double vqe0_sum[2] = {0}, vqe1_sum0 = 0;
    double vqe0_peak[2] = {0}, vqe1_peak0 = 0;
    uint64_t vqe0_cnt[2] = {0}, vqe1_cnt0 = 0;
    decim3_fir_t fir;
    decim3_fir_init(&fir);

    /* Пропускаем первые 4 чанка (~256 мс) — аппаратный стартовый щелчок PDM при открытии + разогрев FIR */
    for (int w = 0; w < 4; w++) {
        uint32_t hw_frames = chunk * decim;
        unsigned int need = t_pcm_frames_to_bytes(pcm, hw_frames);
        if (t_pcm_read(pcm, raw, need) != 0) break;
        if (decim == 3u) {
            decim3_fir_chunk(&fir, raw, hw_ch, chunk, mics, mic);
        }
    }

    for (int phase = 0; phase < 2; phase++) {
        if (phase == 1 && vqe_set_asr) {
            void *err = vqe_set_asr(vqe, 1);
            if (err && vqe_err_free) vqe_err_free(err);
        }
        for (int f = 0; f < 16; f++) {
            uint32_t hw_frames = chunk * decim;
            unsigned int need = t_pcm_frames_to_bytes(pcm, hw_frames);
            if (t_pcm_read(pcm, raw, need) != 0) break;
            if (phase == 0) {
                for (uint32_t i = 0; i < hw_frames; i++) {
                    for (unsigned int c = 0; c < 8 && c < hw_ch; c++) {
                        double s = (double)raw[(size_t)i * hw_ch + c];
                        raw_sum[c] += s * s;
                        if (fabs(s) > raw_peak[c]) raw_peak[c] = fabs(s);
                    }
                }
                raw_cnt += hw_frames;
            }
            if (decim == 3u) {
                decim3_fir_chunk(&fir, raw, hw_ch, chunk, mics, mic);
            } else {
                mic_map_1x_chunk(raw, hw_ch, chunk, mics, mic);
            }
            void *err = vqe_process(vqe, mic, (size_t)mics * chunk, spk ? spk : mic, (size_t)spks * chunk);
            if (err) { log_vqe_err("Process", err); continue; }
            const float *out = NULL;
            size_t n = 0;
            err = vqe_get_out(vqe, 6, 0, &out, &n);
            if (!err && out && n > 0) {
                for (size_t i = 0; i < n; i++) {
                    double v = (double)out[i] * 32768.0;
                    vqe0_sum[phase] += v * v;
                    if (fabs(v) > vqe0_peak[phase]) vqe0_peak[phase] = fabs(v);
                }
                vqe0_cnt[phase] += n;
            } else if (err && vqe_err_free) vqe_err_free(err);

            if (phase == 0) {
                const float *out1 = NULL;
                size_t n1 = 0;
                err = vqe_get_out(vqe, 1, 0, &out1, &n1);
                if (!err && out1 && n1 > 0) {
                    for (size_t i = 0; i < n1; i++) {
                        double v = (double)out1[i] * 32768.0;
                        vqe1_sum0 += v * v;
                        if (fabs(v) > vqe1_peak0) vqe1_peak0 = fabs(v);
                    }
                    vqe1_cnt0 += n1;
                } else if (err && vqe_err_free) vqe_err_free(err);
            }
        }
    }

    int32_t doa = -1;
    uint32_t omni = 0;
    uint8_t deg = 0;
    if (vqe_get_doa) { void *e = vqe_get_doa(vqe, &doa); if (e && vqe_err_free) vqe_err_free(e); }
    if (vqe_get_omni) { void *e = vqe_get_omni(vqe, &omni); if (e && vqe_err_free) vqe_err_free(e); }
    if (vqe_is_degraded) { void *e = vqe_is_degraded(vqe, &deg); if (e && vqe_err_free) vqe_err_free(e); }
    const float *hp = NULL;
    size_t hn = 0;
    if (vqe_get_health) { void *e = vqe_get_health(vqe, &hp, &hn); if (e && vqe_err_free) vqe_err_free(e); }

    printf("{\"preset\":\"%s\",\"hw_rate\":%u,\"decim\":%u,\"raw_ch_rms\":[", chosen, cfg.rate, decim);
    for (int c = 0; c < 8; c++) printf("%s%.1f", c ? "," : "", raw_cnt ? sqrt(raw_sum[c] / (double)raw_cnt) : 0.0);
    printf("],\"raw_ch_peak\":[");
    for (int c = 0; c < 8; c++) printf("%s%.0f", c ? "," : "", raw_peak[c]);
    printf("],\"vqe0_rms_asr0\":%.1f,\"vqe0_peak_asr0\":%.1f,\"vqe0_rms_asr1\":%.1f,\"vqe0_peak_asr1\":%.1f,"
           "\"vqe1_rms_asr0\":%.1f,\"vqe1_peak_asr0\":%.1f,\"degraded\":%s,\"omni_mic\":%u,\"doa_deg\":%d,\"health\":[",
           vqe0_cnt[0] ? sqrt(vqe0_sum[0] / (double)vqe0_cnt[0]) : 0.0, vqe0_peak[0],
           vqe0_cnt[1] ? sqrt(vqe0_sum[1] / (double)vqe0_cnt[1]) : 0.0, vqe0_peak[1],
           vqe1_cnt0 ? sqrt(vqe1_sum0 / (double)vqe1_cnt0) : 0.0, vqe1_peak0,
           deg ? "true" : "false", (unsigned)omni, (int)doa);
    for (size_t i = 0; i < hn; i++) printf("%s%.3f", i ? "," : "", hp[i]);
    printf("]}\n");

    t_pcm_close(pcm);
    vqe_free(vqe);
    free(raw); free(mic); free(spk);
    return 0;
}

/* ---------------- Sockets & Ctl ---------------- */

typedef struct {
    void *vqe;
    const char *preset;
    int volume;
    int asr_mode;
    int muted;
    uint64_t frames;
    uint64_t xruns;
} ctl_state_t;

static int open_dgram_dest(const char *path, struct sockaddr_un *dst, socklen_t *dlen) {
    if (!path || !*path || strlen(path) >= sizeof(dst->sun_path)) return -1;
    memset(dst, 0, sizeof(*dst));
    dst->sun_family = AF_UNIX;
    strcpy(dst->sun_path, path);
    *dlen = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(path) + 1);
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
        close(fd);
        return -1;
    }
    chmod(path, 0660);
    return fd;
}

static void poll_ctl(int ctl_fd, ctl_state_t *st) {
    if (ctl_fd < 0) return;
    char buf[512];
    struct sockaddr_un src;
    socklen_t slen = sizeof(src);
    for (int i = 0; i < 8; i++) {
        slen = sizeof(src);
        ssize_t n = recvfrom(ctl_fd, buf, sizeof(buf) - 1, 0, (struct sockaddr *)&src, &slen);
        if (n <= 0) break;
        buf[n] = '\0';
        if (strncmp(buf, "VOL ", 4) == 0 || strstr(buf, "\"volume\"")) {
            const char *p = strncmp(buf, "VOL ", 4) == 0 ? buf + 4 : strstr(buf, "\"level\"");
            if (p && *p == '"') p = strchr(p, ':');
            while (p && (*p == ':' || *p == ' ')) p++;
            if (p) {
                int lvl = atoi(p);
                if (lvl < 0) lvl = 0;
                if (lvl > 10) lvl = 10;
                st->volume = lvl;
                if (vqe_set_vol) {
                    void *err = vqe_set_vol(st->vqe, lvl);
                    if (err && vqe_err_free) vqe_err_free(err);
                }
            }
        } else if (strncmp(buf, "ASR ", 4) == 0 || strstr(buf, "\"asr\"")) {
            int on = strncmp(buf, "ASR ", 4) == 0
                         ? (atoi(buf + 4) != 0)
                         : (strstr(buf, "true") != NULL || strstr(buf, ":1") != NULL);
            st->asr_mode = on;
            if (vqe_set_asr) {
                void *err = vqe_set_asr(st->vqe, (uint8_t)on);
                if (err && vqe_err_free) vqe_err_free(err);
            }
        } else if (strncmp(buf, "MUTE ", 5) == 0 || strstr(buf, "\"mute\"")) {
            st->muted = strncmp(buf, "MUTE ", 5) == 0
                            ? (atoi(buf + 5) != 0)
                            : (strstr(buf, "true") != NULL || strstr(buf, ":1") != NULL);
        } else if ((strcmp(buf, "STATUS") == 0 || strstr(buf, "\"status\"") != NULL)
                   && slen > (socklen_t)offsetof(struct sockaddr_un, sun_path)) {
            int32_t doa = 0;
            int has_doa = (vqe_get_doa && vqe_get_doa(st->vqe, &doa) == NULL && doa >= 0 && doa <= 360);
            uint32_t zone = 0;
            int has_zone = (vqe_get_zone && vqe_get_zone(st->vqe, &zone) == NULL);
            uint32_t omni = 0;
            int has_omni = (vqe_get_omni && vqe_get_omni(st->vqe, &omni) == NULL);
            uint8_t deg = 0;
            if (vqe_is_degraded) {
                void *err = vqe_is_degraded(st->vqe, &deg);
                if (err && vqe_err_free) vqe_err_free(err);
            }
            const float *health = NULL;
            size_t health_n = 0;
            if (vqe_get_health) {
                void *err = vqe_get_health(st->vqe, &health, &health_n);
                if (err) {
                    if (vqe_err_free) vqe_err_free(err);
                    health = NULL;
                    health_n = 0;
                }
            }
            char health_s[128] = "[]";
            if (health && health_n > 0 && health_n <= 16) {
                size_t pos = (size_t)snprintf(health_s, sizeof(health_s), "[");
                for (size_t hi = 0; hi < health_n && pos + 16 < sizeof(health_s); hi++) {
                    pos += (size_t)snprintf(health_s + pos, sizeof(health_s) - pos, "%s%.3f", hi ? "," : "", health[hi]);
                }
                snprintf(health_s + pos, sizeof(health_s) - pos, "]");
            }
            char resp[768];
            int rn = snprintf(resp, sizeof(resp),
                              "{\"preset\":\"%s\",\"doa_deg\":%d,\"has_doa\":%s,\"active_zone\":%u,"
                              "\"omni_mic\":%u,\"mic_health\":%s,\"degraded\":%s,\"volume\":%d,\"asr_mode\":%s,"
                              "\"frames\":%llu,\"xruns\":%llu,\"muted\":%s}",
                              st->preset,
                              has_doa ? (int)doa : 0,
                              has_doa ? "true" : "false",
                              has_zone ? (unsigned)zone : 0u,
                              has_omni ? (unsigned)omni : 0u,
                              health_s,
                              deg ? "true" : "false",
                              st->volume,
                              st->asr_mode ? "true" : "false",
                              (unsigned long long)st->frames,
                              (unsigned long long)st->xruns,
                              st->muted ? "true" : "false");
            if (rn > 0) {
                sendto(ctl_fd, resp, (size_t)rn, MSG_DONTWAIT | MSG_NOSIGNAL, (const struct sockaddr *)&src, slen);
            }
        }
    }
}

static int16_t f32_to_s16(float x) {
    if (x != x) return 0;
    if (x >= 1.0f) return 32767;
    if (x <= -1.0f) return -32768;
    return (int16_t)(x * 32768.0f);
}

static int send_pcm_f32(int fd, const struct sockaddr_un *dst, socklen_t dlen,
                        const float *samples, size_t n, int muted,
                        int16_t *carry, size_t *carry_len) {
    if (fd < 0 || n == 0) return 0;
    const float gain = 1.0f; /* точное масштабирование 32768 как в maind — без клиппинга речи */
    int sent = 0;
    for (size_t i = 0; i < n; i++) {
        carry[(*carry_len)++] = muted ? 0 : f32_to_s16(samples[i] * gain);
        if (*carry_len == 160u) {
            if (sendto(fd, carry, 160u * sizeof(int16_t), MSG_DONTWAIT | MSG_NOSIGNAL,
                       (const struct sockaddr *)dst, dlen) > 0) {
                sent = 1;
            }
            *carry_len = 0;
        }
    }
    return sent;
}

static void mark_seen(int *done, const char *sock_path, const char *preset, uint32_t mics, uint32_t spks, uint32_t rate) {
    if (*done || !sock_path || !*sock_path) return;
    char p[300];
    snprintf(p, sizeof(p), "%s.seen", sock_path);
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
    if (fd >= 0) {
        char line[256];
        int ln = snprintf(line, sizeof(line), "vqe-android %s mics=%u spks=%u rate=%u\n",
                          preset, mics, spks, rate);
        if (ln > 0) (void)write(fd, line, (size_t)ln);
        close(fd);
    }
    *done = 1;
}

int main(int argc, char **argv) {
    const char *preset = "yandexstation_2_rev1";
    const char *models = DEFAULT_MODELS;
    const char *mic_sock = DEFAULT_MIC_SOCK;
    const char *ctl_sock = DEFAULT_CTL_SOCK;
    int selftest = 0;
    int diag = 0;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--selftest") == 0) selftest = 1;
        else if (strcmp(argv[i], "--diag") == 0) diag = 1;
        else if (strcmp(argv[i], "--preset") == 0 && i + 1 < argc) preset = argv[++i];
        else if (strcmp(argv[i], "--models") == 0 && i + 1 < argc) models = argv[++i];
        else if (strcmp(argv[i], "--mic-sock") == 0 && i + 1 < argc) mic_sock = argv[++i];
        else if (strcmp(argv[i], "--ctl-sock") == 0 && i + 1 < argc) ctl_sock = argv[++i];
    }

    signal(SIGTERM, on_sig);
    signal(SIGINT, on_sig);
    signal(SIGPIPE, SIG_IGN);

    if (load_vqe() != 0) return 2;
    if (selftest) return do_selftest(preset, models);
    if (load_tinyalsa() != 0) return 2;
    if (diag) return do_diag(preset, models);

    char chosen[64] = {0};
    uint32_t mics = 0, spks = 0, in_rate = 0, out_rate = 0, chunk = 0;
    void *vqe = init_vqe(preset, models, chosen, sizeof(chosen), &mics, &spks, &in_rate, &out_rate, &chunk);
    if (!vqe) {
        fprintf(stderr, "vqe-android: init_vqe failed\n");
        return 3;
    }

    const unsigned int mic_hw_ch = (mics > 8) ? mics : 8u;
    size_t mic_pcm_bytes = (size_t)chunk * 3u * mic_hw_ch * sizeof(int16_t);
    int16_t *raw_mic = malloc(mic_pcm_bytes);
    float *mic_f32 = malloc((size_t)chunk * mics * sizeof(float));
    float *spk_f32 = spks ? calloc((size_t)chunk * spks, sizeof(float)) : NULL;
    if (!raw_mic || !mic_f32 || (spks && !spk_f32)) return 4;

    struct sockaddr_un mic_dst;
    socklen_t mic_len = 0;
    int mic_fd = open_dgram_dest(mic_sock, &mic_dst, &mic_len);
    int ctl_fd = open_ctl_socket(ctl_sock);
    int seen_done = 0;

    ctl_state_t st = { .vqe = vqe, .preset = chosen, .volume = 5 };
    if (vqe_set_vol) {
        void *err = vqe_set_vol(vqe, st.volume);
        if (err && vqe_err_free) vqe_err_free(err);
    }
    fprintf(stderr, "jarvis-vqe-android: started (preset=%s hw_ch=%u vqe_mics=%u spks=%u rate=%u chunk=%u)\n",
            chosen, mic_hw_ch, mics, spks, in_rate, chunk);

    struct pcm_config mcfg;
    memset(&mcfg, 0, sizeof(mcfg));
    mcfg.channels = mic_hw_ch;
    mcfg.rate = in_rate;
    mcfg.period_size = chunk;
    mcfg.period_count = 4;
    mcfg.format = PCM_FORMAT_S16_LE;

    struct pcm *mpcm = NULL;
    uint32_t mic_hw_rate = in_rate;
    uint32_t mic_decim = 1u;
    int logged_mic = 0;
    int mic_warmup = 0;
    int16_t carry[160];
    size_t carry_len = 0;
    decim3_fir_t fir;
    decim3_fir_init(&fir);

    while (!g_stop) {
        poll_ctl(ctl_fd, &st);
        if (!mpcm) {
            if (in_rate == 16000u) {
                mcfg.rate = 48000u;
                mcfg.period_size = chunk * 3u;
                mpcm = t_pcm_open(0, 1, PCM_IN, &mcfg);
                if (mpcm && t_pcm_is_ready(mpcm)) {
                    mic_hw_rate = 48000u;
                    mic_decim = 3u;
                } else {
                    if (mpcm) {
                        t_pcm_close(mpcm);
                        mpcm = NULL;
                    }
                    mcfg.rate = in_rate;
                    mcfg.period_size = chunk;
                    mpcm = t_pcm_open(0, 1, PCM_IN, &mcfg);
                    mic_hw_rate = in_rate;
                    mic_decim = 1u;
                }
            } else {
                mcfg.rate = in_rate;
                mcfg.period_size = chunk;
                mpcm = t_pcm_open(0, 1, PCM_IN, &mcfg);
                mic_hw_rate = in_rate;
                mic_decim = 1u;
            }
            if (!mpcm || !t_pcm_is_ready(mpcm)) {
                fprintf(stderr, "vqe-android: pcm_open(0,1) failed: %s\n", mpcm ? t_pcm_get_error(mpcm) : "null");
                if (mpcm) { t_pcm_close(mpcm); mpcm = NULL; }
                usleep(250000);
                continue;
            }
            mic_warmup = 4;
            if (!logged_mic) {
                fprintf(stderr, "jarvis-vqe-android: mic pcm_open(0,1) hw_rate=%u decim=%u\n", mic_hw_rate, mic_decim);
                logged_mic = 1;
            }
        }
        uint32_t hw_frames = chunk * mic_decim;
        unsigned int need = t_pcm_frames_to_bytes(mpcm, hw_frames);
        if (need > mic_pcm_bytes) need = (unsigned int)mic_pcm_bytes;
        if (t_pcm_read(mpcm, raw_mic, need) != 0) {
            st.xruns++;
            fprintf(stderr, "vqe-android: pcm_read err: %s\n", t_pcm_get_error(mpcm));
            t_pcm_close(mpcm);
            mpcm = NULL;
            usleep(50000);
            continue;
        }
        if (mic_warmup > 0) {
            if (mic_decim == 3u) {
                decim3_fir_chunk(&fir, raw_mic, mic_hw_ch, chunk, mics, mic_f32);
            }
            mic_warmup--;
            continue;
        }
        st.frames++;

        if (mic_decim == 3u) {
            decim3_fir_chunk(&fir, raw_mic, mic_hw_ch, chunk, mics, mic_f32);
        } else {
            mic_map_1x_chunk(raw_mic, mic_hw_ch, chunk, mics, mic_f32);
        }

        /* spk_f32 держим нулевым: Loopback datain на прошивке выставлен в PDMIN и отравляет AEC речью */
        if (spks > 0 && spk_f32) {
            memset(spk_f32, 0, (size_t)chunk * spks * sizeof(float));
        }

        void *err = vqe_process(vqe, mic_f32, (size_t)mics * chunk,
                                spk_f32 ? spk_f32 : mic_f32, (size_t)spks * chunk);
        if (err) {
            log_vqe_err("Process", err);
            continue;
        }

        const float *vqe0 = NULL;
        size_t vqe0_n = 0;
        err = vqe_get_out(vqe, 6, 0, &vqe0, &vqe0_n);
        if (!err && vqe0 && vqe0_n > 0 && vqe0_n <= 4096) {
            if (send_pcm_f32(mic_fd, &mic_dst, mic_len, vqe0, vqe0_n, st.muted, carry, &carry_len)) {
                mark_seen(&seen_done, mic_sock, chosen, mics, spks, in_rate);
            }
        } else if (err && vqe_err_free) {
            vqe_err_free(err);
        }
    }

    if (mpcm) t_pcm_close(mpcm);
    if (ctl_fd >= 0) { close(ctl_fd); unlink(ctl_sock); }
    if (mic_fd >= 0) close(mic_fd);
    vqe_free(vqe);
    free(raw_mic);
    free(mic_f32);
    free(spk_f32);
    return 0;
}
