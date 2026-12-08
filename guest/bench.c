/* Small benchmark, portable C (no inline asm) so the same source also builds natively on the
 * RISC-V host for comparison. Select a part with argv[1]: loop, sha, sort, fib (default all). */
#include "rt.h"

static u64 loop(void) {
    u64 sum = 0;
    for (u64 i = 0; i < OPAQUE(50000000ULL); i++) sum += i ^ (sum >> 3);
    return sum;
}

#define ROR(x, n) (((x) >> (n)) | ((x) << (32 - (n))))
static const u32 K[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01,
    0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
    0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
    0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08,
    0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
};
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
static u8 data[1 << 20];
static u64 sha(void) {
    u32 h[8] = { 0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19 };
    for (u32 k = 0; k < sizeof data; k++) data[k] = (u8)(k * 7 + (k >> 9));
    for (int rep = 0; rep < 4; rep++)
        for (u32 i = 0; i < sizeof data; i += 64) sha256_block(h, data + i);
    return (u64)h[0] << 32 | h[7];
}

static i64 arr[300000];
static void qs(i64 *a, i64 lo, i64 hi) {
    while (lo < hi) {
        i64 p = a[(lo + hi) / 2], i = lo, j = hi;
        while (i <= j) {
            while (a[i] < p) i++;
            while (a[j] > p) j--;
            if (i <= j) { i64 t = a[i]; a[i] = a[j]; a[j] = t; i++; j--; }
        }
        if (j - lo < hi - i) { qs(a, lo, j); lo = i; } else { qs(a, i, hi); hi = j; }
    }
}
static u64 sort(void) {
    u64 s = 88172645463325252ULL;
    for (int k = 0; k < 300000; k++) { s ^= s << 13; s ^= s >> 7; s ^= s << 17; arr[k] = (i64)(s % 1000000); }
    qs(arr, 0, 299999);
    u64 h = 0;
    for (int k = 0; k < 300000; k += 1000) h = h * 31 + (u64)arr[k];
    return h;
}

static u64 fib(u32 n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }

int test_main(int argc, char **argv, char **envp) {
    (void)envp;
    const char *what = argc > 1 ? argv[1] : "all";
    int all = rt_strcmp(what, "all") == 0;
    if (all || !rt_strcmp(what, "loop")) put_x("loop", loop());
    if (all || !rt_strcmp(what, "sha")) put_x("sha", sha());
    if (all || !rt_strcmp(what, "sort")) put_x("sort", sort());
    if (all || !rt_strcmp(what, "fib")) put_u("fib", fib(OPAQUE(30)));
    return 0;
}
