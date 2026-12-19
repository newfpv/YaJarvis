/* Android Станция 1 (tulip): нет aplay и libasound. Читает моно S16_LE со stdin и играет через
 * OpenSL ES, то есть через AudioFlinger: звук смешивается с Алисой и подчиняется её громкости.
 * Интерфейс тот же, что у mini1-pcm: android-pcm <частота>.
 *
 * Сборка (NDK r25, API 23):
 *   aarch64-linux-android23-clang -O2 -s -o android-pcm station/android-pcm.c -lOpenSLES
 */
#include <SLES/OpenSLES.h>
#include <SLES/OpenSLES_Android.h>
#include <errno.h>
#include <semaphore.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

#define SLOTS 6
#define SLOT_BYTES 3840 /* 40 мс при 48 кГц моно s16 */
#define STALL_SECONDS 5 /* дольше AudioFlinger не возвращает буфер только при зависшем выводе */

static sem_t free_slots;
static uint8_t slot[SLOTS][SLOT_BYTES];

static void on_done(SLAndroidSimpleBufferQueueItf queue, void *ctx) {
    (void)queue;
    (void)ctx;
    sem_post(&free_slots);
}

/* sem_wait с ограничением: при зависшем звуковом тракте не держим процесс (и пишущего в pipe) вечно */
static int wait_slot(void) {
    for (;;) {
        struct timespec until;
        clock_gettime(CLOCK_REALTIME, &until);
        until.tv_sec += STALL_SECONDS;
        if (sem_timedwait(&free_slots, &until) == 0) return 0;
        if (errno != EINTR) {
            fprintf(stderr, "android-pcm: вывод звука не отвечает\n");
            return -1;
        }
    }
}

#define CHECK(call, what) do { \
    SLresult r_ = (call); \
    if (r_ != SL_RESULT_SUCCESS) { fprintf(stderr, "android-pcm: %s: 0x%x\n", what, (unsigned)r_); return 1; } \
} while (0)

int main(int argc, char **argv) {
    if (argc != 2) return 2;
    char *end;
    long rate = strtol(argv[1], &end, 10);
    if (*end || rate < 8000 || rate > 48000) return 2;

    SLObjectItf engine_obj, mix_obj, player_obj;
    SLEngineItf engine;
    SLPlayItf play;
    SLAndroidSimpleBufferQueueItf queue;

    CHECK(slCreateEngine(&engine_obj, 0, NULL, 0, NULL, NULL), "slCreateEngine");
    CHECK((*engine_obj)->Realize(engine_obj, SL_BOOLEAN_FALSE), "engine realize");
    CHECK((*engine_obj)->GetInterface(engine_obj, SL_IID_ENGINE, &engine), "engine interface");
    CHECK((*engine)->CreateOutputMix(engine, &mix_obj, 0, NULL, NULL), "output mix");
    CHECK((*mix_obj)->Realize(mix_obj, SL_BOOLEAN_FALSE), "mix realize");

    SLDataLocator_AndroidSimpleBufferQueue loc_bq = {SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE, SLOTS};
    SLDataFormat_PCM format = {SL_DATAFORMAT_PCM, 1, (SLuint32)rate * 1000, SL_PCMSAMPLEFORMAT_FIXED_16,
                               SL_PCMSAMPLEFORMAT_FIXED_16, SL_SPEAKER_FRONT_CENTER, SL_BYTEORDER_LITTLEENDIAN};
    SLDataSource source = {&loc_bq, &format};
    SLDataLocator_OutputMix loc_out = {SL_DATALOCATOR_OUTPUTMIX, mix_obj};
    SLDataSink sink = {&loc_out, NULL};
    const SLInterfaceID ids[1] = {SL_IID_ANDROIDSIMPLEBUFFERQUEUE};
    const SLboolean req[1] = {SL_BOOLEAN_TRUE};
    CHECK((*engine)->CreateAudioPlayer(engine, &player_obj, &source, &sink, 1, ids, req), "player");
    CHECK((*player_obj)->Realize(player_obj, SL_BOOLEAN_FALSE), "player realize");
    CHECK((*player_obj)->GetInterface(player_obj, SL_IID_PLAY, &play), "play interface");
    CHECK((*player_obj)->GetInterface(player_obj, SL_IID_ANDROIDSIMPLEBUFFERQUEUE, &queue), "queue interface");

    sem_init(&free_slots, 0, SLOTS);
    CHECK((*queue)->RegisterCallback(queue, on_done, NULL), "callback");
    CHECK((*play)->SetPlayState(play, SL_PLAYSTATE_PLAYING), "play state");

    unsigned next = 0;
    uint8_t spare = 0; /* непарный байт чтения: половину отсчёта терять нельзя, иначе весь звук сдвинется на байт */
    int have_spare = 0;
    for (;;) {
        if (wait_slot() < 0) return 1;
        size_t off = have_spare ? 1 : 0;
        if (have_spare) slot[next][0] = spare;
        ssize_t n = read(0, slot[next] + off, SLOT_BYTES - off);
        if (n < 0 && errno == EINTR) { sem_post(&free_slots); continue; }
        if (n <= 0) { sem_post(&free_slots); break; }
        size_t total = (size_t)n + off;
        have_spare = (int)(total & 1);
        if (have_spare) spare = slot[next][--total];
        if (total == 0) { sem_post(&free_slots); continue; }
        CHECK((*queue)->Enqueue(queue, slot[next], (SLuint32)total), "enqueue");
        next = (next + 1) % SLOTS;
    }
    for (int i = 0; i < SLOTS; i++) {
        if (wait_slot() < 0) return 1;
    }
    usleep(150000);
    (*play)->SetPlayState(play, SL_PLAYSTATE_STOPPED);
    (*player_obj)->Destroy(player_obj);
    (*mix_obj)->Destroy(mix_obj);
    (*engine_obj)->Destroy(engine_obj);
    return 0;
}
