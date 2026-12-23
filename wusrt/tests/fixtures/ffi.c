#include <stdint.h>
#include <stdbool.h>

int64_t sum64(int64_t a, int64_t b) { return a+b; }
uint64_t echo64(uint64_t v) { return v; }
double mixed(float x, double y, int8_t a, uint16_t b) { return x*y+a+b; }
bool invert(bool b) { return !b; }
void write_byte(uint8_t *out, uint8_t v) { *out = v; }
uint8_t read_byte(const uint8_t *p) { return *p; }
bool same(void *a, void *b) { return a == b; }
const char *echo(const char *s) { return s; }
const char *name_ptr(void) { return "WusRT"; }

#include <stdarg.h>
double variadic_sum(int base, ...) {
    va_list ap;
    va_start(ap, base);
    int a = va_arg(ap, int);
    double b = va_arg(ap, double);
    int c = va_arg(ap, int);
    va_end(ap);
    return base + a + b + c;
}

int call_int(int (*fn)(int), int value) { return fn(value); }
void call_log(void (*fn)(uint8_t, const char *, uint32_t)) { fn(3, "hi", 2); }

uint8_t *region(void) {
    static uint8_t bytes[16];
    return bytes;
}
