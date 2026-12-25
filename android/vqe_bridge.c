/*
 * vqe-bridge: Forward 16 kHz s16le mono VQE microphone PCM from Yandex Quasar
 * (yio_audio:9850 on 1.149+ or audiod:9876 on 20201111) to YaJarvis UnixDatagram socket.
 */

#define _POSIX_C_SOURCE 200809L

#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define DEFAULT_MIC_SOCK     "/data/local/tmp/jarvisd/mic.sock"
#define DEFAULT_YIO_PORT     9850
#define DEFAULT_AUDIOD_PORT  9876
#define CHUNK_BYTES          320 /* 10 ms at 16 kHz s16le mono */
#define MAX_PKT_BYTES        (128 * 1024)

static atomic_int g_stop = 0;

static void on_sig(int sig) {
    (void)sig;
    atomic_store(&g_stop, 1);
}

static int pb_read_varint(const uint8_t *buf, size_t len, size_t *pos, uint64_t *out) {
    uint64_t val = 0;
    int shift = 0;
    while (*pos < len && shift <= 63) {
        uint8_t b = buf[(*pos)++];
        val |= (uint64_t)(b & 0x7f) << shift;
        if ((b & 0x80) == 0) {
            *out = val;
            return 0;
        }
        shift += 7;
    }
    return -1;
}

static int pb_skip_field(const uint8_t *buf, size_t len, size_t *pos, int wt) {
    uint64_t v = 0;
    switch (wt) {
        case 0: return pb_read_varint(buf, len, pos, &v);
        case 1: if (*pos + 8 > len) return -1; *pos += 8; return 0;
        case 2:
            if (pb_read_varint(buf, len, pos, &v) != 0 || *pos + v > len) return -1;
            *pos += (size_t)v;
            return 0;
        case 5: if (*pos + 4 > len) return -1; *pos += 4; return 0;
        default: return -1;
    }
}

static int is_vqe_name(const uint8_t *name, size_t nlen) {
    if (!name) return 0;
    return (nlen == 3 && memcmp(name, "vqe", 3) == 0) ||
           (nlen == 5 && memcmp(name, "vqe_0", 5) == 0);
}

static void parse_audio_input(const uint8_t *buf, size_t len,
                              const uint8_t **pcm_ptr, size_t *pcm_len, int *is_vqe) {
    *pcm_ptr = NULL;
    *pcm_len = 0;
    *is_vqe = 0;
    size_t pos = 0;
    while (pos < len) {
        uint64_t tag = 0;
        if (pb_read_varint(buf, len, &pos, &tag) != 0) return;
        int fn = (int)(tag >> 3), wt = (int)(tag & 7);
        if (fn == 1 && wt == 2) {
            uint64_t blen = 0;
            if (pb_read_varint(buf, len, &pos, &blen) != 0 || pos + blen > len) return;
            *pcm_ptr = buf + pos;
            *pcm_len = (size_t)blen;
            pos += (size_t)blen;
        } else if (fn == 3 && wt == 2) {
            uint64_t clen = 0;
            if (pb_read_varint(buf, len, &pos, &clen) != 0 || pos + clen > len) return;
            if (is_vqe_name(buf + pos, (size_t)clen)) *is_vqe = 1;
            pos += (size_t)clen;
        } else {
            if (pb_skip_field(buf, len, &pos, wt) != 0) return;
        }
    }
}

static void parse_io_audio_channels_vqe(const uint8_t *buf, size_t len,
                                        const uint8_t **pcm_ptr, size_t *pcm_len, int *is_vqe) {
    *pcm_ptr = NULL;
    *pcm_len = 0;
    *is_vqe = 0;
    size_t pos = 0;
    while (pos < len) {
        uint64_t tag = 0;
        if (pb_read_varint(buf, len, &pos, &tag) != 0) return;
        int fn = (int)(tag >> 3), wt = (int)(tag & 7);
        if (fn == 1 && wt == 2) {
            uint64_t clen = 0;
            if (pb_read_varint(buf, len, &pos, &clen) != 0 || pos + clen > len) return;
            const uint8_t *cb = buf + pos;
            size_t cp = 0, cend = (size_t)clen;
            uint64_t ch_type = 0;
            const uint8_t *ch_name = NULL;
            size_t ch_nlen = 0;
            const uint8_t *ch_data = NULL;
            size_t ch_dlen = 0;
            while (cp < cend) {
                uint64_t ctag = 0;
                if (pb_read_varint(cb, cend, &cp, &ctag) != 0) break;
                int cfn = (int)(ctag >> 3), cwt = (int)(ctag & 7);
                if (cfn == 1 && cwt == 0) {
                    if (pb_read_varint(cb, cend, &cp, &ch_type) != 0) break;
                } else if (cfn == 2 && cwt == 2) {
                    uint64_t l = 0;
                    if (pb_read_varint(cb, cend, &cp, &l) != 0 || cp + l > cend) break;
                    ch_name = cb + cp;
                    ch_nlen = (size_t)l;
                    cp += (size_t)l;
                } else if (cfn == 3 && cwt == 2) {
                    uint64_t l = 0;
                    if (pb_read_varint(cb, cend, &cp, &l) != 0 || cp + l > cend) break;
                    ch_data = cb + cp;
                    ch_dlen = (size_t)l;
                    cp += (size_t)l;
                } else {
                    if (pb_skip_field(cb, cend, &cp, cwt) != 0) break;
                }
            }
            if ((ch_type == 6 || ch_type == 1 || is_vqe_name(ch_name, ch_nlen)) &&
                ch_data && ch_dlen >= 2) {
                *pcm_ptr = ch_data;
                *pcm_len = ch_dlen;
                *is_vqe = 1;
                return;
            }
            pos += (size_t)clen;
        } else {
            if (pb_skip_field(buf, len, &pos, wt) != 0) return;
        }
    }
}

static int connect_local(int port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    struct sockaddr_in sa;
    memset(&sa, 0, sizeof(sa));
    sa.sin_family = AF_INET;
    sa.sin_port = htons((uint16_t)port);
    sa.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (connect(fd, (struct sockaddr *)&sa, sizeof(sa)) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

static int write_all(int fd, const uint8_t *buf, size_t len) {
    size_t sent = 0;
    while (sent < len) {
        ssize_t n = write(fd, buf + sent, len - sent);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) continue;
            return -1;
        }
        sent += (size_t)n;
    }
    return 0;
}

static int read_all(int fd, uint8_t *buf, size_t len) {
    size_t got = 0;
    while (got < len && !atomic_load(&g_stop)) {
        ssize_t n = read(fd, buf + got, len - got);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) continue;
            return -1;
        }
        got += (size_t)n;
    }
    return (got == len) ? 0 : -1;
}

static int send_quasar_packet(int fd, const uint8_t *payload, size_t len) {
    uint8_t hdr[4];
    hdr[0] = (uint8_t)(len & 0xff);
    hdr[1] = (uint8_t)((len >> 8) & 0xff);
    hdr[2] = (uint8_t)((len >> 16) & 0xff);
    hdr[3] = (uint8_t)((len >> 24) & 0xff);
    if (write_all(fd, hdr, 4) != 0) return -1;
    return write_all(fd, payload, len);
}

static void dgram_send_pcm(int ufd, const struct sockaddr_un *dst, socklen_t dst_len,
                           const uint8_t *pcm, size_t len, uint8_t *carry, size_t *carry_len,
                           int *first_logged) {
    uint8_t combined[CHUNK_BYTES];
    size_t pos = 0;

    if (*carry_len > 0) {
        size_t need = CHUNK_BYTES - *carry_len;
        if (len < need) {
            memcpy(carry + *carry_len, pcm, len);
            *carry_len += len;
            return;
        }
        memcpy(combined, carry, *carry_len);
        memcpy(combined + *carry_len, pcm, need);
        *carry_len = 0;
        pos = need;
        ssize_t rc = sendto(ufd, combined, CHUNK_BYTES, MSG_DONTWAIT,
                            (const struct sockaddr *)dst, dst_len);
        if (rc > 0 && !*first_logged) {
            *first_logged = 1;
            fprintf(stderr, "vqe-bridge: first VQE frame forwarded (%zd bytes)\n", rc);
            fflush(stderr);
        }
    }

    while (pos + CHUNK_BYTES <= len) {
        ssize_t rc = sendto(ufd, pcm + pos, CHUNK_BYTES, MSG_DONTWAIT,
                            (const struct sockaddr *)dst, dst_len);
        if (rc > 0 && !*first_logged) {
            *first_logged = 1;
            fprintf(stderr, "vqe-bridge: first VQE frame forwarded (%zd bytes)\n", rc);
            fflush(stderr);
        }
        pos += CHUNK_BYTES;
    }

    if (pos < len) {
        *carry_len = len - pos;
        memcpy(carry, pcm + pos, *carry_len);
    }
}

int main(int argc, char **argv) {
    const char *sock_path = DEFAULT_MIC_SOCK;
    int port = DEFAULT_YIO_PORT;
    int fallback_port = DEFAULT_AUDIOD_PORT;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--sock") == 0 && i + 1 < argc) {
            sock_path = argv[++i];
        } else if (strcmp(argv[i], "--port") == 0 && i + 1 < argc) {
            port = atoi(argv[++i]);
        } else if (strcmp(argv[i], "--fallback-port") == 0 && i + 1 < argc) {
            fallback_port = atoi(argv[++i]);
        } else {
            fprintf(stderr, "Usage: %s [--sock PATH] [--port PORT] [--fallback-port PORT]\n", argv[0]);
            return 2;
        }
    }

    signal(SIGPIPE, SIG_IGN);
    signal(SIGTERM, on_sig);
    signal(SIGINT, on_sig);

    int ufd = socket(AF_UNIX, SOCK_DGRAM, 0);
    if (ufd < 0) {
        perror("vqe-bridge: AF_UNIX socket");
        return 1;
    }

    struct sockaddr_un dst;
    memset(&dst, 0, sizeof(dst));
    dst.sun_family = AF_UNIX;
    if (strlen(sock_path) >= sizeof(dst.sun_path)) {
        fprintf(stderr, "vqe-bridge: sock path too long: %s\n", sock_path);
        close(ufd);
        return 1;
    }
    strcpy(dst.sun_path, sock_path);
    socklen_t dst_len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + strlen(dst.sun_path) + 1);

    uint8_t *pkt = (uint8_t *)malloc(MAX_PKT_BYTES);
    if (!pkt) {
        close(ufd);
        return 1;
    }

    fprintf(stderr, "vqe-bridge: started (sock=%s port=%d fallback=%d)\n", sock_path, port, fallback_port);
    fflush(stderr);

    int first_logged = 0;
    while (!atomic_load(&g_stop)) {
        int use_yio = 1;
        int afd = connect_local(port);
        if (afd < 0 && fallback_port > 0) {
            use_yio = 0;
            afd = connect_local(fallback_port);
        }
        if (afd < 0) {
            sleep(2);
            continue;
        }

        if (use_yio) {
            /* QuasarMessage { 159: IOChannelRequest { 3: EmptyMessage (request_vqe) } } */
            const uint8_t sub_yio[] = { 0xfa, 0x09, 0x02, 0x1a, 0x00 };
            if (send_quasar_packet(afd, sub_yio, sizeof(sub_yio)) != 0) {
                close(afd);
                sleep(2);
                continue;
            }
            fprintf(stderr, "vqe-bridge: connected to yio_audio 127.0.0.1:%d\n", port);
        } else {
            /* QuasarMessage { 109: "vqe" } */
            const uint8_t sub_aud[] = { 0xea, 0x06, 0x03, 'v', 'q', 'e' };
            if (send_quasar_packet(afd, sub_aud, sizeof(sub_aud)) != 0) {
                close(afd);
                sleep(2);
                continue;
            }
            fprintf(stderr, "vqe-bridge: connected to audiod 127.0.0.1:%d\n", fallback_port);
        }
        fflush(stderr);

        uint8_t carry[CHUNK_BYTES];
        size_t carry_len = 0;

        while (!atomic_load(&g_stop)) {
            uint8_t hdr[4];
            if (read_all(afd, hdr, 4) != 0) break;
            uint32_t plen = (uint32_t)hdr[0] | ((uint32_t)hdr[1] << 8) |
                            ((uint32_t)hdr[2] << 16) | ((uint32_t)hdr[3] << 24);
            if (plen == 0 || plen > MAX_PKT_BYTES) break;
            if (read_all(afd, pkt, plen) != 0) break;

            size_t pos = 0;
            while (pos < plen) {
                uint64_t tag = 0;
                if (pb_read_varint(pkt, plen, &pos, &tag) != 0) break;
                int fn = (int)(tag >> 3), wt = (int)(tag & 7);
                if ((fn == 108 || fn == 158) && wt == 2) {
                    uint64_t slen = 0;
                    if (pb_read_varint(pkt, plen, &pos, &slen) != 0 || pos + slen > plen) break;
                    const uint8_t *pcm = NULL;
                    size_t nbytes = 0;
                    int is_vqe = 0;
                    if (fn == 158) {
                        parse_io_audio_channels_vqe(pkt + pos, (size_t)slen, &pcm, &nbytes, &is_vqe);
                    } else {
                        parse_audio_input(pkt + pos, (size_t)slen, &pcm, &nbytes, &is_vqe);
                    }
                    pos += (size_t)slen;
                    if (is_vqe && pcm && nbytes >= 2) {
                        dgram_send_pcm(ufd, &dst, dst_len, pcm, nbytes, carry, &carry_len, &first_logged);
                    }
                } else {
                    if (pb_skip_field(pkt, plen, &pos, wt) != 0) break;
                }
            }
        }
        close(afd);
        if (!atomic_load(&g_stop)) sleep(1);
    }

    free(pkt);
    close(ufd);
    return 0;
}
