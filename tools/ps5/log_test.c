/* Checks log.c on Linux: cc -std=gnu11 -Wall -Wextra -pthread log.c log_test.c -o /tmp/log_test && /tmp/log_test /tmp/log_test.txt */
#undef NDEBUG
#include <assert.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/uio.h>
#include <unistd.h>

int mech_ps5_log(const char *path);
ssize_t mech12_write(int to, const void *from, size_t size);
ssize_t mech12_writev(int to, const struct iovec *parts, int count);

enum { THREADS = 4, LINES = 20000 };
static void *talk(void *number) {
    for (int n = 0; n < LINES; n++) {
        char line[64];
        int size = snprintf(line, sizeof line, "%d %d\n", (int)(size_t)number, n);
        assert(mech12_write(n % 2 + 1, line, (size_t)size) == size);
    }
    return NULL;
}
int main(int count, char **args) {
    assert(count == 2 && mech_ps5_log(args[1]) == 0);
    pthread_t threads[THREADS];
    for (size_t n = 0; n < THREADS; n++) pthread_create(&threads[n], NULL, talk, (void *)n);
    fprintf(stderr, "driver %d\n", 7);
    for (int n = 0; n < THREADS; n++) pthread_join(threads[n], NULL);
    static char big[200000];
    memset(big, 'x', sizeof big);
    big[sizeof big - 1] = '\n';
    struct iovec parts[2] = {{big, 100}, {big + 100, sizeof big - 100}};
    assert(mech12_writev(1, parts, 2) == (ssize_t)sizeof big);
    sleep(2);
    FILE *f = fopen(args[1], "r");
    int next[THREADS] = {0}, driver = 0, long_ones = 0;
    static char line[sizeof big + 1];
    while (fgets(line, sizeof line, f)) {
        int who, n;
        if (sscanf(line, "%d %d", &who, &n) == 2) assert(next[who]++ == n);
        else if (!strcmp(line, "driver 7\n")) driver++;
        else long_ones += strlen(line) == sizeof big;
    }
    for (int n = 0; n < THREADS; n++) assert(next[n] == LINES);
    assert(driver == 1 && long_ones == 1);
    puts("ok");
}
