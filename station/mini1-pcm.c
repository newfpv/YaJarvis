/* YNDX-0004 has an ARM32 ALSA library even when the assistant runs as ARM64.
 * Read mono S16_LE on stdin; keep the volume and mixing of Alice's default PCM. */
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/sem.h>
#include <sys/shm.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

typedef struct snd_pcm pcm_t;
enum { PLAYBACK = 0, S16_LE = 2, RW_INTERLEAVED = 3 };

#define LOAD(name) do { \
    name = dlsym(library, #name); \
    if (!name) { fprintf(stderr, "%s\n", dlerror()); return 1; } \
} while (0)

/* The mixer is in the same 32-bit ALSA userland as PCM. Only access the
 * simple playback control verified on YNDX-0004. Never infer a control from
 * its index or write an unexpected hardware range. */
typedef struct snd_mixer mixer_t;
typedef struct snd_mixer_elem elem_t;
static int master(void *library, const char *request, int out_fd) {
    int (*snd_mixer_open)(mixer_t **, int);
    int (*snd_mixer_close)(mixer_t *);
    int (*snd_mixer_attach)(mixer_t *, const char *);
    int (*snd_mixer_selem_register)(mixer_t *, void *, void **);
    int (*snd_mixer_load)(mixer_t *);
    elem_t *(*snd_mixer_first_elem)(mixer_t *);
    elem_t *(*snd_mixer_elem_next)(elem_t *);
    const char *(*snd_mixer_selem_get_name)(elem_t *);
    unsigned (*snd_mixer_selem_get_index)(elem_t *);
    int (*snd_mixer_selem_has_playback_volume)(elem_t *);
    int (*snd_mixer_selem_get_playback_volume_range)(elem_t *, long *, long *);
    int (*snd_mixer_selem_get_playback_volume)(elem_t *, int, long *);
    int (*snd_mixer_selem_set_playback_volume_all)(elem_t *, long);
    int (*snd_mixer_selem_has_playback_switch)(elem_t *);
    int (*snd_mixer_selem_set_playback_switch_all)(elem_t *, int);
    LOAD(snd_mixer_open);
    LOAD(snd_mixer_close);
    LOAD(snd_mixer_attach);
    LOAD(snd_mixer_selem_register);
    LOAD(snd_mixer_load);
    LOAD(snd_mixer_first_elem);
    LOAD(snd_mixer_elem_next);
    LOAD(snd_mixer_selem_get_name);
    LOAD(snd_mixer_selem_get_index);
    LOAD(snd_mixer_selem_has_playback_volume);
    LOAD(snd_mixer_selem_get_playback_volume_range);
    LOAD(snd_mixer_selem_get_playback_volume);
    LOAD(snd_mixer_selem_set_playback_volume_all);
    int mute = request && (!strcmp(request, "mute") || !strcmp(request, "unmute"));
    if (mute) {
        LOAD(snd_mixer_selem_has_playback_switch);
        LOAD(snd_mixer_selem_set_playback_switch_all);
    }
    long step = 0;
    if (request && !mute) {
        char *end;
        step = strtol(request, &end, 10);
        if (end == request || *end || step < 0 || step > 32) return 2;
    }
    /* Reopen after writing. A cached selem value is not a hardware readback. */
    for (int pass = request ? 0 : 1; pass < 2; ++pass) {
        mixer_t *m;
        if (snd_mixer_open(&m, 0) < 0) return 1;
        int ok = 0;
        if (snd_mixer_attach(m, "hw:0") >= 0 &&
            snd_mixer_selem_register(m, NULL, NULL) >= 0 && snd_mixer_load(m) >= 0) {
            for (elem_t *e = snd_mixer_first_elem(m); e; e = snd_mixer_elem_next(e)) {
                if (strcmp(snd_mixer_selem_get_name(e), "Master") ||
                    snd_mixer_selem_get_index(e) != 0 || !snd_mixer_selem_has_playback_volume(e)) continue;
                long lo = -1, hi = -1, actual = -1;
                if (snd_mixer_selem_get_playback_volume_range(e, &lo, &hi) < 0 || lo != 0 || hi != 32) break;
                if (pass) {
                    if (snd_mixer_selem_get_playback_volume(e, 0, &actual) >= 0 && actual >= 0 && actual <= 32) {
                        if (out_fd >= 0) {
                            char num[32];
                            int len = snprintf(num, sizeof(num), "%ld\n", actual);
                            ok = len > 0 && write(out_fd, num, (size_t)len) == len;
                        } else {
                            printf("%ld\n", actual);
                            ok = 1;
                        }
                    }
                } else if (mute) {
                    ok = snd_mixer_selem_has_playback_switch(e) &&
                        snd_mixer_selem_set_playback_switch_all(e, !strcmp(request, "unmute")) >= 0;
                } else {
                    ok = snd_mixer_selem_set_playback_volume_all(e, step) >= 0;
                }
                break;
            }
        }
        snd_mixer_close(m);
        if (!ok) return 1;
    }
    return 0;
}

/* Jarvis interrupts playback with SIGINT. Without a handler the process died with the
 * mixer still open, and every later player hung on what it left behind. */
static volatile sig_atomic_t stopping;
static void on_stop(int sig) {
    (void)sig;
    stopping = 1;
    alarm(2); /* a stuck driver must not keep the process forever */
}

/* A player killed with SIGKILL leaves dmix shared memory that nobody is attached to.
 * libasound 1.2.1.2 does not reset it and the next snd_pcm_writei never returns.
 * Memory in use (Alice, another player) or created just now is left alone. */
static int orphaned(int id, struct shmid_ds *ds) {
    return shmctl(id, IPC_STAT, ds) == 0 && ds->shm_nattch == 0 && time(NULL) - ds->shm_ctime > 1;
}
static void drop_orphans(void) {
    static const key_t keys[] = { 0x400, 0x401 }; /* dmix and dsnoop of the station's asound.conf */
    for (size_t i = 0; i < sizeof(keys) / sizeof(*keys); ++i) {
        struct shmid_ds ds;
        int id = shmget(keys[i], 0, 0);
        if (id < 0 || !orphaned(id, &ds)) continue;
        usleep(20000);
        if (shmget(keys[i], 0, 0) != id || !orphaned(id, &ds)) continue;
        int sem = semget(keys[i], 0, 0);
        shmctl(id, IPC_RMID, NULL);
        if (sem >= 0) semctl(sem, 0, IPC_RMID);
        fprintf(stderr, "ALSA: removed abandoned mixer memory 0x%x\n", (unsigned)keys[i]);
    }
}

int main(int argc, char **argv) {
    if ((argc == 2 || argc == 3) && !strcmp(argv[1], "master")) {
        alarm(3);
        /* YNDX-0004 ALSA Lua plugin logs ShareContextCreate/Release to stdout. */
        int out_fd = dup(STDOUT_FILENO);
        if (out_fd >= 0) dup2(STDERR_FILENO, STDOUT_FILENO);
        void *library = dlopen("libasound.so.2", RTLD_NOW);
        int rc = library ? master(library, argc == 3 ? argv[2] : NULL, out_fd) : 1;
        if (out_fd >= 0) close(out_fd);
        return rc;
    }
    if (argc != 2) return 2;
    char *end;
    long rate = strtol(argv[1], &end, 10);
    if (*end || rate < 8000 || rate > 192000) return 2;

    void *library = dlopen("libasound.so.2", RTLD_NOW);
    if (!library) {
        fprintf(stderr, "%s\n", dlerror());
        return 1;
    }
    int (*snd_pcm_open)(pcm_t **, const char *, int, int);
    int (*snd_pcm_set_params)(pcm_t *, int, int, unsigned, unsigned, int, unsigned);
    long (*snd_pcm_writei)(pcm_t *, const void *, unsigned long);
    int (*snd_pcm_recover)(pcm_t *, int, int);
    int (*snd_pcm_drain)(pcm_t *);
    int (*snd_pcm_drop)(pcm_t *);
    int (*snd_pcm_close)(pcm_t *);
    const char *(*snd_strerror)(int);
    LOAD(snd_pcm_open);
    LOAD(snd_pcm_set_params);
    LOAD(snd_pcm_writei);
    LOAD(snd_pcm_recover);
    LOAD(snd_pcm_drain);
    LOAD(snd_pcm_drop);
    LOAD(snd_pcm_close);
    LOAD(snd_strerror);

    struct sigaction stop = { .sa_handler = on_stop }; /* no SA_RESTART: a blocked read or write returns */
    sigaction(SIGINT, &stop, NULL);
    sigaction(SIGTERM, &stop, NULL);
    drop_orphans();
    pcm_t *pcm;
    int err = snd_pcm_open(&pcm, "default", PLAYBACK, 0);
    if (err < 0) {
        fprintf(stderr, "ALSA open: %s\n", snd_strerror(err));
        return 1;
    }
    int ref_fd = -1;
    struct sockaddr_un ref_addr;
    socklen_t ref_len = 0;
    if (rate == 48000) {
        ref_fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
        if (ref_fd >= 0) {
            memset(&ref_addr, 0, sizeof(ref_addr));
            ref_addr.sun_family = AF_UNIX;
            const char *rp = "/tmp/jarvisd/ref.sock";
            strcpy(ref_addr.sun_path, rp);
            ref_len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(rp) + 1);
        }
    }
    err = snd_pcm_set_params(pcm, S16_LE, RW_INTERLEAVED, 2, (unsigned)rate, 1, 120000);
    if (err < 0) goto done;
    int16_t mono[480], stereo[960];
    size_t frames;
    while (!stopping && (frames = fread(mono, sizeof(*mono), 480, stdin)) > 0) {
        for (size_t i = 0; i < frames; ++i) {
            stereo[2 * i] = stereo[2 * i + 1] = mono[i];
        }
        for (size_t i = 0; i < frames && !stopping;) {
            long written = snd_pcm_writei(pcm, stereo + 2 * i, frames - i);
            if (written > 0) {
                if (ref_fd >= 0) {
                    (void)sendto(ref_fd, mono + i, (size_t)written * sizeof(*mono), MSG_DONTWAIT | MSG_NOSIGNAL,
                                 (const struct sockaddr *)&ref_addr, ref_len);
                }
                i += (size_t)written;
            } else {
                err = written ? snd_pcm_recover(pcm, (int)written, 1) : -EIO;
                if (err < 0) goto done;
            }
        }
    }
    if (!stopping) err = ferror(stdin) ? -EIO : snd_pcm_drain(pcm);
done:
    if (stopping) {
        snd_pcm_drop(pcm);
        err = 0;
    }
    if (ref_fd >= 0) close(ref_fd);
    if (err < 0) fprintf(stderr, "ALSA playback: %s\n", snd_strerror(err));
    snd_pcm_close(pcm);
    return err < 0;
}
