/* A title's messages go nowhere, and it may not lead them into a file with dup2 (EPERM, seen on 2026-12-28). So what Rust writes to the first
 * descriptors goes to the file here, and C's stream is opened anew for the driver.
 *
 * A thread of its own writes the file. Each write takes the console milliseconds, and C and Rust make one of every piece of a line: the
 * driver's line of numbers, every 10 s, held a picture up for 90 ms. When the title leaves, the system ends it a little later, which is
 * enough for the last lines. */
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

static int file = -1;
/* What is not in the file yet. */
static pthread_mutex_t text_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t more = PTHREAD_COND_INITIALIZER;
static char text[1 << 16];
static size_t length;
/* Held while something goes to the file, so that all of it stays in order. Taken before the other one. */
static pthread_mutex_t file_lock = PTHREAD_MUTEX_INITIALIZER;
static char going[sizeof text];
static char stream[1 << 14];

static void put_away(void) {
    pthread_mutex_lock(&file_lock);
    pthread_mutex_lock(&text_lock);
    size_t size = length;
    memcpy(going, text, size);
    length = 0;
    pthread_mutex_unlock(&text_lock);
    for (size_t at = 0; at < size;) {
        ssize_t n = write(file, going + at, size - at);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) break;
        at += (size_t)n;
    }
    pthread_mutex_unlock(&file_lock);
}
static void *keep_writing(void *unused) {
    (void)unused;
    for (;;) {
        pthread_mutex_lock(&text_lock);
        if (!length) {
            /* The driver's stream does not say when it has something. */
            struct timespec until;
            clock_gettime(CLOCK_REALTIME, &until);
            until.tv_sec += 1;
            pthread_cond_timedwait(&more, &text_lock, &until);
        }
        pthread_mutex_unlock(&text_lock);
        put_away();
        fflush(stderr);
    }
    return NULL;
}
/* Gives 0 if messages go to a new file at `path` from now on. */
int mech_ps5_log(const char *path) {
    int to = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND, 0666);
    if (to < 0) return -1;
    if (freopen(path, "a", stderr)) setvbuf(stderr, stream, _IOFBF, sizeof stream);
    __atomic_store_n(&file, to, __ATOMIC_RELEASE);
    pthread_t writer;
    if (pthread_create(&writer, NULL, keep_writing, NULL) != 0) {
        /* As before: slow, but nothing is lost. */
        __atomic_store_n(&file, -1, __ATOMIC_RELEASE);
        errno = EAGAIN;
        return -1;
    }
    pthread_detach(writer);
    return 0;
}
static int ours(int to) { return (to == 1 || to == 2) && __atomic_load_n(&file, __ATOMIC_ACQUIRE) >= 0; }
static void add(const char *from, size_t size) {
    while (size) {
        pthread_mutex_lock(&text_lock);
        size_t room = sizeof text - length, n = size < room ? size : room;
        memcpy(text + length, from, n);
        length += n;
        pthread_cond_signal(&more);
        pthread_mutex_unlock(&text_lock);
        from += n;
        size -= n;
        if (size) put_away();
    }
}
ssize_t mech12_write(int to, const void *from, size_t size) {
    if (!ours(to)) return write(to, from, size);
    add(from, size);
    return (ssize_t)size;
}
ssize_t mech12_writev(int to, const struct iovec *parts, int count) {
    if (!ours(to)) return writev(to, parts, count);
    ssize_t all = 0;
    for (int n = 0; n < count; n++) {
        add(parts[n].iov_base, parts[n].iov_len);
        all += (ssize_t)parts[n].iov_len;
    }
    return all;
}
