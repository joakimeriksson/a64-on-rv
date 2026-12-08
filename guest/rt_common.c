#include "rt.h"

usize rt_strlen(const char *s) {
    usize n = 0;
    while (s[n]) n++;
    return n;
}

int rt_strcmp(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return (int)(u8)*a - (int)(u8)*b;
}

void print(const char *s) { rt_write(1, s, rt_strlen(s)); }

void print_u64(u64 v) {
    char buf[24];
    int i = 23;
    buf[i] = 0;
    do { buf[--i] = (char)('0' + v % 10); v /= 10; } while (v);
    print(buf + i);
}

void print_i64(i64 v) {
    if (v < 0) { print("-"); print_u64((u64)0 - (u64)v); }
    else print_u64((u64)v);
}

void print_hex(u64 v) {
    char buf[19];
    buf[0] = '0'; buf[1] = 'x';
    for (int i = 0; i < 16; i++) buf[2 + i] = "0123456789abcdef"[(v >> (60 - 4 * i)) & 15];
    buf[18] = 0;
    print(buf);
}

void put_u(const char *name, u64 v) { print(name); print(" "); print_u64(v); print("\n"); }
void put_i(const char *name, i64 v) { print(name); print(" "); print_i64(v); print("\n"); }
void put_x(const char *name, u64 v) { print(name); print(" "); print_hex(v); print("\n"); }
