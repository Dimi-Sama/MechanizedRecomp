/* Tries threads.c on Linux: cc -std=gnu11 -Wall -Wextra -pthread threads.c threads_test.c && ./a.out */
#include <assert.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

int mech12_pthread_create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
int mech12_pthread_join(pthread_t, void **);
int mech12_pthread_detach(pthread_t);

static int runs;
static void *work(void *n) {
    char much[1 << 20];
    memset(much, (int)(intptr_t)n, sizeof much);
    __atomic_add_fetch(&runs, much[777] == (char)(intptr_t)n, __ATOMIC_RELAXED);
    return n;
}
/* Makes threads and waits for every other one. */
static void *many(void *with) {
    for (intptr_t i = 0; i < 200; i++) {
        pthread_attr_t how;
        pthread_attr_init(&how);
        pthread_attr_setstacksize(&how, (size_t)(2 + i % 3) << 20);
        pthread_t t;
        assert(mech12_pthread_create(&t, &how, work, (void *)i) == 0);
        if (i % 2) assert(mech12_pthread_detach(t) == 0);
        else {
            void *answer;
            assert(mech12_pthread_join(t, &answer) == 0 && answer == (void *)i);
        }
    }
    return with;
}
int main(void) {
    pthread_t t[6];
    for (int i = 0; i < 6; i++) assert(pthread_create(&t[i], NULL, many, NULL) == 0);
    for (int i = 0; i < 6; i++) pthread_join(t[i], NULL);
    while (__atomic_load_n(&runs, __ATOMIC_RELAXED) < 1200) sched_yield();
    puts("1200 threads, good");
}
