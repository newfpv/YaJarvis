/* vqe_tap.so рядом с Алисой: основной канал не меняется, а рядом идут BNR и сырой микрофон того же кадра.
 * Один файл — и поддельная библиотека прошивки (-DFAKE_VQE -shared), и сама проверка. Проверку назвать
 * maind и запустить с LD_PRELOAD=vqe_tap.so JARVIS_MIC_SOCKET=<папка>/mic.sock и ключом --platformd:
 *   0 — прошивка отдаёт все каналы, 1 — без BNR, 2 — только основной, 3 — три канала никто не слушает,
 *   4 — Алиса сама читает сырой 1:0 и главный 2:0, 5 — только 2:0 (Станция 1). */
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

enum { N = 480 };

#ifdef FAKE_VQE
int fake_missing, fake_asked, fake_freed;
void YandexVqeC_Error_Free(void *err) { fake_freed++; free(err); }
void *YandexVqeC_GetOutputChannelData(void *engine, unsigned int kind, unsigned int index, const float **data, size_t *frames) {
    static float out[16][N];
    (void)engine;
    fake_asked++;
    if ((kind == 8 && fake_missing >= 1) || (kind == 2 && fake_missing >= 2) || index) return malloc(1);
    for (int i = 0; i < N; i++) out[kind][i] = (float)(kind * 1000 + (unsigned)i) / 32768.0f;
    *data = out[kind];
    *frames = N;
    return NULL;
}
#else
extern int fake_missing, fake_asked, fake_freed;
void *YandexVqeC_GetOutputChannelData(void *, unsigned int, unsigned int, const float **, size_t *);

static int listen_at(const char *name) {
    struct sockaddr_un a = {.sun_family = AF_UNIX};
    const char *mic = getenv("JARVIS_MIC_SOCKET");
    snprintf(a.sun_path, sizeof a.sun_path, "%.*s/%s", (int)(strrchr(mic, '/') - mic), mic, name);
    unlink(a.sun_path);
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0);
    return bind(fd, (struct sockaddr *)&a, sizeof a) ? -1 : fd;
}

static int near(short got, int want) { return got >= want - 1 && got <= want + 1; }

/* В raw_mic.sock идёт один канал: 1:0, а если Алиса его не читает — 2:0. */
static int check_raw(int mode) {
    int mic = listen_at("mic.sock"), raw = listen_at("raw_mic.sock"), want = mode == 4 ? 1 : 2, bad = mic < 0 || raw < 0;
    for (int round = 0; round < 60 && !bad; round++) {
        const float *data = NULL;
        size_t n = 0;
        for (int kind = want; kind <= 2; kind++) bad |= YandexVqeC_GetOutputChannelData(NULL, (unsigned)kind, 0, &data, &n) != NULL;
        for (int part = 0; part < N / 160 && !bad; part++) {
            short one[161];
            bad |= recv(raw, one, sizeof one, 0) != 320;
            for (int i = 0; i < 160 && !bad; i++) bad |= !near(one[i], want * 1000 + part * 160 + i);
        }
        short extra;
        bad |= recv(raw, &extra, sizeof extra, 0) > 0;
    }
    printf("raw channel, firmware %d: %s\n", mode, bad ? "FAIL" : "ok");
    return bad;
}

int main(int argc, char **argv) {
    int mode = argc > 2 ? atoi(argv[2]) : 0, unheard = mode == 3;
    if (mode > 3) return check_raw(mode);
    fake_missing = unheard ? 0 : mode;
    int mic = listen_at("mic.sock"), multi = listen_at("multi.sock"), bad = mic < 0 || multi < 0;
    if (unheard) { close(multi); }
    for (int round = 0; round < 60 && !bad; round++) {
        const float *data = NULL;
        size_t n = 0;
        bad |= YandexVqeC_GetOutputChannelData(NULL, 6, 0, &data, &n) != NULL || n != N || !near((short)(data[5] * 32768.0f), 6005);
        for (int part = 0; part < N / 160 && !bad; part++) {
            short one[161], three[160 * 3 + 1];
            bad |= recv(mic, one, sizeof one, 0) != 320;
            if (unheard) continue;
            ssize_t got = recv(multi, three, sizeof three, 0);
            if (fake_missing == 2) { bad |= got > 0; continue; }
            bad |= got != 960;
            for (int i = 0; i < 160 && !bad; i++) {
                int at = part * 160 + i;
                bad |= !near(one[i], 6000 + at) || three[i * 3] != one[i]
                    || !near(three[i * 3 + 1], (fake_missing ? 6000 : 8000) + at) || !near(three[i * 3 + 2], 2000 + at);
            }
        }
    }
    /* Отказы прошивки освобождаем, а через полсекунды больше не спрашиваем. */
    /* Слушать некому — спросили два канала один раз и отстали. */
    int asked = unheard ? 60 + 2 : 60 + 60 * (2 - fake_missing) + 50 * fake_missing;
    bad |= fake_freed != 50 * fake_missing || fake_asked != asked;
    printf("tap channels, firmware %d: %s\n", mode, bad ? "FAIL" : "ok");
    return bad;
}
#endif
