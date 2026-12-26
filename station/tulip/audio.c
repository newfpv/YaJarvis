#include <tinyalsa/asoundlib.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>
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
static int play(struct pcm *p, unsigned rate) {
    unsigned phase = 0;
    int16_t in[512], out[6144];
    size_t n;
    while ((n = fread(in, sizeof *in, 512, stdin))) {
        int count = 0;
        for (size_t i = 0; i < n; ++i) {
            phase += 48000;
            while (phase >= rate) {
                out[2*count] = out[2*count+1] = in[i] / 4;
                ++count;
                phase -= rate;
            }
        }
        for (int i = 0; i < count;) {
            int wrote = pcm_writei(p, out + 2*i, count-i);
            if (wrote <= 0) return 1;
            i += wrote;
        }
    }
    return pcm_drain(p) || ferror(stdin);
}

int main(int argc, char **argv) {
    if (argc != 2 && argc != 3) return 2;
    int mic = argc == 3;
    int arg = atoi(argv[argc-1]);
    if (mic ? (arg < 0 || arg > 3) : (arg < 8000 || arg > 48000)) return 2;
    struct pcm_config cfg = {
        .channels = mic ? 5 : 2, .rate = mic ? 16000 : 48000,
        .format = mic ? PCM_FORMAT_S32_LE : PCM_FORMAT_S16_LE,
        .period_size = 1024, .period_count = 4,
        .start_threshold = 1
    };
    struct pcm *p = pcm_open(mic ? 2 : 1, 0, mic ? PCM_IN : PCM_OUT, &cfg);
    int rc = 1;
    if (pcm_is_ready(p)) rc = mic ? capture(p, argv[1], arg) : play(p, arg);
    if (rc) fprintf(stderr, "PCM: %s\n", pcm_get_error(p));
    pcm_close(p);
    return rc;
}
