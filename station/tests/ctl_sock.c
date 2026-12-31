/* Управляющий сокет jarvis-vqe переживает соседний экземпляр и удаление файла (#308). */
#define main jarvis_vqe_main
#include "../jarvis_vqe.c"
#undef main

static int bad;
static void check(const char *what, int ok) {
    if (!ok) { printf("ctl_sock: %s\n", what); bad = 1; }
}

static int exists(const char *path) {
    struct stat sb;
    return stat(path, &sb) == 0 && S_ISSOCK(sb.st_mode);
}

int main(void) {
    char dir[] = "/tmp/ctl_sock.XXXXXX";
    if (!mkdtemp(dir)) return 1;
    char path[64];
    snprintf(path, sizeof(path), "%s/vqe.ctl", dir);

    /* Старый экземпляр выходит после того, как новый открыл свой сокет. */
    sock_id_t old_id = {0}, new_id = {0};
    int old_fd = open_ctl_socket(path);
    sock_remember(path, &old_id);
    int new_fd = open_ctl_socket(path);
    sock_remember(path, &new_id);
    check("оба сокета открылись", old_fd >= 0 && new_fd >= 0);
    sock_close(old_fd, path, &old_id);
    check("сокет нового экземпляра остался", exists(path) && sock_is_ours(path, &new_id));
    check("чужой сокет не открываем заново",
          sock_restore(-1, path, &old_id, open_ctl_socket, "управляющий сокет") == -1);

    /* Файл удалили, а процесс жив. */
    unlink(path);
    int fd = sock_restore(new_fd, path, &new_id, open_ctl_socket, "управляющий сокет");
    check("сокет открыт заново", fd >= 0 && fd != new_fd && exists(path) && sock_is_ours(path, &new_id));
    check("на месте сокет не трогаем", sock_restore(fd, path, &new_id, open_ctl_socket, "управляющий сокет") == fd);

    sock_close(fd, path, &new_id);
    check("при выходе свой сокет удалён", !exists(path));
    rmdir(dir);
    if (!bad) puts("ctl_sock: ok");
    return bad;
}
