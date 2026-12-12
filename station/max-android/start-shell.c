#include <grp.h>
#include <unistd.h>

int main(void) {
    const gid_t groups[] = {3003}; /* Android AID_INET */
    if (setgroups(1, groups) || setgid(2000) || setuid(2000)) return 1;
    execl("/system/bin/sh", "sh", "/data/local/yajarvis-max/bin/core.sh", (char *)0);
    return 1;
}
