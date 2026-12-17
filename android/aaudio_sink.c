/*
 * aaudio_sink — минимальный вывод PCM (s16le) из stdin в Android AAudio (libaaudio.so).
 *
 * Используется в связке с mini1-pcm для озвучки YaJarvis на Android 9 без ALSA aplay.
 * Поток AAudio открывается только после чтения первых звуковых сэмплов и закрывается
 * на EOF, чтобы не удерживать аудиовыход в простое.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef int32_t aaudio_result_t;
typedef struct AAudioStreamBuilder AAudioStreamBuilder;
typedef struct AAudioStream AAudioStream;

#define AAUDIO_OK 0
#define AAUDIO_DIRECTION_OUTPUT 0
#define AAUDIO_SHARING_MODE_SHARED 0
#define AAUDIO_FORMAT_PCM_I16 1

static volatile sig_atomic_t g_stop = 0;
static void on_sig(int s) { (void)s; g_stop = 1; }

static aaudio_result_t (*p_create)(AAudioStreamBuilder **);
static void (*p_bdel)(AAudioStreamBuilder *);
static void (*p_setdir)(AAudioStreamBuilder *, int32_t);
static void (*p_setshare)(AAudioStreamBuilder *, int32_t);
static void (*p_setfmt)(AAudioStreamBuilder *, int32_t);
static void (*p_setch)(AAudioStreamBuilder *, int32_t);
static void (*p_setrate)(AAudioStreamBuilder *, int32_t);
static aaudio_result_t (*p_open)(AAudioStreamBuilder *, AAudioStream **);
static aaudio_result_t (*p_start)(AAudioStream *);
static aaudio_result_t (*p_write)(AAudioStream *, const void *, int32_t, int64_t);
static aaudio_result_t (*p_close)(AAudioStream *);
static const char *(*p_text)(aaudio_result_t);

static int load_aaudio(void **out_lib) {
    void *h = dlopen("libaaudio.so", RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        fprintf(stderr, "aaudio-sink: dlopen libaaudio.so: %s\n", dlerror());
        return -1;
    }
    *(void **)&p_create = dlsym(h, "AAudio_createStreamBuilder");
    *(void **)&p_bdel = dlsym(h, "AAudioStreamBuilder_delete");
    *(void **)&p_setdir = dlsym(h, "AAudioStreamBuilder_setDirection");
    *(void **)&p_setshare = dlsym(h, "AAudioStreamBuilder_setSharingMode");
    *(void **)&p_setfmt = dlsym(h, "AAudioStreamBuilder_setFormat");
    *(void **)&p_setch = dlsym(h, "AAudioStreamBuilder_setChannelCount");
    *(void **)&p_setrate = dlsym(h, "AAudioStreamBuilder_setSampleRate");
    *(void **)&p_open = dlsym(h, "AAudioStreamBuilder_openStream");
    *(void **)&p_start = dlsym(h, "AAudioStream_requestStart");
    *(void **)&p_write = dlsym(h, "AAudioStream_write");
    *(void **)&p_close = dlsym(h, "AAudioStream_close");
    *(void **)&p_text = dlsym(h, "AAudio_convertResultToText");
    if (!p_create || !p_open || !p_start || !p_write) {
        fprintf(stderr, "aaudio-sink: missing required AAudio symbols\n");
        dlclose(h);
        return -1;
    }
    *out_lib = h;
    return 0;
}

static AAudioStream *open_stream(int rate, int channels) {
    AAudioStreamBuilder *b = NULL;
    aaudio_result_t r = p_create(&b);
    if (r != AAUDIO_OK || !b) {
        fprintf(stderr, "aaudio-sink: createStreamBuilder rc=%d\n", r);
        return NULL;
    }
    if (p_setdir) p_setdir(b, AAUDIO_DIRECTION_OUTPUT);
    if (p_setshare) p_setshare(b, AAUDIO_SHARING_MODE_SHARED);
    if (p_setfmt) p_setfmt(b, AAUDIO_FORMAT_PCM_I16);
    if (p_setch) p_setch(b, channels);
    if (p_setrate) p_setrate(b, rate);

    AAudioStream *stream = NULL;
    r = p_open(b, &stream);
    if (p_bdel) p_bdel(b);
    if (r != AAUDIO_OK || !stream) {
        fprintf(stderr, "aaudio-sink: openStream rc=%d %s\n", r, p_text ? p_text(r) : "");
        return NULL;
    }
    r = p_start(stream);
    if (r != AAUDIO_OK) {
        fprintf(stderr, "aaudio-sink: requestStart rc=%d %s\n", r, p_text ? p_text(r) : "");
        if (p_close) p_close(stream);
        return NULL;
    }
    return stream;
}

static size_t read_full(int fd, uint8_t *buf, size_t max_bytes) {
    size_t got = 0;
    while (got < max_bytes && !g_stop) {
        ssize_t n = read(fd, buf + got, max_bytes - got);
        if (n > 0) {
            got += (size_t)n;
        } else if (n == 0) {
            break;
        } else if (errno == EINTR) {
            continue;
        } else {
            break;
        }
    }
    return got;
}

int main(int argc, char **argv) {
    int rate = 48000;
    int channels = 1;
    int chunk_frames = 1024;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--rate") == 0 && i + 1 < argc) rate = atoi(argv[++i]);
        else if (strcmp(argv[i], "--channels") == 0 && i + 1 < argc) channels = atoi(argv[++i]);
        else if (strcmp(argv[i], "--chunk") == 0 && i + 1 < argc) chunk_frames = atoi(argv[++i]);
        else if (strcmp(argv[i], "-h") == 0 || strcmp(argv[i], "--help") == 0) {
            printf("Usage: %s [--rate HZ] [--channels N] [--chunk FRAMES]\n", argv[0]);
            return 0;
        }
    }
    if (rate < 8000 || rate > 192000 || channels < 1 || channels > 8 || chunk_frames < 64) {
        fprintf(stderr, "aaudio-sink: invalid args (rate=%d ch=%d chunk=%d)\n", rate, channels, chunk_frames);
        return 2;
    }

    signal(SIGINT, on_sig);
    signal(SIGTERM, on_sig);
    signal(SIGPIPE, SIG_IGN);

    void *lib = NULL;
    if (load_aaudio(&lib) != 0) return 1;

    size_t frame_bytes = (size_t)channels * sizeof(int16_t);
    size_t buf_bytes = (size_t)chunk_frames * frame_bytes;
    uint8_t *buf = malloc(buf_bytes);
    if (!buf) {
        dlclose(lib);
        return 3;
    }

    AAudioStream *stream = NULL;
    size_t carry = 0;
    int rc = 0;
    while (!g_stop) {
        size_t n = read_full(STDIN_FILENO, buf + carry, buf_bytes - carry);
        size_t total = carry + n;
        size_t frames = total / frame_bytes;
        if (frames == 0) break;

        if (!stream) {
            stream = open_stream(rate, channels);
            if (!stream) {
                rc = 1;
                break;
            }
        }
        size_t off_frames = 0;
        while (off_frames < frames && !g_stop) {
            aaudio_result_t w = p_write(
                stream,
                buf + off_frames * frame_bytes,
                (int32_t)(frames - off_frames),
                1000000000LL
            );
            if (w > 0) {
                off_frames += (size_t)w;
            } else {
                fprintf(stderr, "aaudio-sink: write rc=%d %s\n", w, p_text ? p_text(w) : "");
                rc = 1;
                break;
            }
        }
        if (rc != 0) break;

        size_t consumed = frames * frame_bytes;
        carry = total - consumed;
        if (carry > 0) memmove(buf, buf + consumed, carry);
        if (n == 0) break;
    }

    if (stream && p_close) p_close(stream);
    free(buf);
    dlclose(lib);
    return rc;
}
