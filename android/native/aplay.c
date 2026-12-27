#include <arpa/inet.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <unistd.h>

#define OUTPUT_MAGIC UINT32_C(0x594a5031)
#define MAX_CHUNK 4096

static int parse_number(const char *text, int minimum, int maximum) {
    char *end;
    errno = 0;
    long number = strtol(text, &end, 10);
    if (errno || end == text || *end || number < minimum || number > maximum)
        return -1;
    return (int)number;
}

static int send_all(int fd, const void *data, size_t length) {
    const unsigned char *cursor = data;
    while (length > 0) {
        ssize_t sent = send(fd, cursor, length, MSG_NOSIGNAL);
        if (sent < 0 && errno == EINTR)
            continue;
        if (sent <= 0)
            return -1;
        cursor += sent;
        length -= (size_t)sent;
    }
    return 0;
}

static int stream_pcm(int fd, int rate, int channels) {
    uint32_t header[] = {htonl(OUTPUT_MAGIC), htonl((uint32_t)rate), htonl((uint32_t)channels)};
    if (send_all(fd, header, sizeof(header)) < 0)
        return -1;

    unsigned char pcm[MAX_CHUNK];
    size_t residue = 0;
    size_t frame_bytes = 2 * (size_t)channels;
    for (;;) {
        ssize_t count = read(STDIN_FILENO, pcm + residue, sizeof(pcm) - residue);
        if (count < 0 && errno == EINTR)
            continue;
        if (count < 0)
            return -1;
        if (count == 0)
            break;

        size_t available = (size_t)count + residue;
        residue = available % frame_bytes;
        size_t size = available - residue;
        if (size == 0)
            continue;
        uint32_t chunk_length = htonl((uint32_t)size);
        if (send_all(fd, &chunk_length, sizeof(chunk_length)) < 0 || send_all(fd, pcm, size) < 0)
            return -1;
        memmove(pcm, pcm + size, residue);
    }

    if (residue) {
        errno = EINVAL;
        return -1;
    }

    uint32_t end_marker = 0;
    if (send_all(fd, &end_marker, sizeof(end_marker)) < 0)
        return -1;

    struct timeval timeout = {.tv_sec = 4};
    if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) < 0)
        return -1;
    unsigned char ack;
    ssize_t count;
    do {
        count = recv(fd, &ack, 1, 0);
    } while (count < 0 && errno == EINTR);
    if (count < 0)
        return -1;
    if (count == 1 && ack == 0)
        return 0;
    errno = EPIPE;
    return -1;
}

int main(int argc, char **argv) {
    int rate = 48000;
    int channels = 1;
    int option;
    while ((option = getopt(argc, argv, "qD:t:f:r:c:B:F:")) != -1) {
        switch (option) {
        case 'q':
        case 'D': // AudioTrack uses Android's current media route.
        case 'B':
        case 'F':
            break;
        case 't':
            if (strcmp(optarg, "raw") == 0)
                break;
            fprintf(stderr, "aplay: expected raw PCM input\n");
            return 2;
        case 'f':
            if (strcmp(optarg, "S16_LE") == 0)
                break;
            fprintf(stderr, "aplay: expected S16_LE samples\n");
            return 2;
        case 'r':
            rate = parse_number(optarg, 4000, 192000);
            break;
        case 'c':
            channels = parse_number(optarg, 1, 2);
            break;
        default:
            return 2;
        }
    }

    if (rate < 0 || channels < 0 || optind != argc) {
        fprintf(stderr, "aplay: invalid sample rate, channel count, or input argument\n");
        return 2;
    }

    const char *dir = getenv("YJ_DIR");
    if (dir == NULL || *dir == '\0')
        dir = ".";
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    int path_length = snprintf(address.sun_path, sizeof(address.sun_path), "%s/out.sock", dir);
    if (path_length < 0 || (size_t)path_length >= sizeof(address.sun_path)) {
        fprintf(stderr, "aplay: output socket path is too long\n");
        return 1;
    }
#ifdef __APPLE__
    address.sun_len = sizeof(address);
#endif

    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        perror("aplay: socket");
        return 1;
    }
    int send_buffer = MAX_CHUNK;
    int result = setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &send_buffer, sizeof(send_buffer));
    if (result == 0)
        result = connect(fd, (const struct sockaddr *)&address, sizeof(address));
    if (result == 0)
        result = stream_pcm(fd, rate, channels);
    if (result < 0)
        perror("aplay: audio output");
    close(fd);
    return result < 0 ? 1 : 0;
}
