/* Микрофон выключен кнопкой: обработка не должна слышать динамик без эха. */
#define STAT_PATH "test-mics.txt"
#define main jarvis_vqe_main
#include "../jarvis_vqe.c"
#undef main
#include <assert.h>

static void mute_discards_history(void) {
    int fd[2];
    assert(socketpair(AF_UNIX, SOCK_DGRAM, 0, fd) == 0);
    vqe_state_t state = {.orion = 1};
    float samples[] = {0.25f, -0.25f};
    mic_stat_feed(state.muted, samples, 1, NULL, 0, 2, 4);
    mic_stat_feed(state.muted, samples, 1, NULL, 0, 1, 4);
    assert(g_mic_stat.len == 1 && g_mic_stat.n == 1);
    assert(access(STAT_PATH, F_OK) == 0);
    assert(send(fd[0], "MUTE 1", 6, 0) == 6);
    poll_ctl(fd[1], &state);
    assert(state.muted && !g_mic_stat.len && !g_mic_stat.n);
    mic_stat_feed(state.muted, samples, 1, NULL, 0, 2, 4);
    assert(!g_mic_stat.len && !g_mic_stat.n);
    assert(access(STAT_PATH, F_OK) != 0);
    assert(send(fd[0], "MUTE 0", 6, 0) == 6);
    poll_ctl(fd[1], &state);
    assert(!state.muted);
    mic_stat_feed(state.muted, samples, 1, NULL, 0, 1, 4);
    assert(!g_mic_stat.len && g_mic_stat.n == 1);
    reset_mic_stats();
    close(fd[0]);
    close(fd[1]);
}

#define FRAMES 64
#define MICS 4
#define SPKS 4
#define CH (MICS + SPKS)

/* Блок с карты: микрофоны держат уровень level, живые ещё и шумят. Возвращает громкость динамика для обработки. */
static float heard(int fmt, int32_t level, int alive_from) {
    int32_t wide[FRAMES * CH];
    int16_t narrow[FRAMES * CH];
    float spk[FRAMES * SPKS], sum = 0;
    for (int i = 0; i < FRAMES * SPKS; i++) spk[i] = i & 1 ? 0.2f : -0.2f;
    for (int i = 0; i < FRAMES; i++)
        for (int c = 0; c < CH; c++) {
            int32_t v = c < MICS ? level + (i >= alive_from && (i & 1)) : (i & 1 ? 900 : -900);
            wide[i * CH + c] = v;
            narrow[i * CH + c] = (int16_t)v;
        }
    const void *buf = fmt == ALSA_FORMAT_S32_LE ? (const void *)wide : (const void *)narrow;
    hide_speaker_from_dead_mics(spk, FRAMES * SPKS, chunk_mics_flat(buf, fmt, FRAMES, CH, MICS) ? 32 : 0);
    for (int i = 0; i < FRAMES * SPKS; i++) sum += fabsf(spk[i]);
    return sum / (FRAMES * SPKS);
}

static int bad;
static void eq(const char *what, float got, float want) {
    if (fabsf(got - want) > 0.001f) { printf("dead_mics: %s: %.3f вместо %.3f\n", what, got, want); bad = 1; }
}

int main(void) {
    mute_discards_history();
    const int fmts[2] = {ALSA_FORMAT_S16_LE, ALSA_FORMAT_S32_LE};
    for (int f = 0; f < 2; f++) {
        eq("выключены", heard(fmts[f], 0, FRAMES), 0);
        eq("выключены, но с постоянным уровнем", heard(fmts[f], -37, FRAMES), 0);
        eq("слышат тишину комнаты", heard(fmts[f], 0, 0), 0.2f);
        eq("включили посреди блока", heard(fmts[f], 0, FRAMES / 2), 0.2f);
    }
    hide_speaker_from_dead_mics(NULL, 8, 100); /* у сырого захвата динамика нет */
    if (!bad) puts("dead_mics: ok");
    return bad;
}
