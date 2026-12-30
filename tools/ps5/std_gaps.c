/* What Rust's standard library for FreeBSD asks for and the console's libraries do not have. */
#include <stddef.h>
extern int scePthreadRename(void *thread, const char *name);
int mech12_pthread_setname_np(void *thread, const char *name) { return scePthreadRename(thread, name); }
/* Tells of no loaded object, so a backtrace has addresses and no names. */
int dl_iterate_phdr(int (*tell)(void *, size_t, void *), void *data) { (void)tell; (void)data; return 0; }

/* `accept` that also sets flags. The only one that Rust's crate `socket2` asks for is to close it when another program is started, which a title never does. */
#include <errno.h>
#include <sys/socket.h>
#define ONLY_CLOSE_ON_EXEC 0x10000000
int accept4(int s, struct sockaddr *restrict from, socklen_t *restrict length, int flags) {
    if (flags & ~ONLY_CLOSE_ON_EXEC) { errno = EINVAL; return -1; }
    return accept(s, from, length);
}

/* The reason why `getaddrinfo` found nothing. The number is in the message besides. */
const char *mech12_gai_strerror(int number) { (void)number; return "the name was not found"; }

/* Rust's standard library is built for FreeBSD 12 and later, where file numbers have 64 bits. The console has the structures from before that.
 * build_probe.sh lets Rust call these functions, under names of their own, so that C code keeps the console's. */
#include <dirent.h>
#include <errno.h>
#include <stdint.h>
#include <string.h>
#include <sys/stat.h>

struct stat12 {
    uint64_t dev, ino, nlink;
    uint16_t mode;
    int16_t pad0;
    uint32_t uid, gid;
    int32_t pad1;
    uint64_t rdev;
    struct timespec accessed, modified, changed, born;
    int64_t size, blocks;
    int32_t block;
    uint32_t flags;
    uint64_t gen, spare[10];
};
_Static_assert(sizeof(struct stat12) == 224, "as in FreeBSD 12");
struct dirent12 {
    uint64_t number;
    int64_t offset;
    uint16_t length;
    uint8_t type, pad0;
    uint16_t name_length, pad1;
    char name[256];
};
_Static_assert(sizeof(struct dirent12) == 280, "as in FreeBSD 12");

static int widen(int answer, const struct stat *from, struct stat12 *to) {
    if (answer != 0) return answer;
    *to = (struct stat12){
        .dev = from->st_dev, .ino = from->st_ino, .nlink = from->st_nlink, .mode = from->st_mode,
        .uid = from->st_uid, .gid = from->st_gid, .rdev = from->st_rdev,
        .accessed = from->st_atim, .modified = from->st_mtim, .changed = from->st_ctim, .born = from->st_birthtim,
        .size = from->st_size, .blocks = from->st_blocks, .block = from->st_blksize, .flags = from->st_flags, .gen = from->st_gen,
    };
    return 0;
}
int mech12_stat(const char *path, struct stat12 *to) {
    struct stat s;
    return widen(stat(path, &s), &s, to);
}
int mech12_lstat(const char *path, struct stat12 *to) {
    struct stat s;
    return widen(lstat(path, &s), &s, to);
}
int mech12_fstat(int file, struct stat12 *to) {
    struct stat s;
    return widen(fstat(file, &s), &s, to);
}
int mech12_fstatat(int folder, const char *path, struct stat12 *to, int flags) {
    struct stat s;
    return widen(fstatat(folder, path, &s, flags), &s, to);
}
/* The entry is good until the next call on the same thread. Rust copies it before that.
 * In a title the platform layer reads folders, and gives neither the number nor the length of the name. Rust passes over entries without a number. */
struct dirent12 *mech12_readdir(DIR *folder) {
    static _Thread_local struct dirent12 to;
    const struct dirent *from = readdir(folder);
    if (!from) return NULL;
    memset(&to, 0, sizeof to);
    to.number = from->d_fileno ? from->d_fileno : 1;
    to.length = sizeof to;
    to.type = from->d_type;
    to.name_length = (uint16_t)strnlen(from->d_name, sizeof to.name - 1);
    memcpy(to.name, from->d_name, to.name_length);
    return &to;
}
