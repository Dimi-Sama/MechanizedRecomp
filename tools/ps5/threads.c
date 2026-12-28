/* Threads of a title start with very small numbers cut to zero. Rust and the engine count on the usual rules (MXCSR 0x1f80), so each thread that
 * Rust makes begins with them.
 *
 * The console takes stacks from a small budget, which some twenty big ones use up. Stacks from 2 MB on, which are all that Rust asks for, come from
 * malloc instead, and in a title that is the large direct memory. A stack is used again when its thread has really ended, so threads are always made
 * joinable, and those that nobody waits for are joined here later. */
#include <errno.h>
#include <pthread.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <xmmintrin.h>

#define PAGE ((size_t)0x4000)
struct thread {
    struct thread *next;
    pthread_t id;
    char *stack;
    size_t size;
    void *(*run)(void *);
    void *with;
    int left;      /* nobody waits for it */
    int over;      /* its function has returned */
    int free;      /* only the stack is of use */
};
static pthread_mutex_t threads_lock = PTHREAD_MUTEX_INITIALIZER;
static struct thread *threads;

static void *begin(void *p) {
    struct thread *t = p;
    _mm_setcsr(0x1f80);
    void *answer = t->run(t->with);
    __atomic_store_n(&t->over, 1, __ATOMIC_RELEASE);
    return answer;
}
/* With the lock: a stack of this size, used before or new. */
static struct thread *take(size_t size) {
    for (struct thread *t = threads; t; t = t->next) {
        if (!t->free && t->left && __atomic_load_n(&t->over, __ATOMIC_ACQUIRE) && pthread_join(t->id, NULL) == 0) t->free = 1;
        if (t->free && t->size == size) return t;
    }
    struct thread *t = calloc(1, sizeof *t);
    if (!t) return NULL;
    if (posix_memalign((void **)&t->stack, PAGE, size)) {
        free(t);
        return NULL;
    }
    /* Running out of it stops the program and does not write over something else. Without this it works too. */
    mprotect(t->stack, PAGE, PROT_NONE);
    t->size = size;
    t->free = 1;
    t->next = threads;
    threads = t;
    return t;
}
int mech12_pthread_create(pthread_t *thread, const pthread_attr_t *how, void *(*run)(void *), void *with) {
    size_t size = 0;
    if (how) pthread_attr_getstacksize(how, &size);
    size = ((size < ((size_t)2 << 20) ? (size_t)2 << 20 : size) + PAGE - 1) & ~(PAGE - 1);
    pthread_attr_t own;
    int answer = pthread_attr_init(&own);
    if (answer) return answer;
    pthread_mutex_lock(&threads_lock);
    struct thread *t = take(size);
    answer = t ? pthread_attr_setstack(&own, t->stack, size) : EAGAIN;
    if (!answer) {
        t->run = run;
        t->with = with;
        t->left = t->over = 0;
        answer = pthread_create(&t->id, &own, begin, t);
        if (!answer) {
            t->free = 0;
            *thread = t->id;
        }
    }
    pthread_mutex_unlock(&threads_lock);
    pthread_attr_destroy(&own);
    return answer;
}
static struct thread *find(pthread_t id) {
    struct thread *t = threads;
    while (t && (t->free || !pthread_equal(t->id, id))) t = t->next;
    return t;
}
int mech12_pthread_detach(pthread_t id) {
    pthread_mutex_lock(&threads_lock);
    struct thread *t = find(id);
    if (t) t->left = 1;
    pthread_mutex_unlock(&threads_lock);
    return t ? 0 : ESRCH;
}
int mech12_pthread_join(pthread_t id, void **value) {
    /* Found before, because a new thread can get the same number right after. */
    pthread_mutex_lock(&threads_lock);
    struct thread *t = find(id);
    pthread_mutex_unlock(&threads_lock);
    int answer = pthread_join(id, value);
    if (answer || !t) return answer;
    pthread_mutex_lock(&threads_lock);
    t->free = 1;
    pthread_mutex_unlock(&threads_lock);
    return 0;
}
