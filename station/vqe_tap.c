/*
 * vqe_tap.so — копия обработанного микрофона Станции для jarvisd.
 *
 * Загружается в голосовой процесс maind через LD_PRELOAD.
 * 1) На станциях с программным VQE (Lite, Mini, Midi и др.) перехватывает
 *    YandexVqeC_GetOutputChannelData и отправляет канал vqe_0 (или JARVIS_MIC_CHANNEL="<kind>:<idx>")
 *    в Unix-сокет JARVIS_MIC_SOCKET датаграммами по 10 мс s16le (16 кГц моно).
 * 2) На станциях с HiFi-DSP (Станция Стрит / dspsound), где libyandex_vqe.so нет,
 *    перехватывает захват ALSA (snd_pcm_open / snd_pcm_hw_params / snd_pcm_readi /
 *    snd_pcm_readn / snd_pcm_close), логирует пики каналов за первую секунду в <сокет>.seen
 *    и пересылает выбранный канал (по умолчанию vqe_0 = 6 для >=7 каналов, иначе автовыбор активного
 *    или JARVIS_MIC_CHANNEL="alsa:<ch>") в тот же сокет 10 мс s16le 16 кГц.
 *
 *    Рядом кладёт три канала, по которым слово ищет сама Алиса: vqe_0, шумоподавитель фона BNR
 *    (kind=8) и сырой главный микрофон (kind=2). Кадры те же, что у jarvis_vqe, сокет — multi.sock
 *    в той же папке.
 *
 *    По просьбе человека Алиса вместо звука получает тишину (файл alice-deaf рядом с сокетом), а её службы,
 *    в том числе хаб умного дома, работают дальше. Джарвис остановился — Алиса снова слышит.
 *
 * 3) На прошивках без FLAC не даёт настройкам с сервера уронить Алису (см. flac_fix.h).
 *
 * Правила: оригинальный результат, буфер и errno не меняются (кроме просьбы из п. 2); отправка неблокирующая —
 * если jarvisd не запущен или не успевает, штатная Алиса этого не замечает.
 *
 * Сборка:
 *   zig cc -target arm-linux-gnueabihf.2.30 -mcpu=cortex_a7 -shared -fPIC -O2 -s -o vqe_tap-armhf.so vqe_tap.c -ldl
 *   zig cc -target aarch64-linux-gnu.2.30 -shared -fPIC -O2 -s -o vqe_tap-arm64.so vqe_tap.c -ldl
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <link.h>
#include <stdint.h>
#include <stdio.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#include "flac_fix.h"
#include "tts_timings_fix.h"

typedef void *(*vqe_output_fn)(void *, unsigned int, unsigned int, const float **, size_t *);
typedef int (*alsa_open_fn)(void **, const char *, int, int);
typedef int (*alsa_hw_params_fn)(void *, void *);
typedef long (*alsa_readi_fn)(void *, void *, unsigned long);
typedef long (*alsa_readn_fn)(void *, void **, unsigned long);
typedef int (*alsa_close_fn)(void *);
typedef int (*alsa_stream_fn)(void *);
typedef int (*alsa_get_uint_fn)(const void *, unsigned int *);
typedef int (*alsa_get_int_fn)(const void *, int *);
typedef int (*alsa_get_rate_fn)(const void *, unsigned int *, int *);

static vqe_output_fn real_output;
static alsa_open_fn real_pcm_open;
static alsa_hw_params_fn real_hw_params;
static alsa_readi_fn real_readi;
static alsa_readn_fn real_readn;
static alsa_close_fn real_pcm_close;
static alsa_stream_fn real_pcm_stream;
static alsa_get_uint_fn real_get_channels;
static alsa_get_int_fn real_get_format;
static alsa_get_rate_fn real_get_rate;
static alsa_get_int_fn real_get_access;

static int sock = -1;
static int raw_sock = -1;
static int multi_sock = -1;
static volatile int setup_state; /* 0 = не инициализировано, 1 = идёт setup, 2 = готово */
static volatile int vqe_seen;
static int active_proc;
static int has_vqe_symbol;
static int force_alsa;
static int want_alsa_ch = -1;

static struct sockaddr_un dest;
static struct sockaddr_un raw_dest;
static struct sockaddr_un multi_dest;
static socklen_t dest_len;
static socklen_t raw_dest_len;
static socklen_t multi_dest_len;
static float gain = 1.0f;
static unsigned int want_kind = 6, want_index = 0; /* JARVIS_MIC_CHANNEL="6:0" — другой канал на другой прошивке */
static char seen_path[sizeof(((struct sockaddr_un *)0)->sun_path) + 8];
static char diag_path[sizeof(((struct sockaddr_un *)0)->sun_path) + 8];
static char deaf_path[sizeof(((struct sockaddr_un *)0)->sun_path)];
static unsigned int dgram_notes;
static unsigned int dgram_last;
static unsigned int dgram_lines;
static unsigned char seen[16][8];

#define ALSA_SLOTS 8
#define ALSA_MAX_CH 16
#define PKT_SAMPLES 160
#define BATCH_FRAMES 480
#define MAX_BATCH_PKTS 4

struct alsa_slot {
    int active;
    int configured;
    int promoted;
    void *pcm;
    unsigned int channels;
    int format; /* 2=S16_LE, 10=S32_LE, 14=FLOAT_LE */
    unsigned int rate; /* 16000, 32000, 48000 */
    int access;
    unsigned int pick;
    short pkt[PKT_SAMPLES];
    size_t pkt_len;
    int64_t decim_sum;
    unsigned int decim_cnt;
    size_t grace_frames;
    size_t stats_frames;
    int stats_done;
    uint32_t ch_peak[ALSA_MAX_CH];
};

static struct alsa_slot alsa_slots[ALSA_SLOTS];
static volatile int alsa_lock;

static void lock_alsa(void) {
    while (__atomic_test_and_set(&alsa_lock, __ATOMIC_ACQUIRE)) {}
}

static void unlock_alsa(void) {
    __atomic_clear(&alsa_lock, __ATOMIC_RELEASE);
}

static void append_path_line(const char *path, const char *line, size_t len) {
    if (!path || !path[0] || !line || !len) return;
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
    if (fd < 0) return;
    ssize_t written = write(fd, line, len);
    (void)written;
    close(fd);
}

static void append_seen_line(const char *line, size_t len) {
    append_path_line(seen_path, line, len);
}

static void append_diag_line(const char *line, size_t len) {
    append_path_line(diag_path, line, len);
}

/* note_channel — какие каналы VQE вообще приходят: по строке на каждую новую пару в <сокет>.seen.
 * Пишется редко (только новая пара, их единицы) — для самодиагностики jarvisd на незнакомых прошивках. */
static void note_channel(unsigned int kind, unsigned int index, size_t frames) {
    if (!seen_path[0] || kind >= 16 || index >= 8) return;
    if (__atomic_exchange_n(&seen[kind][index], 1, __ATOMIC_ACQ_REL)) return;
    char line[64];
    int n = snprintf(line, sizeof line, "%u %u %u\n", kind, index, (unsigned int)frames);
    if (n > 0) append_seen_line(line, (size_t)n < sizeof line ? (size_t)n : sizeof line - 1);
}

static int open_dgram(const char *path, struct sockaddr_un *out_dest, socklen_t *out_len) {
    if (!path || !*path || strlen(path) >= sizeof out_dest->sun_path) return -1;
    memset(out_dest, 0, sizeof *out_dest);
    out_dest->sun_family = AF_UNIX;
    strcpy(out_dest->sun_path, path);
    *out_len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(path) + 1);
    return socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
}

static void *alsa_sym(const char *name, const char *ver) {
    void *p = ver ? dlvsym(RTLD_NEXT, name, ver) : NULL;
    return p ? p : dlsym(RTLD_NEXT, name);
}

static void resolve_alsa_syms(void) {
    if (!real_pcm_open) real_pcm_open = (alsa_open_fn)alsa_sym("snd_pcm_open", "ALSA_0.9");
    if (!real_hw_params) real_hw_params = (alsa_hw_params_fn)alsa_sym("snd_pcm_hw_params", "ALSA_0.9");
    if (!real_readi) real_readi = (alsa_readi_fn)alsa_sym("snd_pcm_readi", "ALSA_0.9");
    if (!real_readn) real_readn = (alsa_readn_fn)alsa_sym("snd_pcm_readn", "ALSA_0.9");
    if (!real_pcm_close) real_pcm_close = (alsa_close_fn)alsa_sym("snd_pcm_close", "ALSA_0.9");
    if (!real_pcm_stream) real_pcm_stream = (alsa_stream_fn)alsa_sym("snd_pcm_stream", "ALSA_0.9");
    if (!real_get_channels) real_get_channels = (alsa_get_uint_fn)alsa_sym("snd_pcm_hw_params_get_channels", "ALSA_0.9.0rc4");
    if (!real_get_format) real_get_format = (alsa_get_int_fn)alsa_sym("snd_pcm_hw_params_get_format", "ALSA_0.9.0rc4");
    if (!real_get_rate) real_get_rate = (alsa_get_rate_fn)alsa_sym("snd_pcm_hw_params_get_rate", "ALSA_0.9.0rc4");
    if (!real_get_access) real_get_access = (alsa_get_int_fn)alsa_sym("snd_pcm_hw_params_get_access", "ALSA_0.9.0rc4");
}

static int is_voice_process(void) {
    int fd = open("/proc/self/cmdline", O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 1;
    char buf[1024];
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (n <= 0) return 1;
    buf[n] = '\0';
    const char *name = strrchr(buf, '/');
    if (strcmp(name ? name + 1 : buf, "maind") != 0) return 0;
    size_t i = strlen(buf) + 1;
    size_t len = (size_t)n;
    while (i < len) {
        if (strcmp(buf + i, "--platformd") == 0 || strcmp(buf + i, "--cucumber") == 0
            || strcmp(buf + i, "--yandexmicro") == 0) return 1;
        i += strlen(buf + i) + 1;
    }
    return 0;
}

/* Сокет `name` в папке основного: JARVIS_MIC_SOCKET=/tmp/jarvisd/mic.sock → /tmp/jarvisd/<name>. */
static const char *beside(const char *path, const char *name, char *buf, size_t size) {
    const char *slash = path ? strrchr(path, '/') : NULL;
    if (!slash) return NULL;
    int n = snprintf(buf, size, "%.*s/%s", (int)(slash - path), path, name);
    return n > 0 && (size_t)n < size ? buf : NULL;
}

static void setup(void) {
    if (!is_voice_process()) {
        active_proc = 0;
        return;
    }
    active_proc = 1;
    const char *path = getenv("JARVIS_MIC_SOCKET");
    if (!path || !*path) path = getenv("ALICE_CAPTURE_SOCKET");
    if (path && *path) {
        size_t plen = strlen(path);
        if (plen < sizeof dest.sun_path) {
            memcpy(seen_path, path, plen);
            memcpy(seen_path + plen, ".seen", 6);
            memcpy(diag_path, path, plen);
            memcpy(diag_path + plen, ".diag", 6);
            unlink(seen_path);
            unlink(diag_path);
            sock = open_dgram(path, &dest, &dest_len);
        }
    }
    has_vqe_symbol = dlsym(RTLD_NEXT, "YandexVqeC_GetOutputChannelData") != NULL ? 1 : 0;
    const char *ch = getenv("JARVIS_MIC_CHANNEL");
    if (ch && *ch) {
        unsigned int k, i;
        int ach;
        if (sscanf(ch, "alsa:%d", &ach) == 1 && ach >= 0 && ach < ALSA_MAX_CH) {
            force_alsa = 1;
            want_alsa_ch = ach;
        } else if (sscanf(ch, "%u:%u", &k, &i) == 2) {
            want_kind = k;
            want_index = i;
        }
    }
    const char *g = getenv("JARVIS_MIC_GAIN");
    if (g && *g) {
        float v = strtof(g, NULL);
        if (v > 0.05f && v < 20.0f) gain = v;
    }
    /* Опциональный сырой микрофон (kind=1, index=0) для контрактивации и акустической калибровки. */
    const char *raw_path = getenv("JARVIS_RAW_MIC_SOCKET");
    char buf[sizeof raw_dest.sun_path];
    if (!raw_path || !*raw_path) raw_path = beside(path, "raw_mic.sock", buf, sizeof buf);
    raw_sock = open_dgram(raw_path, &raw_dest, &raw_dest_len);
    multi_sock = open_dgram(beside(path, "multi.sock", buf, sizeof buf), &multi_dest, &multi_dest_len);
    if (!beside(path, "alice-deaf", deaf_path, sizeof deaf_path)) deaf_path[0] = 0;
}

static void ensure_setup(void) {
    if (__atomic_load_n(&setup_state, __ATOMIC_ACQUIRE) == 2) return;
    for (;;) {
        int expected = 0;
        if (__atomic_compare_exchange_n(&setup_state, &expected, 1, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) {
            setup();
            __atomic_store_n(&setup_state, 2, __ATOMIC_RELEASE);
            return;
        }
        if (expected == 2) return;
    }
}

struct ff_image {
    uintptr_t base;
    int count;
    struct ff_seg segs[8];
};

/* Первым dl_iterate_phdr отдаёт саму программу — её и берём. */
static int main_image(struct dl_phdr_info *info, size_t size, void *data) {
    (void)size;
    struct ff_image *image = data;
    image->base = info->dlpi_addr;
    for (int i = 0; i < info->dlpi_phnum && image->count < 8; i++) {
        const ElfW(Phdr) *ph = &info->dlpi_phdr[i];
        if (ph->p_type != PT_LOAD || !(ph->p_flags & PF_R) || (ph->p_flags & PF_W)) continue;
        struct ff_seg *seg = &image->segs[image->count++];
        seg->vaddr = ph->p_vaddr;
        seg->data = (const unsigned char *)(info->dlpi_addr + ph->p_vaddr);
        seg->size = ph->p_filesz;
        seg->exec = (ph->p_flags & PF_X) != 0;
    }
    return 1;
}

static int write_code(unsigned char *at, const unsigned char *bytes, size_t len) {
    long page = sysconf(_SC_PAGESIZE);
    if (page <= 0) return -1;
    uintptr_t from = (uintptr_t)at & ~(uintptr_t)(page - 1);
    size_t size = (uintptr_t)at + len - from;
    if (mprotect((void *)from, size, PROT_READ | PROT_WRITE | PROT_EXEC) != 0) return -1;
    memcpy(at, bytes, len);
    __builtin___clear_cache((char *)at, (char *)at + len);
    mprotect((void *)from, size, PROT_READ | PROT_EXEC);
    return 0;
}

/* Потоков ещё нет: конструктор идёт до main, настройки и директивы с сервера придут позже. */
static void fix_flac_format(void) {
    struct ff_image image = {0};
    struct ff_patch patch;
    dl_iterate_phdr(main_image, &image);
    const char *result;
    switch (ff_find(image.segs, image.count, sizeof(void *) == 8, &patch)) {
        case FF_FOUND:
            result = write_code((unsigned char *)(image.base + patch.vaddr), patch.bytes, patch.len) == 0
                ? "flac fixed\n" : "flac write_failed\n";
            break;
        case FF_UNKNOWN: result = "flac unknown_code\n"; break;
        default: result = "flac not_needed\n"; break;
    }
    append_diag_line(result, strlen(result));

    switch (tt_find(image.segs, image.count, sizeof(void *) == 8, &patch)) {
        case FF_FOUND:
            result = write_code((unsigned char *)(image.base + patch.vaddr), patch.bytes, patch.len) == 0
                ? "tts_timings fixed\n" : "tts_timings write_failed\n";
            break;
        case FF_UNKNOWN: result = "tts_timings unknown_code\n"; break;
        default: result = "tts_timings not_needed\n"; break;
    }
    append_diag_line(result, strlen(result));
}

__attribute__((constructor)) static void vqe_tap_ctor(void) {
    const char *path = getenv("JARVIS_MIC_SOCKET");
    if (!path || !*path) path = getenv("ALICE_CAPTURE_SOCKET");
    if (!path || !*path) return;
    ensure_setup();
    if (!active_proc) return;
    fix_flac_format();
    resolve_alsa_syms();
    char line[96];
    int n = snprintf(line, sizeof line, "init vqe_sym=%d force_alsa=%d alsa=%d%d%d\n",
                     has_vqe_symbol, force_alsa,
                     real_pcm_open != NULL, real_hw_params != NULL, real_get_channels != NULL);
    if (n > 0) append_diag_line(line, (size_t)n < sizeof line ? (size_t)n : sizeof line - 1);
    /* По этой строке панель узнаёт, что загружена библиотека с выключателем слуха Алисы. */
    append_diag_line("alice_deaf ready\n", 17);
    if (path && *path && sock < 0) {
        static const char message[] = "socket create_failed\n";
        append_diag_line(message, sizeof message - 1);
    }
}

static short clamp_i64_s16(int64_t x) {
    if (x >= 32767) return 32767;
    if (x <= -32768) return -32768;
    return (short)x;
}

static short to_s16(float x, float scale) {
    if (x != x) return 0; /* NaN */
    x *= scale;
    if (x >= 1.0f) return 32767;
    if (x <= -1.0f) return -32768;
    return (short)(x * 32768.0f);
}

static void note_dgram(ssize_t written) {
    int error = written < 0 ? errno : 0;
    unsigned int flag;
    switch (error) {
        case 0: flag = 1u; break;
        case ENOENT: case ECONNREFUSED: flag = 2u; break;
        case EACCES: case EPERM: flag = 4u; break;
        case EAGAIN: case ENOBUFS: flag = 8u; break;
        default: flag = 16u; break;
    }
    /* Пишем каждую смену состояния, а не только первую: по последней строке видно, доходит ли звук
     * после перезапуска jarvisd (#151). Переполнение очереди мигает постоянно — его отмечаем один раз. */
    if (flag == 8u) {
        if (__atomic_load_n(&dgram_notes, __ATOMIC_RELAXED) & flag) return;
        if (__atomic_fetch_or(&dgram_notes, flag, __ATOMIC_RELAXED) & flag) return;
    } else {
        if (__atomic_load_n(&dgram_last, __ATOMIC_RELAXED) == flag) return;
        if (__atomic_exchange_n(&dgram_last, flag, __ATOMIC_RELAXED) == flag) return;
        if (__atomic_fetch_add(&dgram_lines, 1, __ATOMIC_RELAXED) >= 64) return;
    }
    char line[64];
    int n = snprintf(line, sizeof line, "socket send errno=%d\n", error);
    if (n > 0) append_diag_line(line, (size_t)n);
}

/* 1 — звук никто не забирает: Джарвис не запущен. */
static int jarvis_gone = 1;

static void send_pcm_dgram(int fd, const struct sockaddr_un *dst, socklen_t dlen,
                           const float *samples, size_t n, float scale) {
    if (fd < 0) return;
    short pkt[PKT_SAMPLES]; /* 10 мс моно 16 кГц */
    for (size_t off = 0; off < n;) {
        size_t c = n - off < PKT_SAMPLES ? n - off : PKT_SAMPLES;
        for (size_t i = 0; i < c; i++) pkt[i] = to_s16(samples[off + i], scale);
        ssize_t written = sendto(fd, pkt, c * sizeof(short), MSG_DONTWAIT | MSG_NOSIGNAL,
                     (const struct sockaddr *)dst, dlen);
        if (fd == sock) {
            __atomic_store_n(&jarvis_gone, written < 0 && errno != EAGAIN && errno != ENOBUFS, __ATOMIC_RELAXED);
            note_dgram(written);
        }
        off += c;
    }
}

/* Канал того же мгновения. Прошивка его не отдаёт — после нескольких отказов больше не спрашиваем. */
static const float *extra_channel(void *engine, unsigned int kind, size_t n, int *refused) {
    enum { GIVE_UP = 50 };
    if (__atomic_load_n(refused, __ATOMIC_RELAXED) >= GIVE_UP) return NULL;
    const float *data = NULL;
    size_t frames = 0;
    void *err = real_output(engine, kind, 0, &data, &frames);
    if (!err && data && frames == n) {
        __atomic_store_n(refused, 0, __ATOMIC_RELAXED);
        return data;
    }
    if (err) {
        static void (*free_error)(void *);
        if (!free_error) *(void **)&free_error = dlsym(RTLD_NEXT, "YandexVqeC_Error_Free");
        if (free_error) free_error(err);
    }
    if (__atomic_add_fetch(refused, 1, __ATOMIC_RELAXED) == GIVE_UP) {
        char line[64];
        int len = snprintf(line, sizeof line, "vqe channel %u: no\n", kind);
        if (len > 0) append_diag_line(line, (size_t)len);
    }
    return NULL;
}

/* Три канала кадрами по 160, как send_multi_f32 в jarvis_vqe.c. */
static void send_multi(void *engine, const float *main_ch, size_t n) {
    static int no_bnr, no_raw, idle;
    enum { IDLE_FRAMES = 100 };
    if (multi_sock < 0) return;
    /* Три канала слушают не всегда. Адресата нет — две-три секунды не трогаем прошивку зря. */
    if (idle > 0) { idle--; return; }
    const float *bnr = extra_channel(engine, 8, n, &no_bnr);
    const float *raw = extra_channel(engine, 2, n, &no_raw);
    if (!bnr && !raw) return;
    if (!bnr) bnr = main_ch;
    if (!raw) raw = main_ch;
    short pkt[PKT_SAMPLES * 3];
    for (size_t off = 0; off < n;) {
        size_t c = n - off < PKT_SAMPLES ? n - off : PKT_SAMPLES;
        for (size_t i = 0; i < c; i++) {
            pkt[i * 3] = to_s16(main_ch[off + i], 1.0f);
            pkt[i * 3 + 1] = to_s16(bnr[off + i], 1.0f);
            pkt[i * 3 + 2] = to_s16(raw[off + i], 1.0f);
        }
        if (sendto(multi_sock, pkt, c * 3 * sizeof(short), MSG_DONTWAIT | MSG_NOSIGNAL,
                   (const struct sockaddr *)&multi_dest, multi_dest_len) < 0 && (errno == ENOENT || errno == ECONNREFUSED)) {
            idle = IDLE_FRAMES;
            return;
        }
        off += c;
    }
}

static void send_s16_pkt(const short *pkt, size_t samples) {
    if (sock < 0 || !samples) return;
    note_dgram(sendto(sock, pkt, samples * sizeof(short), MSG_DONTWAIT | MSG_NOSIGNAL,
                      (const struct sockaddr *)&dest, dest_len));
}

static struct alsa_slot *find_slot_locked(void *pcm, int create) {
    int free_idx = -1;
    for (int i = 0; i < ALSA_SLOTS; i++) {
        if (alsa_slots[i].active && alsa_slots[i].pcm == pcm) return &alsa_slots[i];
        if (!alsa_slots[i].active && free_idx < 0) free_idx = i;
    }
    if (create && free_idx >= 0) {
        memset(&alsa_slots[free_idx], 0, sizeof alsa_slots[free_idx]);
        alsa_slots[free_idx].active = 1;
        alsa_slots[free_idx].pcm = pcm;
        return &alsa_slots[free_idx];
    }
    return NULL;
}

static int alsa_supported(unsigned int channels, int format, unsigned int rate) {
    return channels >= 1 && channels <= ALSA_MAX_CH
        && (rate == 16000 || rate == 32000 || rate == 48000)
        && (format == 2 || format == 10 || format == 14);
}

static int64_t read_raw_sample(int format, const void *base, size_t idx) {
    if (format == 2) {
        return (int64_t)((const int16_t *)base)[idx];
    }
    if (format == 10) {
        return (int64_t)(((const int32_t *)base)[idx] >> 16);
    }
    if (format == 14) {
        float x = ((const float *)base)[idx];
        if (x != x) return 0;
        if (x >= 1.0f) return 32767;
        if (x <= -1.0f) return -32768;
        return (int64_t)(x * 32768.0f);
    }
    return 0;
}

static int64_t sample_from_frame(const void *interleaved, const void **noninterleaved,
                                 unsigned long frame_idx, unsigned int ch,
                                 unsigned int channels, int format) {
    if (interleaved) {
        return read_raw_sample(format, interleaved, (size_t)frame_idx * channels + ch);
    }
    if (noninterleaved && noninterleaved[ch]) {
        return read_raw_sample(format, noninterleaved[ch], (size_t)frame_idx);
    }
    return 0;
}

static unsigned int pick_active_channel(const uint32_t *peaks, unsigned int channels) {
    static const unsigned int pref[2] = {6, 7};
    for (size_t i = 0; i < 2; i++) {
        if (pref[i] < channels && peaks[pref[i]] > 10) return pref[i];
    }
    for (unsigned int c = 0; c < channels; c++) {
        if (peaks[c] > 10) return c;
    }
    return 0;
}

static void capture_alsa(void *pcm, const void *interleaved, const void **noninterleaved, long got_frames) {
    if (got_frames <= 0 || !pcm || !active_proc) return;
    if (__atomic_load_n(&vqe_seen, __ATOMIC_RELAXED)) return;
    if (!interleaved && !noninterleaved) return;

    static int read_logged;
    if (!__atomic_exchange_n(&read_logged, 1, __ATOMIC_ACQ_REL)) {
        char line[64];
        int n = snprintf(line, sizeof line, "alsa read_first frames=%ld\n", got_frames);
        if (n > 0) append_diag_line(line, (size_t)n < sizeof line ? (size_t)n : sizeof line - 1);
    }

    unsigned long total = (unsigned long)got_frames;
    unsigned long off = 0;

    while (off < total) {
        unsigned long chunk = total - off;
        if (chunk > BATCH_FRAMES) chunk = BATCH_FRAMES;

        short out_pkts[MAX_BATCH_PKTS][PKT_SAMPLES];
        size_t out_pkt_lens[MAX_BATCH_PKTS];
        size_t out_pkt_cnt = 0;
        char promote_line[96];
        size_t promote_len = 0;
        char stats_line[320];
        size_t stats_len = 0;
        char autopick_line[48];
        size_t autopick_len = 0;

        lock_alsa();
        struct alsa_slot *s = find_slot_locked(pcm, 0);
        if (!s || !s->configured) {
            unlock_alsa();
            return;
        }

        if (!s->promoted) {
            s->grace_frames += (size_t)chunk;
            if (s->grace_frames < (size_t)s->rate * 2) {
                unlock_alsa();
                off += chunk;
                continue;
            }
            s->promoted = 1;
            int pn = snprintf(promote_line, sizeof promote_line,
                              "alsa promoted ch=%u fmt=%d rate=%u pick=%u\n",
                              s->channels, s->format, s->rate, s->pick);
            if (pn > 0) {
                promote_len = (size_t)pn < sizeof promote_line ? (size_t)pn : sizeof promote_line - 1;
            }
        }

        unsigned int channels = s->channels;
        int format = s->format;
        unsigned int decim = s->rate / 16000;
        if (decim == 0) decim = 1;

        for (unsigned long i = 0; i < chunk; i++) {
            unsigned long frame_idx = off + i;
            if (!s->stats_done) {
                for (unsigned int c = 0; c < channels; c++) {
                    int64_t v = sample_from_frame(interleaved, noninterleaved, frame_idx, c, channels, format);
                    uint32_t av = (uint32_t)(v < 0 ? -v : v);
                    if (av > s->ch_peak[c]) s->ch_peak[c] = av;
                }
                s->stats_frames++;
                if (s->stats_frames >= 16000) {
                    s->stats_done = 1;
                    int pos = snprintf(stats_line, sizeof stats_line, "alsa peaks");
                    for (unsigned int c = 0; c < channels && pos > 0 && (size_t)pos < sizeof stats_line; c++) {
                        int added = snprintf(stats_line + pos, sizeof stats_line - (size_t)pos, " ch%u=%u", c, s->ch_peak[c]);
                        if (added > 0) pos += added;
                    }
                    if (pos > 0 && (size_t)pos + 1 < sizeof stats_line) {
                        stats_line[pos++] = '\n';
                        stats_line[pos] = '\0';
                        stats_len = (size_t)pos;
                    }
                    if (want_alsa_ch < 0 && s->pick < channels && s->ch_peak[s->pick] == 0) {
                        unsigned int alt = pick_active_channel(s->ch_peak, channels);
                        if (alt != s->pick) {
                            s->pick = alt;
                            int ap = snprintf(autopick_line, sizeof autopick_line, "alsa autopick=%u\n", alt);
                            if (ap > 0 && (size_t)ap < sizeof autopick_line) autopick_len = (size_t)ap;
                        }
                    }
                }
            }

            int64_t picked = sample_from_frame(interleaved, noninterleaved, frame_idx, s->pick, channels, format);
            s->decim_sum += picked;
            s->decim_cnt++;
            if (s->decim_cnt >= decim) {
                int64_t avg = s->decim_sum / (int64_t)s->decim_cnt;
                if (gain != 1.0f) {
                    avg = (int64_t)((float)avg * gain);
                }
                s->pkt[s->pkt_len++] = clamp_i64_s16(avg);
                s->decim_sum = 0;
                s->decim_cnt = 0;
                if (s->pkt_len == PKT_SAMPLES) {
                    if (out_pkt_cnt < MAX_BATCH_PKTS) {
                        memcpy(out_pkts[out_pkt_cnt], s->pkt, PKT_SAMPLES * sizeof(short));
                        out_pkt_lens[out_pkt_cnt] = PKT_SAMPLES;
                        out_pkt_cnt++;
                    }
                    s->pkt_len = 0;
                }
            }
        }
        unlock_alsa();

        /* Отправка и диагностика — строго без спинлока. */
        if (promote_len) {
            append_seen_line(promote_line, promote_len);
            append_diag_line(promote_line, promote_len);
        }
        if (stats_len) append_seen_line(stats_line, stats_len);
        if (autopick_len) append_seen_line(autopick_line, autopick_len);
        for (size_t p = 0; p < out_pkt_cnt; p++) {
            send_s16_pkt(out_pkts[p], out_pkt_lens[p]);
            if (raw_sock >= 0) {
                (void)sendto(raw_sock, out_pkts[p], out_pkt_lens[p] * sizeof(short),
                             MSG_DONTWAIT | MSG_NOSIGNAL,
                             (const struct sockaddr *)&raw_dest, raw_dest_len);
            }
        }

        off += chunk;
    }
}

static int alice_deaf;

/* Джарвис обновляет файл дважды в секунду. Старый файл остался от другой сборки: Алиса слышит. */
static int deaf_wanted(void) {
    enum { FRESH_S = 5 };
    struct stat st;
    if (!deaf_path[0] || stat(deaf_path, &st) != 0) return 0;
    long age = (long)(time(NULL) - st.st_mtime);
    return age <= FRESH_S && age >= -FRESH_S;
}

/* Раз в четверть секунды основного канала: просили ли не давать звук Алисе. */
static void check_alice_deaf(size_t frames) {
    enum { EVERY = 4000 };
    static size_t passed = EVERY;
    static unsigned int notes;
    passed += frames;
    if (passed < EVERY && !__atomic_load_n(&jarvis_gone, __ATOMIC_RELAXED)) return;
    passed = 0;
    int deaf = !__atomic_load_n(&jarvis_gone, __ATOMIC_RELAXED) && deaf_wanted();
    if (__atomic_exchange_n(&alice_deaf, deaf, __ATOMIC_RELAXED) == deaf || notes >= 64) return;
    notes++;
    const char *line = deaf ? "alice_deaf on\n" : "alice_deaf off\n";
    append_diag_line(line, strlen(line));
}

void *YandexVqeC_GetOutputChannelData(void *engine, unsigned int kind, unsigned int index,
                                      const float **data, size_t *frames) {
    int saved = errno;
    if (!real_output) {
        real_output = (vqe_output_fn)dlsym(RTLD_NEXT, "YandexVqeC_GetOutputChannelData");
        if (!real_output) _exit(2); /* без оригинала maind работать не может */
    }
    errno = saved;
    void *err = real_output(engine, kind, index, data, frames);
    saved = errno;

    if (!err && data && *data && frames && *frames > 0 && *frames <= 4096) {
        ensure_setup();
        if (active_proc) {
            __atomic_store_n(&vqe_seen, 1, __ATOMIC_RELAXED);
            note_channel(kind, index, *frames);
            if (kind == want_kind && index == want_index) {
                /* Основной пакет будит того, кто читает обе очереди, поэтому он идёт вторым. */
                send_multi(engine, *data, *frames);
                send_pcm_dgram(sock, &dest, dest_len, *data, *frames, gain);
                check_alice_deaf(*frames);
            }
            if (raw_sock >= 0 && kind == 1 && index == 0) {
                send_pcm_dgram(raw_sock, &raw_dest, raw_dest_len, *data, *frames, 1.0f);
            }
            static const float silence[4096];
            if (__atomic_load_n(&alice_deaf, __ATOMIC_RELAXED)) *data = silence;
        }
    }
    errno = saved;
    return err;
}

int snd_pcm_open(void **pcmp, const char *name, int stream, int mode) {
    int saved = errno;
    resolve_alsa_syms();
    if (!real_pcm_open) {
        errno = ENOSYS;
        return -ENOSYS;
    }
    errno = saved;
    int ret = real_pcm_open(pcmp, name, stream, mode);
    saved = errno;

    if (ret == 0 && stream == 1 && pcmp && *pcmp) {
        ensure_setup();
        if (active_proc && !__atomic_load_n(&vqe_seen, __ATOMIC_RELAXED)) {
            lock_alsa();
            struct alsa_slot *s = find_slot_locked(*pcmp, 1);
            if (s) {
                s->configured = 0;
                s->promoted = 0;
                s->grace_frames = 0;
            }
            unlock_alsa();

            static int open_logged;
            if (__atomic_fetch_add(&open_logged, 1, __ATOMIC_RELAXED) < 16) {
                char line[128];
                int n = snprintf(line, sizeof line, "alsa open name=%.64s stream=%d\n",
                                 name ? name : "", stream);
                if (n > 0) append_diag_line(line, (size_t)n < sizeof line ? (size_t)n : sizeof line - 1);
            }
        }
    }
    errno = saved;
    return ret;
}

int snd_pcm_hw_params(void *pcm, void *params) {
    int saved = errno;
    resolve_alsa_syms();
    if (!real_hw_params) {
        errno = ENOSYS;
        return -ENOSYS;
    }
    errno = saved;
    int ret = real_hw_params(pcm, params);
    saved = errno;

    if (ret == 0 && pcm && params) {
        ensure_setup();
        if (active_proc && !__atomic_load_n(&vqe_seen, __ATOMIC_RELAXED)) {
            int tracked = 0;
            lock_alsa();
            tracked = find_slot_locked(pcm, 0) != NULL;
            unlock_alsa();

            if (!tracked && real_pcm_stream && real_pcm_stream(pcm) == 1) {
                tracked = 1;
            }

            if (tracked) {
                unsigned int channels = 0, rate = 0;
                int format = -1, access = -1, dir = 0;
                int rc_ch = real_get_channels ? real_get_channels(params, &channels) : -1;
                int rc_fmt = real_get_format ? real_get_format(params, &format) : -1;
                int rc_rate = real_get_rate ? real_get_rate(params, &rate, &dir) : -1;
                if (rc_ch == 0 && rc_fmt == 0 && rc_rate == 0) {
                    if (alsa_supported(channels, format, rate)) {
                        if (real_get_access) (void)real_get_access(params, &access);
                        unsigned int pick = 0;
                        if (want_alsa_ch >= 0 && (unsigned int)want_alsa_ch < channels) {
                            pick = (unsigned int)want_alsa_ch;
                        } else if (channels == 1) {
                            pick = 0;
                        } else if (channels >= 7) {
                            pick = 6;
                        }
                        int promoted = (!has_vqe_symbol || force_alsa) ? 1 : 0;

                        lock_alsa();
                        struct alsa_slot *s = find_slot_locked(pcm, 1);
                        if (s) {
                            s->channels = channels;
                            s->format = format;
                            s->rate = rate;
                            s->access = access;
                            s->pick = pick;
                            s->promoted = promoted;
                            s->pkt_len = 0;
                            s->decim_sum = 0;
                            s->decim_cnt = 0;
                            s->grace_frames = 0;
                            s->stats_frames = 0;
                            s->stats_done = 0;
                            memset(s->ch_peak, 0, sizeof s->ch_peak);
                            s->configured = 1;
                        }
                        unlock_alsa();

                        char dline[144];
                        int dn = snprintf(dline, sizeof dline,
                                          "alsa hw ch=%u fmt=%d rate=%u acc=%d pick=%u promoted=%d\n",
                                          channels, format, rate, access, pick, promoted);
                        if (dn > 0) append_diag_line(dline, (size_t)dn < sizeof dline ? (size_t)dn : sizeof dline - 1);

                        if (promoted) {
                            char line[128];
                            int n = snprintf(line, sizeof line, "alsa ch=%u fmt=%d rate=%u acc=%d pick=%u\n",
                                             channels, format, rate, access, pick);
                            if (n > 0) append_seen_line(line, (size_t)n < sizeof line ? (size_t)n : sizeof line - 1);
                        }
                    } else {
                        static int unsupported_logged;
                        if (!__atomic_exchange_n(&unsupported_logged, 1, __ATOMIC_ACQ_REL)) {
                            char line[128];
                            int n = snprintf(line, sizeof line, "alsa unsupported ch=%u fmt=%d rate=%u\n",
                                             channels, format, rate);
                            if (n > 0) append_diag_line(line, (size_t)n < sizeof line ? (size_t)n : sizeof line - 1);
                        }
                    }
                } else {
                    static int hw_err_logged;
                    if (!__atomic_exchange_n(&hw_err_logged, 1, __ATOMIC_ACQ_REL)) {
                        char line[128];
                        int n = snprintf(line, sizeof line, "alsa hw_params_err sym=%d%d%d rc=%d,%d,%d\n",
                                         real_get_channels != NULL, real_get_format != NULL, real_get_rate != NULL,
                                         rc_ch, rc_fmt, rc_rate);
                        if (n > 0) append_diag_line(line, (size_t)n < sizeof line ? (size_t)n : sizeof line - 1);
                    }
                }
            }
        }
    }
    errno = saved;
    return ret;
}

long snd_pcm_readi(void *pcm, void *buffer, unsigned long size) {
    int saved = errno;
    resolve_alsa_syms();
    if (!real_readi) {
        errno = ENOSYS;
        return -ENOSYS;
    }
    errno = saved;
    long ret = real_readi(pcm, buffer, size);
    saved = errno;

    if (ret > 0) {
        capture_alsa(pcm, buffer, NULL, ret);
    }
    errno = saved;
    return ret;
}

long snd_pcm_readn(void *pcm, void **bufs, unsigned long size) {
    int saved = errno;
    resolve_alsa_syms();
    if (!real_readn) {
        errno = ENOSYS;
        return -ENOSYS;
    }
    errno = saved;
    long ret = real_readn(pcm, bufs, size);
    saved = errno;

    if (ret > 0) {
        capture_alsa(pcm, NULL, (const void **)bufs, ret);
    }
    errno = saved;
    return ret;
}

int snd_pcm_close(void *pcm) {
    int saved = errno;
    resolve_alsa_syms();
    if (pcm) {
        lock_alsa();
        for (int i = 0; i < ALSA_SLOTS; i++) {
            if (alsa_slots[i].active && alsa_slots[i].pcm == pcm) {
                memset(&alsa_slots[i], 0, sizeof alsa_slots[i]);
            }
        }
        unlock_alsa();
    }
    if (!real_pcm_close) {
        errno = ENOSYS;
        return -ENOSYS;
    }
    errno = saved;
    return real_pcm_close(pcm);
}
