#include <tinyalsa/asoundlib.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
#include <poll.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// tulip-d1: four microphones and a reference channel.
static int capture(struct pcm *p, const char *path, int channel) {
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    if (strlen(path) >= sizeof addr.sun_path) return 2;
    strcpy(addr.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_DGRAM, 0);
    if (fd < 0 || connect(fd, (void *)&addr, sizeof addr)) {
        perror("mic.sock");
        return 1;
    }
    int32_t raw[1024][5];
    int16_t mono[1024];
    for (;;) {
        int n = pcm_readi(p, raw, 1024);
        if (n <= 0) return 1;
        for (int i = 0; i < n; ++i) mono[i] = raw[i][channel] >> 16;
        if (send(fd, mono, n * 2, 0) != n * 2) return 1;
    }
}

// jarvisd calls mini1-pcm RATE with mono S16_LE on stdin.

// Keep 100 ms in the device before starting. If the producer stalls,
// write a ramp to silence instead of letting the amplifier repeat a sample.
static int emit(struct pcm *p, int16_t *buf, int frames) {
    for (int i = 0; i < frames;) {
        int n = pcm_writei(p, buf + 2*i, frames-i);
        if (n <= 0) return 1;
        i += n;
    }
    return 0;
}

static int play(struct pcm *p, unsigned rate) {
    unsigned phase = 0;
    int previous = 0, last = 0, fade = 0, started = 0;
    int16_t in[480], out[5760];
    struct pollfd input = {.fd = STDIN_FILENO, .events = POLLIN};
    for (;;) {
        int ready = poll(&input, 1, !started ? -1 : (started < 4800 ? 50 : 8));
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0) return 1;
        ssize_t bytes = ready ? read(STDIN_FILENO, in, sizeof in) : 0;
        if (bytes < 0 && errno == EINTR) continue;
        if (bytes < 0 || bytes % 2) return 1;
        if (!bytes) {
            if (!started) return 0;
            if (!ready && started >= 4800 && pcm_get_delay(p) > 1440) continue;
            // Five ms release followed by five ms of digital silence.
            for (int i = 0; i < 480; ++i)
                out[2*i] = out[2*i+1] = i < 240 ? last * (239-i) / 240 : 0;
            if (emit(p, out, 480)) return 1;
            if (ready) return pcm_drain(p) != 0;
            if (started < 4800) started += 480;
            previous = last = fade = 0;
            continue;
        }
        int count = 0;
        for (ssize_t i = 0; i < bytes/2; ++i) {
            int x = in[i];
            phase += 48000;
            while (phase >= rate) {
                phase -= rate;
                int value = x + (int)(((int64_t)previous-x)*phase/48000);
                if (fade < 240) ++fade;
                last = value * fade / 960;
                out[2*count] = out[2*count+1] = last;
                ++count;
            }
            previous = x;
        }
        if (started < 4800) started += count;
        if (emit(p, out, count)) return 1;
    }
}

int main(int argc, char **argv) {
    if (argc != 2 && argc != 3) return 2;
    int mic = argc == 3;
    int arg = atoi(argv[argc-1]);
    if (mic ? (arg < 0 || arg > 3) : (arg < 8000 || arg > 48000)) return 2;
    struct pcm_config cfg = {
        .channels = mic ? 5 : 2, .rate = mic ? 16000 : 48000,
        .format = mic ? PCM_FORMAT_S32_LE : PCM_FORMAT_S16_LE,
        .period_size = mic ? 1024 : 960, .period_count = mic ? 4 : 8,
        .start_threshold = mic ? 1 : 4800
    };
    struct pcm *p = pcm_open(mic ? 2 : 1, 0, mic ? PCM_IN : PCM_OUT, &cfg);
    int rc = 1;
    if (pcm_is_ready(p)) rc = mic ? capture(p, argv[1], arg) : play(p, arg);
    if (rc) fprintf(stderr, "PCM: %s\n", pcm_get_error(p));
    pcm_close(p);
    return rc;
}
