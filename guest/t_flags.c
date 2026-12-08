/* Flags, conditional execution, branches, loops and calls. */
#include "rt.h"

static const i64 vals64[] = {
    0, 1, -1, 2, -2, 0x7fffffffffffffffLL, (i64)0x8000000000000000ULL, 0x7fffffff, (i64)0xffffffff80000000LL,
    0x80000000LL, 0xffffffffLL, 12345, -12345, 0x100000000LL, 255, 256, -256, 0x5555555555555555LL,
};
#define NV (sizeof(vals64) / sizeof(vals64[0]))

__attribute__((noinline)) static u32 cmp_bits_i64(i64 a, i64 b) {
    return (a < b) | (a <= b) << 1 | (a > b) << 2 | (a >= b) << 3 | (a == b) << 4 | (a != b) << 5;
}
__attribute__((noinline)) static u32 cmp_bits_u64(u64 a, u64 b) {
    return (a < b) | (a <= b) << 1 | (a > b) << 2 | (a >= b) << 3 | (a == b) << 4 | (a != b) << 5;
}
__attribute__((noinline)) static u32 cmp_bits_i32(i32 a, i32 b) {
    return (a < b) | (a <= b) << 1 | (a > b) << 2 | (a >= b) << 3 | (a == b) << 4 | (a != b) << 5;
}
__attribute__((noinline)) static u32 cmp_bits_u32(u32 a, u32 b) {
    return (a < b) | (a <= b) << 1 | (a > b) << 2 | (a >= b) << 3 | (a == b) << 4 | (a != b) << 5;
}
__attribute__((noinline)) static u32 cmp_bits_i16(i16 a, i16 b) {
    return (a < b) | (a <= b) << 1 | (a > b) << 2 | (a >= b) << 3 | (a == b) << 4 | (a != b) << 5;
}
__attribute__((noinline)) static u32 cmp_bits_u8(u8 a, u8 b) {
    return (a < b) | (a <= b) << 1 | (a > b) << 2 | (a >= b) << 3 | (a == b) << 4 | (a != b) << 5;
}

/* branchy version: the compiler emits b.cond chains */
__attribute__((noinline)) static int classify(i64 a, i64 b) {
    if (a < b) {
        if ((u64)a < (u64)b) return 1;
        return 2;
    } else if (a == b) {
        return 3;
    } else if ((u64)a > (u64)b) {
        return 4;
    }
    return 5;
}

__attribute__((noinline)) static u64 fib(u32 n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }

__attribute__((noinline)) static u64 ack(u64 m, u64 n) {
    if (m == 0) return n + 1;
    if (n == 0) return ack(m - 1, 1);
    return ack(m - 1, ack(m, n - 1));
}

static int is_odd(u32 n);
__attribute__((noinline)) static int is_even(u32 n) { return n == 0 ? 1 : is_odd(n - 1); }
__attribute__((noinline)) static int is_odd(u32 n) { return n == 0 ? 0 : is_even(n - 1); }

/* dense switch: a jump table and an indirect branch */
__attribute__((noinline)) static i64 sw(u32 k, i64 x) {
    switch (k) {
    case 0: return x + 1;
    case 1: return x * 3;
    case 2: return x - 7;
    case 3: return x ^ 0x55;
    case 4: return x << 3;
    case 5: return x >> 2;
    case 6: return -x;
    case 7: return x & 0xf0f0;
    case 8: return x | 0x101;
    case 9: return x * x;
    case 10: return x / 3;
    case 11: return x % 7;
    default: return 1234;
    }
}

typedef i64 (*op_fn)(i64, i64);
__attribute__((noinline)) static i64 op_add(i64 a, i64 b) { return a + b; }
__attribute__((noinline)) static i64 op_sub(i64 a, i64 b) { return a - b; }
__attribute__((noinline)) static i64 op_max(i64 a, i64 b) { return a > b ? a : b; }
__attribute__((noinline)) static i64 op_min(i64 a, i64 b) { return a < b ? a : b; }
__attribute__((noinline)) static i64 op_abs_diff(i64 a, i64 b) { return a > b ? a - b : b - a; }
static op_fn ops[] = { op_add, op_sub, op_max, op_min, op_abs_diff };

/* && chains compile to CCMP */
__attribute__((noinline)) static int range_check(i64 a, i64 b, u64 c) {
    return (a > 5 && b < 7) + 2 * (a == b || c > 100) + 4 * (a != 0 && b != 0 && (u64)a < c);
}

typedef unsigned __int128 u128;
typedef __int128 i128;

int test_main(int argc, char **argv, char **envp) {
    (void)argc; (void)argv; (void)envp;
    u64 h = 0;
    for (u32 i = 0; i < NV; i++)
        for (u32 j = 0; j < NV; j++) {
            i64 a = OPAQUE(vals64[i]), b = OPAQUE(vals64[j]);
            h = h * 31 + cmp_bits_i64(a, b);
            h = h * 31 + cmp_bits_u64((u64)a, (u64)b);
            h = h * 31 + cmp_bits_i32((i32)a, (i32)b);
            h = h * 31 + cmp_bits_u32((u32)a, (u32)b);
            h = h * 31 + cmp_bits_i16((i16)a, (i16)b);
            h = h * 31 + cmp_bits_u8((u8)a, (u8)b);
            h = h * 7 + (u64)classify(a, b);
            h = h * 5 + (u64)range_check(a, b, (u64)vals64[(i + j) % NV]);
        }
    put_x("compare-hash", h);

    put_u("fib(27)", fib(OPAQUE(27)));
    put_u("ack(2,9)", ack(2, OPAQUE(9)));
    put_u("even(1001)", (u64)is_even(OPAQUE(1001)));

    i64 s = 0;
    for (u32 k = 0; k < 14; k++) s = s * 3 + sw(OPAQUE(k), OPAQUE((i64)k * 1000 - 5000));
    put_i("switch", s);

    i64 acc = 17;
    for (u32 k = 0; k < 50; k++) acc = ops[k % 5](acc, OPAQUE((i64)k * 7 - 100));
    put_i("fnptr", acc);

    /* overflow builtins: ADDS/SUBS + CSET VS/CS/CC, SMULH/UMULH */
    u64 ov = 0;
    for (u32 i = 0; i < NV; i++)
        for (u32 j = 0; j < NV; j++) {
            i64 a = OPAQUE(vals64[i]), b = OPAQUE(vals64[j]), r;
            u64 ur;
            i32 r32;
            u32 ur32;
            ov = ov * 3 + (u64)__builtin_add_overflow(a, b, &r);
            ov = ov * 3 + (u64)__builtin_sub_overflow(a, b, &r);
            ov = ov * 3 + (u64)__builtin_mul_overflow(a, b, &r);
            ov = ov * 3 + (u64)__builtin_add_overflow((u64)a, (u64)b, &ur);
            ov = ov * 3 + (u64)__builtin_sub_overflow((u64)a, (u64)b, &ur);
            ov = ov * 3 + (u64)__builtin_mul_overflow((u64)a, (u64)b, &ur);
            ov = ov * 3 + (u64)__builtin_add_overflow((i32)a, (i32)b, &r32);
            ov = ov * 3 + (u64)__builtin_sub_overflow((i32)a, (i32)b, &r32);
            ov = ov * 3 + (u64)__builtin_add_overflow((u32)a, (u32)b, &ur32);
            ov = ov * 3 + (u64)__builtin_sub_overflow((u32)a, (u32)b, &ur32);
        }
    put_x("overflow-hash", ov);

    /* 128-bit arithmetic: ADDS/ADC, SUBS/SBC, MUL/UMULH */
    u128 x = ((u128)OPAQUE(0x0123456789abcdefULL) << 64) | OPAQUE(0xfedcba9876543210ULL);
    u128 y = ((u128)OPAQUE(0xffffffffffffffffULL) << 64) | OPAQUE(0x8000000000000001ULL);
    u128 z = x + y, w = x - y, m = x * y;
    put_x("u128-add-hi", (u64)(z >> 64));
    put_x("u128-add-lo", (u64)z);
    put_x("u128-sub-hi", (u64)(w >> 64));
    put_x("u128-sub-lo", (u64)w);
    put_x("u128-mul-hi", (u64)(m >> 64));
    put_x("u128-mul-lo", (u64)m);
    i128 sx = (i128)OPAQUE((i64)-123456789123LL) * (i128)OPAQUE((i64)987654321987LL);
    put_x("i128-mul-hi", (u64)((u128)sx >> 64));
    put_x("i128-mul-lo", (u64)sx);
    u128 cmp_a = x, cmp_b = y; /* (OPAQUE cannot hold 128-bit values) */
    put_u("u128-lt", cmp_a < cmp_b);
    put_u("i128-lt", (i128)cmp_a < (i128)cmp_b);

    /* explicit flag instructions through inline asm: CCMP/CCMN with immediates, CSINC etc. */
    u64 fl = 0;
    for (u32 i = 0; i < NV; i++)
        for (u32 j = 0; j < NV; j++) {
            u64 a = (u64)OPAQUE(vals64[i]), b = (u64)OPAQUE(vals64[j]), r1, r2, r3, nz;
            __asm__("cmp %[a], %[b]\n"
                    "ccmp %[a], #3, #0b1010, ne\n"
                    "cset %[r1], gt\n"
                    "ccmn %w[b], #5, #0b0101, lt\n"
                    "csinc %[r2], %[a], %[b], vs\n"
                    "adds %[r3], %[a], %[b]\n"
                    "adcs %[r3], %[r3], %[a]\n"
                    "sbcs %w[r3], %w[r3], %w[b]\n"
                    "mrs %[nz], nzcv\n"
                    : [r1] "=&r"(r1), [r2] "=&r"(r2), [r3] "=&r"(r3), [nz] "=&r"(nz)
                    : [a] "r"(a), [b] "r"(b)
                    : "cc");
            fl = fl * 31 + r1;
            fl = fl * 31 + r2;
            fl = fl * 31 + r3;
            fl = fl * 31 + (nz >> 28);
        }
    put_x("asm-flags-hash", fl);

    /* msr nzcv round trip */
    u64 back = 0;
    for (u64 f = 0; f < 16; f++) {
        u64 out;
        __asm__ volatile("msr nzcv, %1\nmrs %0, nzcv" : "=r"(out) : "r"(f << 28) : "cc");
        back = back * 17 + (out >> 28);
    }
    put_u("nzcv-roundtrip", back);

    /* a long loop (timing) */
    u64 sum = 0;
    for (u64 i = 0; i < OPAQUE(20000000ULL); i++) sum += i ^ (sum >> 3);
    put_x("loop", sum);

    return (int)(h & 0x3f);
}
