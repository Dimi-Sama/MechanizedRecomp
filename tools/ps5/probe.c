/* Says what the CPU lacks, whether Rust's standard library works, and then parts of the engine. No game file is used. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern size_t mech_ps5_missing_cpu_features(const char **missing, size_t capacity);
extern uint32_t mech_ps5_rust_probe(const char *path);
extern uint32_t mech_ps5_engine_probe(const char *path, void (*say)(const char *));

typedef struct {
    char unused[45];
    char message[3075];
} notification;
extern int sceKernelSendNotificationRequest(int, notification *, size_t, int);

static void say(const char *text) {
    printf("%s\n", text);
    fflush(stdout);
}

int main(void) {
    const char *missing[11];
    size_t count = mech_ps5_missing_cpu_features(missing, 11);
    for (size_t i = 0; i < count && i < 11; i++) printf("MechanizedRecomp: the CPU lacks %s\n", missing[i]);
    uint32_t step = mech_ps5_rust_probe("/data/mech-probe.txt");
    printf("Rust: step %u\n", (unsigned)step);
    fflush(stdout);
    uint32_t failed = mech_ps5_engine_probe("/data/mech-probe.txt", say);
    static notification n;
    snprintf(n.message, sizeof n.message, "MechanizedRecomp probe\nCPU features missing: %zu\nRust: %s (step %u)\nEngine: %u steps failed",
             count, step ? "failed" : "good", (unsigned)step, (unsigned)failed);
    puts(n.message);
    fflush(stdout);
    sceKernelSendNotificationRequest(0, &n, sizeof n, 0);
    return 0;
}
