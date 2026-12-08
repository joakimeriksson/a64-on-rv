/* Multiply, divide, shifts, bitfield and bit-manipulation instructions; a CRC-32 and a
 * SHA-256 as larger integer workloads. */
#include "rt.h"

static const u64 vals[] = {
    0, 1, 2, 3, 7, 10, 255, 256, 0x7fffffff, 0x80000000, 0xffffffff, 0x100000000ULL, 0x123456789abcdefULL,
    0x7fffffffffffffffULL, 0x8000000000000000ULL, 0xffffffffffffffffULL, 0xfffffffffffffffeULL, 0xdeadbeefcafebabeULL,
    (u64)-7, (u64)-1000, 12345678901ULL,
};
#define NV (sizeof(vals) / sizeof(vals[0]))

/* Division with the A64 semantics made explicit (C leaves /0 and INT_MIN/-1 undefined). */
__attribute__((noinline)) static u64 a64_divs(u64 a, u64 b) {
    u64 r1, r2, r3, r4;
    __asm__("udiv %0, %4, %5\n"
            "sdiv %1, %4, %5\n"
            "udiv %w2, %w4, %w5\n"
            "sdiv %w3, %w4, %w5\n"
            : "=&r"(r1), "=&r"(r2), "=&r"(r3), "=&r"(r4)
            : "r"(a), "r"(b));
    return r1 * 3 + r2 * 5 + r3 * 7 + r4 * 11;
}

__attribute__((noinline)) static u64 a64_bits(u64 a, u64 b) {
    u64 r[12];
    __asm__("rbit %0, %12\n"
            "rbit %w1, %w12\n"
            "clz %2, %12\n"
            "cls %3, %12\n"
            "cls %w4, %w12\n"
            "rev16 %5, %12\n"
            "rev32 %6, %12\n"
            "rev %w7, %w12\n"
            "extr %8, %12, %13, #13\n"
            "extr %w9, %w12, %w13, #29\n"
            "ror %10, %12, %13\n"
            "smulh %11, %12, %13\n"
            : "=&r"(r[0]), "=&r"(r[1]), "=&r"(r[2]), "=&r"(r[3]), "=&r"(r[4]), "=&r"(r[5]), "=&r"(r[6]),
              "=&r"(r[7]), "=&r"(r[8]), "=&r"(r[9]), "=&r"(r[10]), "=&r"(r[11])
            : "r"(a), "r"(b));
    u64 h = 0;
    for (int k = 0; k < 12; k++) h = h * 1000003 + r[k];
    return h;
}

__attribute__((noinline)) static u64 a64_bitfield(u64 a, u64 b) {
    u64 r[10];
    r[0] = b; r[1] = b; r[6] = b;
    __asm__("bfi %0, %10, #5, #17\n"
            "bfxil %1, %10, #40, #20\n"
            "sbfx %2, %10, #3, #33\n"
            "ubfx %w3, %w10, #7, #9\n"
            "sbfiz %w4, %w10, #20, #11\n"
            "ubfiz %5, %10, #50, #14\n"
            "bfi %w6, %w10, #28, #4\n"
            "sxtb %w7, %w10\n"
            "sxth %8, %w10\n"
            "sxtw %9, %w10\n"
            : "+r"(r[0]), "+r"(r[1]), "=&r"(r[2]), "=&r"(r[3]), "=&r"(r[4]), "=&r"(r[5]), "+r"(r[6]), "=&r"(r[7]),
              "=&r"(r[8]), "=&r"(r[9])
            : "r"(a));
    u64 h = 0;
    for (int k = 0; k < 10; k++) h = h * 1000003 + r[k];
    return h;
}

struct bits {
    u32 a : 3, b : 7, c : 12, d : 10;
    i32 e : 5, f : 13, g : 14;
};

static u32 crc32(const u8 *p, usize n) {
    u32 c = 0xffffffff;
    while (n--) {
        c ^= *p++;
        for (int k = 0; k < 8; k++) c = (c >> 1) ^ (0xedb88320 & (0 - (c & 1)));
    }
    return ~c;
}

/* SHA-256 */
static const u32 K[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01,
    0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
    0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
    0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08,
    0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};
#define ROR(x, n) (((x) >> (n)) | ((x) << (32 - (n))))

static void sha256_block(u32 *h, const u8 *p) {
    u32 w[64];
    for (int i = 0; i < 16; i++) w[i] = (u32)p[4 * i] << 24 | (u32)p[4 * i + 1] << 16 | (u32)p[4 * i + 2] << 8 | p[4 * i + 3];
    for (int i = 16; i < 64; i++) {
        u32 s0 = ROR(w[i - 15], 7) ^ ROR(w[i - 15], 18) ^ (w[i - 15] >> 3);
        u32 s1 = ROR(w[i - 2], 17) ^ ROR(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    u32 a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
    for (int i = 0; i < 64; i++) {
        u32 t1 = hh + (ROR(e, 6) ^ ROR(e, 11) ^ ROR(e, 25)) + ((e & f) ^ (~e & g)) + K[i] + w[i];
        u32 t2 = (ROR(a, 2) ^ ROR(a, 13) ^ ROR(a, 22)) + ((a & b) ^ (a & c) ^ (b & c));
        hh = g; g = f; f = e; e = d + t1; d = c; c = b; b = a; a = t1 + t2;
    }
    h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e; h[5] += f; h[6] += g; h[7] += hh;
}

static void sha256(const u8 *msg, usize n, u32 out[8]) {
    u32 h[8] = { 0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19 };
    usize i = 0;
    for (; i + 64 <= n; i += 64) sha256_block(h, msg + i);
    u8 last[128];
    usize r = n - i;
    for (usize k = 0; k < 128; k++) last[k] = 0;
    for (usize k = 0; k < r; k++) last[k] = msg[i + k];
    last[r] = 0x80;
    usize blocks = r + 9 > 64 ? 2 : 1;
    u64 bits = (u64)n * 8;
    for (int k = 0; k < 8; k++) last[blocks * 64 - 1 - k] = (u8)(bits >> (8 * k));
    for (usize b = 0; b < blocks; b++) sha256_block(h, last + 64 * b);
    for (int k = 0; k < 8; k++) out[k] = h[k];
}

int test_main(int argc, char **argv, char **envp) {
    (void)argc; (void)argv; (void)envp;
    u64 hm = 0, hd = 0, hb = 0, hf = 0, hs = 0;
    for (u32 i = 0; i < NV; i++)
        for (u32 j = 0; j < NV; j++) {
            u64 a = OPAQUE(vals[i]), b = OPAQUE(vals[j]);
            hm = hm * 31 + a * b;
            hm = hm * 31 + (u64)((u32)a * (u32)b);
            hm = hm * 31 + (u64)((i64)(i32)a * (i64)(i32)b);       /* SMULL */
            hm = hm * 31 + (u64)(u32)a * (u64)(u32)b;               /* UMULL */
            hm = hm * 31 + (u64)(((unsigned __int128)a * b) >> 64); /* UMULH */
            hm = hm * 31 + (u64)(((__int128)(i64)a * (i64)b) >> 64);/* SMULH */
            hm = hm * 31 + (a * b + (u64)i);                        /* MADD */
            hm = hm * 31 + ((u64)i - a * b);                        /* MSUB */
            hd = hd * 31 + a64_divs(a, b);
            if (b) {
                hd = hd * 31 + a / b + a % b;
                if ((u32)b) hd = hd * 31 + (u32)a / (u32)b + (u32)a % (u32)b;
                if (!((i64)a == (i64)0x8000000000000000ULL && (i64)b == -1)) hd = hd * 31 + (u64)((i64)a / (i64)b) + (u64)((i64)a % (i64)b);
            }
            hb = hb * 31 + a64_bits(a, b);
            hf = hf * 31 + a64_bitfield(a, b);
            u32 sh = (u32)b;
            hs = hs * 31 + (a << (sh & 63)) + (a >> (sh & 63)) + (u64)((i64)a >> (sh & 63));
            hs = hs * 31 + (u64)((u32)a << (sh & 31)) + ((u32)a >> (sh & 31)) + (u64)(u32)((i32)a >> (sh & 31));
            hs = hs * 31 + (u64)__builtin_clzll(a | 1) + (u64)__builtin_ctzll(a | 0x8000000000000000ULL);
            hs = hs * 31 + (u64)__builtin_clz((u32)a | 1) + (u64)__builtin_ctz((u32)a | 0x80000000u);
            hs = hs * 31 + __builtin_bswap64(a) + __builtin_bswap32((u32)a) + __builtin_bswap16((u16)a);
            hs = hs * 31 + (u64)__builtin_clrsbll((i64)a) + (u64)__builtin_popcountll(a);
            hs = hs * 31 + ((a >> 13) | (b << 51)) + (u64)(i64)(i8)a + (u64)(i64)(i16)a + (u64)(i64)(i32)a;
        }
    put_x("mul", hm);
    put_x("div", hd);
    put_x("bits", hb);
    put_x("bitfield", hf);
    put_x("shift", hs);

    struct bits bf = { 0 };
    u64 hbf = 0;
    for (u32 k = 0; k < 300; k++) {
        bf.a = k; bf.b += k * 3; bf.c ^= k * 77; bf.d = bf.d * 5 + k;
        bf.e = (i32)k - 150; bf.f -= (i32)k * 9; bf.g += (i32)bf.e * 33;
        hbf = hbf * 31 + bf.a + bf.b + bf.c + bf.d + (u64)(i64)bf.e + (u64)(i64)bf.f + (u64)(i64)bf.g;
    }
    put_x("c-bitfields", hbf);

    const char *s = "The quick brown fox jumps over the lazy dog";
    put_x("crc32", crc32((const u8 *)s, rt_strlen(s)));

    u32 d[8];
    sha256((const u8 *)"abc", 3, d);
    print("sha256(abc) ");
    for (int k = 0; k < 8; k++) print_hex(d[k]);
    print("\n");
    static u8 big[100000];
    for (int k = 0; k < 100000; k++) big[k] = (u8)(k * 131 + (k >> 8));
    sha256(big, sizeof big, d);
    print("sha256(100k) ");
    for (int k = 0; k < 8; k++) print_hex(d[k]);
    print("\n");
    return (int)(d[0] & 0x7f);
}
