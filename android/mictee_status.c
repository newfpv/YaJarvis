/* Опрос контрольного сокета mic_tee: шлёт «STATUS» в @jarvis-mic-tee и печатает ответ.
 * Сборка: clang --target=aarch64-linux-android28 -O2 -s -o mictee-status mictee_status.c */
#include <poll.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define CTL "jarvis-mic-tee"
#define SELF "mictee-status"

static socklen_t abs_len(const char *name) {
    return (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + strlen(name));
}

int main(void) {
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) { perror("socket"); return 1; }
    struct sockaddr_un self = {.sun_family = AF_UNIX};
    memcpy(self.sun_path + 1, SELF, strlen(SELF));
    if (bind(fd, (struct sockaddr *)&self, abs_len(SELF))) { perror("bind"); return 1; }
    struct sockaddr_un to = {.sun_family = AF_UNIX};
    memcpy(to.sun_path + 1, CTL, strlen(CTL));
    if (sendto(fd, "STATUS", 6, 0, (struct sockaddr *)&to, abs_len(CTL)) < 0) { perror("sendto"); return 1; }
    struct pollfd p = {.fd = fd, .events = POLLIN};
    if (poll(&p, 1, 2000) <= 0) { puts("TIMEOUT: mic_tee не ответил (эффект не обрабатывает?)"); return 2; }
    char buf[512];
    ssize_t n = recv(fd, buf, sizeof buf - 1, 0);
    if (n < 0) { perror("recv"); return 1; }
    buf[n] = 0;
    fputs(buf, stdout);
    return 0;
}