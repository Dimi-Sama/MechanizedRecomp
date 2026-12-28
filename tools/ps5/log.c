/* A title's messages go nowhere, and it may not lead them into a file with dup2 (EPERM, seen on 2026-12-28). So what Rust writes to the first
 * descriptors is written to the file here, and C's stream is opened anew for the driver. */
#include <fcntl.h>
#include <stdio.h>
#include <sys/uio.h>
#include <unistd.h>

static int file = -1;

/* Gives 0 if messages go to a new file at `path` from now on. */
int mech_ps5_log(const char *path) {
    int to = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND, 0666);
    if (to < 0) return -1;
    __atomic_store_n(&file, to, __ATOMIC_RELEASE);
    if (freopen(path, "a", stderr)) setvbuf(stderr, NULL, _IONBF, 0);
    return 0;
}
static int place(int to) {
    int own = __atomic_load_n(&file, __ATOMIC_ACQUIRE);
    return (to == 1 || to == 2) && own >= 0 ? own : to;
}
ssize_t mech12_write(int to, const void *from, size_t size) { return write(place(to), from, size); }
ssize_t mech12_writev(int to, const struct iovec *parts, int count) { return writev(place(to), parts, count); }
