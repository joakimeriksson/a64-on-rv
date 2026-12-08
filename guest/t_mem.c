/* Loads and stores: all sizes, signed and unsigned, every addressing mode (immediate,
 * unscaled, register offset with extends, pre/post index), pairs, literal pool loads,
 * stack and global data, string and block copies. */
#include "rt.h"

static u8 g8[256];
static u16 g16[256];
static u32 g32[256];
static u64 g64[256];
static i8 s8[256];
static i16 s16[256];
static i32 s32[256];

static u64 rng_state = 88172645463325252ULL;
static u64 rnd(void) {
    rng_state ^= rng_state << 13;
    rng_state ^= rng_state >> 7;
    rng_state ^= rng_state << 17;
    return rng_state;
}

struct big {
    u64 a, b, c, d;
    u32 e, f;
    u16 g;
    u8 h;
    i8 i;
    i64 arr[5];
};

__attribute__((noinline)) static struct big make_big(u64 seed) {
    struct big r;
    r.a = seed; r.b = seed * 3; r.c = ~seed; r.d = seed << 7;
    r.e = (u32)seed; r.f = (u32)(seed >> 32); r.g = (u16)seed; r.h = (u8)(seed >> 8); r.i = (i8)(seed >> 16);
    for (int k = 0; k < 5; k++) r.arr[k] = (i64)(seed * (u64)(k + 1)) - 1000;
    return r;
}

__attribute__((noinline)) static u64 hash_big(const struct big *p) {
    u64 h = p->a ^ p->b * 3 ^ p->c * 5 ^ p->d * 7 ^ (u64)p->e * 11 ^ (u64)p->f * 13 ^ (u64)p->g * 17 ^ (u64)p->h * 19;
    h ^= (u64)(i64)p->i * 23;
    for (int k = 0; k < 5; k++) h = h * 31 + (u64)p->arr[k];
    return h;
}

__attribute__((noinline)) static void quicksort(i64 *a, i64 lo, i64 hi) {
    while (lo < hi) {
        i64 p = a[(lo + hi) / 2], i = lo, j = hi;
        while (i <= j) {
            while (a[i] < p) i++;
            while (a[j] > p) j--;
            if (i <= j) { i64 t = a[i]; a[i] = a[j]; a[j] = t; i++; j--; }
        }
        if (j - lo < hi - i) { quicksort(a, lo, j); lo = i; }
        else { quicksort(a, i, hi); hi = j; }
    }
}

struct node { struct node *next; u32 val; u16 tag; };

/* Explicit addressing modes through inline asm. */
__attribute__((noinline)) static u64 asm_modes(u8 *buf) {
    u64 r0, r1, r2, r3, r4, r5, r6, r7;
    u8 *p = buf;
    i64 neg = -8;
    u32 idx = 5;
    __asm__ volatile(
        "stp %[p1], %[p2], [%[p], #16]!\n"   /* pre-index pair, p += 16 */
        "ldp %[r0], %[r1], [%[p]], #-8\n"    /* post-index pair, p -= 8 */
        "str %w[p1], [%[p], #4]!\n"          /* pre-index word */
        "ldrsw %[r2], [%[p]], #4\n"          /* post-index sign-extending word */
        "ldrsb %[r3], [%[p], %[neg]]\n"      /* register offset, negative */
        "ldrsh %w[r4], [%[p], %w[idx], uxtw #1]\n"
        "ldr %[r5], [%[p], %w[idx], sxtw #3]\n"
        "ldur %[r6], [%[p], #-3]\n"          /* unscaled, unaligned */
        "ldpsw %[r7], %[r0], [%[p], #-12]\n"
        "add %[r0], %[r0], %[r1]\n"
        "strh %w[r3], [%[p], #2]\n"
        "strb %w[r4], [%[p], #-1]\n"
        "stur %[r6], [%[p], #-7]\n"
        "stp %w[r5], %w[r7], [%[p], #-32]\n"
        "ldp %w[r1], %w[r3], [%[p], #-32]\n"
        : [p] "+r"(p), [r0] "=&r"(r0), [r1] "=&r"(r1), [r2] "=&r"(r2), [r3] "=&r"(r3), [r4] "=&r"(r4),
          [r5] "=&r"(r5), [r6] "=&r"(r6), [r7] "=&r"(r7)
        : [p1] "r"(0x8877665544332211ULL), [p2] "r"(0xfedcba9876543210ULL), [neg] "r"(neg), [idx] "r"(idx)
        : "memory");
    u64 h = (u64)(p - buf);
    u64 rs[8] = { r0, r1, r2, r3, r4, r5, r6, r7 };
    for (int k = 0; k < 8; k++) h = h * 1000003 + rs[k];
    return h;
}

/* A literal pool load (LDR Xt, =label) and LDR (literal) for W and signed W. */
__attribute__((noinline)) static u64 asm_literal(void) {
    u64 a, b, c;
    __asm__("ldr %0, 1f\n"
            "ldr %w1, 1f\n"
            "ldrsw %2, 2f\n"
            "b 3f\n"
            ".balign 8\n"
            "1: .quad 0x1122334455667788\n"
            "2: .word 0x87654321\n"
            "3:\n"
            : "=r"(a), "=r"(b), "=r"(c));
    return a ^ (b << 1) ^ (c << 2);
}

int test_main(int argc, char **argv, char **envp) {
    (void)argc; (void)argv; (void)envp;
    for (int k = 0; k < 256; k++) {
        u64 r = rnd();
        g8[k] = (u8)r; g16[k] = (u16)(r >> 8); g32[k] = (u32)(r >> 16); g64[k] = r;
        s8[k] = (i8)(r >> 3); s16[k] = (i16)(r >> 5); s32[k] = (i32)(r >> 7);
    }
    u64 h = 0;
    for (int k = 0; k < 256; k++) {
        h = h * 3 + g8[k];
        h = h * 5 + g16[k];
        h = h * 7 + g32[k];
        h = h * 11 + g64[k];
        h = h * 13 + (u64)(i64)s8[k];
        h = h * 17 + (u64)(i64)s16[k];
        h = h * 19 + (u64)(i64)s32[k];
    }
    put_x("globals", h);

    /* pointer walks: post-increment, pre-decrement */
    u64 sum = 0;
    const u16 *p16 = g16;
    for (int k = 0; k < 256; k++) sum += *p16++;
    const i32 *ps = s32 + 256;
    for (int k = 0; k < 256; k++) sum = sum * 3 + (u64)(i64)*--ps;
    put_x("walk", sum);

    /* stack arrays and struct copies (LDP/STP) */
    struct big b1 = make_big(OPAQUE(0x123456789abcdefULL));
    struct big b2 = b1;
    b2.arr[3] += 5;
    struct big arr[4];
    for (int k = 0; k < 4; k++) arr[k] = make_big((u64)k * 0x1111);
    u64 sh = hash_big(&b1) ^ hash_big(&b2) * 3;
    for (int k = 0; k < 4; k++) sh = sh * 7 + hash_big(&arr[k]);
    put_x("structs", sh);

    /* block copies */
    u8 buf[600];
    for (int k = 0; k < 600; k++) buf[k] = (u8)(k * 7 + 1);
    extern void *memmove(void *, const void *, usize);
    extern void *memcpy(void *, const void *, usize);
    extern void *memset(void *, int, usize);
    memmove(buf + 10, buf, 300);
    memmove(buf + 100, buf + 150, 200);
    memcpy(buf + 400, buf + 3, 77);
    memset(buf + 500, 0xa5, 33);
    u64 bh = 0;
    for (int k = 0; k < 600; k++) bh = bh * 131 + buf[k];
    put_x("copies", bh);

    /* sort */
    static i64 data[2000];
    for (int k = 0; k < 2000; k++) data[k] = (i64)(rnd() % 100000) - 50000;
    quicksort(data, 0, 1999);
    int sorted = 1;
    u64 dh = 0;
    for (int k = 0; k < 2000; k++) {
        if (k && data[k - 1] > data[k]) sorted = 0;
        dh = dh * 1000003 + (u64)data[k];
    }
    put_u("sorted", (u64)sorted);
    put_x("sort-hash", dh);

    /* linked list on the stack */
    struct node nodes[50];
    for (int k = 0; k < 50; k++) {
        nodes[k].next = k + 1 < 50 ? &nodes[(k * 7 + 3) % 50 == k ? k + 1 : k + 1] : 0;
        nodes[k].val = (u32)(k * k);
        nodes[k].tag = (u16)(k ^ 0x5a);
    }
    u64 lh = 0;
    for (struct node *n = &nodes[0]; n; n = n->next) lh = lh * 7 + n->val + n->tag;
    put_x("list", lh);

    /* strings */
    const char *words[] = { "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta" };
    int order = 0;
    for (int i = 0; i < 8; i++)
        for (int j = 0; j < 8; j++) order = order * 3 + (rt_strcmp(words[i], words[j]) > 0) - (rt_strcmp(words[i], words[j]) < 0) + 1;
    put_i("strcmp", order);
    put_u("strlen", rt_strlen(words[4]) + rt_strlen("a64-on-rv translator"));

    /* unaligned accesses */
    struct __attribute__((packed)) { u8 a; u64 b; u16 c; u32 d; } pk;
    pk.a = 1; pk.b = OPAQUE(0x0102030405060708ULL); pk.c = 0x0a0b; pk.d = 0xdeadbeef;
    u64 *ub = (u64 *)OPAQUE((u8 *)&pk + 1);
    put_x("unaligned", *ub + pk.c + pk.d);

    u8 mbuf[96];
    for (int k = 0; k < 96; k++) mbuf[k] = (u8)(k * 3);
    put_x("asm-modes", asm_modes(OPAQUE(mbuf + 32)));
    u64 mh = 0;
    for (int k = 0; k < 96; k++) mh = mh * 31 + mbuf[k];
    put_x("asm-modes-mem", mh);
    put_x("literal", asm_literal());

    return (int)(dh & 0x7f);
}
