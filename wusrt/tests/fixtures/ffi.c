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
