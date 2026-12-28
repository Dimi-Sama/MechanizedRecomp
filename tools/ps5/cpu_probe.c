/* Use from the first native test title, before starting Rust or the renderer.
   The names match the requirements in crates/mech-runtime/src/processor.rs. */
#include <cpuid.h>
#include <stddef.h>

struct feature {
    const char *name;
    unsigned available;
};

/* Returns the total number missing. Writes up to capacity pointers to static strings. */
size_t mech_ps5_missing_cpu_features(const char **missing, size_t capacity)
{
    unsigned eax, ebx, ecx, edx;
    unsigned features1 = 0, features7 = 0, extended = 0;
    if (__get_cpuid(1, &eax, &ebx, &ecx, &edx))
        features1 = ecx;
    if (__get_cpuid_count(7, 0, &eax, &ebx, &ecx, &edx))
        features7 = ebx;
    if (__get_cpuid(0x80000001u, &eax, &ebx, &ecx, &edx))
        extended = ecx;

    unsigned avx_usable = 0;
    if ((features1 & (bit_OSXSAVE | bit_AVX)) == (bit_OSXSAVE | bit_AVX)) {
        /* XGETBV is available with OSXSAVE set. XCR0 bits 1 and 2 enable XMM and YMM state. */
        __asm__ volatile ("xgetbv" : "=a"(eax), "=d"(edx) : "c"(0));
        avx_usable = (eax & 6) == 6;
    }
    const struct feature required[] = {
        {"sse3", features1 & bit_SSE3},
        {"ssse3", features1 & bit_SSSE3},
        {"sse4.1", features1 & bit_SSE41},
        {"sse4.2", features1 & bit_SSE42},
        {"popcnt", features1 & bit_POPCNT},
        {"avx", avx_usable},
        {"avx2", avx_usable && (features7 & bit_AVX2)},
        {"fma", avx_usable && (features1 & bit_FMA)},
        {"bmi1", features7 & bit_BMI},
        {"bmi2", features7 & bit_BMI2},
        {"lzcnt", extended & bit_LZCNT},
    };
    size_t count = 0;
    for (size_t i = 0; i < sizeof(required) / sizeof(required[0]); ++i) {
        if (!required[i].available) {
            if (count < capacity)
                missing[count] = required[i].name;
            ++count;
        }
    }
    return count;
}
