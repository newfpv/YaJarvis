/* Опорный звук от нескольких процессов: одновременные звуки складываются, а не ждут друг друга. */
#define main jarvis_vqe_main
#include "../jarvis_vqe.c"
#undef main

#define TICK 480 /* 10 мс при 48 кГц */

static char sock_path[64];

/* Отдельный процесс, как у колонки: на каждое число из канала шлёт кадр такой громкости. */
static int sender(void) {
    int ctl[2];
    if (pipe(ctl) != 0) exit(2);
    if (fork() == 0) {
        close(ctl[1]);
        int fd = socket(AF_UNIX, SOCK_DGRAM, 0);
        struct sockaddr_un addr = {.sun_family = AF_UNIX};
        strcpy(addr.sun_path, sock_path);
        int16_t level, pcm[TICK];
        while (read(ctl[0], &level, sizeof(level)) == (ssize_t)sizeof(level)) {
            for (int i = 0; i < TICK; i++) pcm[i] = level;
            if (sendto(fd, pcm, sizeof(pcm), 0, (struct sockaddr *)&addr, sizeof(addr)) < 0) _exit(3);
        }
        _exit(0);
    }
    close(ctl[0]);
    return ctl[1];
}

static void play(int ctl, int16_t level, int fd, ref_ring_t *r) {
    uint64_t before = r->packets;
    if (write(ctl, &level, sizeof(level)) != (ssize_t)sizeof(level)) exit(2);
    for (int i = 0; i < 2000 && r->packets == before; i++) {
        drain_ref_sock(fd, r);
        usleep(1000);
    }
    if (r->packets != before + 1) {
        puts("ref_mix: пакет не пришёл");
        exit(1);
    }
}

/* Что услышит эхоподавление в следующие 10 мс. */
static int hear(ref_ring_t *r, unsigned rate) {
    float out[TICK];
    uint32_t frames = TICK * rate / 48000;
    pull_ref_samples(r, out, frames, rate);
    return (int)lrintf(out[frames / 2] * 32768.0f);
}

#define CHECK(what, got, want) do { \
    int g = (got), w = (want); \
    if (g != w) { printf("ref_mix: %s: %d вместо %d\n", what, g, w); return 1; } \
} while (0)

int main(void) {
    snprintf(sock_path, sizeof(sock_path), "/tmp/ref-mix-%d.sock", (int)getpid());
    int fd = open_ref_socket(sock_path);
    ref_ring_t *r = calloc(1, sizeof(*r));
    if (fd < 0 || !r) return 2;

    /* Музыка приходит на кадр раньше эха: этот запас должен сохраняться. */
    int music = sender();
    play(music, 1000, fd, r);
    for (int i = 0; i < 10; i++) {
        play(music, 1000, fd, r);
        CHECK("музыка", hear(r, 48000), 1000);
    }
    int cue = sender();
    for (int i = 0; i < 30; i++) {
        play(music, 1000, fd, r);
        play(cue, 200, fd, r);
        CHECK("сигнал поверх музыки", hear(r, 48000), 1200);
    }
    play(music, 2000, fd, r);
    CHECK("запас музыки", hear(r, 48000), 1000);
    play(music, 2000, fd, r);
    CHECK("музыка после сигнала не отстаёт", hear(r, 48000), 2000);
    CHECK("остаток", hear(r, 48000), 2000);
    CHECK("тишина", hear(r, 48000), 0);

    play(music, 1000, fd, r);
    play(cue, 200, fd, r);
    CHECK("захват 16 кГц", hear(r, 16000), 1200);
    while (hear(r, 48000)) {}

    /* Каждый новый трек — новый процесс: за вечер их больше, чем очередей. */
    for (int16_t i = 0; i < 12; i++) {
        int next = sender();
        play(next, (int16_t)(300 + i), fd, r);
        CHECK("новый трек", hear(r, 48000), 300 + i);
        close(next);
    }
    close(music);
    close(cue);
    close(fd);
    free(r);
    unlink(sock_path);
    puts("ref_mix: OK");
    return 0;
}
