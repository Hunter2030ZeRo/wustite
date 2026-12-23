// Isolate representation changes in bounded recurrences. This intentionally
// excludes the VM, guards, polls, tags and deoptimization.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

__attribute__((noinline)) int32_t imul_fp(uint32_t n) {
    double s = 0;
    for (uint32_t i = 0; i < n; i++)
        s = (int32_t)((uint32_t)(int64_t)(s + i) * 31u);
    return (int32_t)s;
}

__attribute__((noinline)) int32_t imul_word(uint32_t n) {
    uint32_t s = 0;
    for (uint32_t i = 0; i < n; i++)
        s = (s + i) * 31u;
    return (int32_t)s;
}

__attribute__((noinline)) int32_t bits_fp(uint32_t n) {
    double s = 0;
    for (uint32_t i = 0; i < n; i++)
        s = (uint32_t)(int64_t)(s + i) & 65535u;
    return (int32_t)s;
}

__attribute__((noinline)) int32_t bits_word(uint32_t n) {
    uint32_t s = 0;
    for (uint32_t i = 0; i < n; i++)
        s = (s + i) & 65535u;
    return (int32_t)s;
}

int main(int argc, char **argv) {
    if (argc != 3) return 1;
    unsigned n = strtoul(argv[2], NULL, 10);
    switch (argv[1][0]) {
        case '0': printf("%d\n", bits_fp(n)); break;
        case '1': printf("%d\n", bits_word(n)); break;
        case '2': printf("%d\n", imul_fp(n)); break;
        case '3': printf("%d\n", imul_word(n)); break;
        default: return 1;
    }
}
