/* Code generated at run time: RWX memory written, run, rewritten and run again (with the
 * cache maintenance the architecture requires), W^X with mprotect, generated code that
 * patches other generated code in the same page, and a generated loop. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>

static void sync_code(void *p, size_t n) {
    uintptr_t a = (uintptr_t)p & ~63UL, e = (uintptr_t)p + n;
    for (uintptr_t x = a; x < e; x += 64) __asm__ volatile("dc cvau, %0" ::"r"(x) : "memory");
    __asm__ volatile("dsb ish" ::: "memory");
    for (uintptr_t x = a; x < e; x += 64) __asm__ volatile("ic ivau, %0" ::"r"(x) : "memory");
    __asm__ volatile("dsb ish\nisb" ::: "memory");
}

static uint32_t movz_w0(uint32_t imm) { return 0x52800000 | (imm & 0xffff) << 5; }
#define RET 0xd65f03c0u

typedef int (*fn0)(void);

int main(void) {
    /* 1. RWX: write, run, rewrite, run */
    uint32_t *code = mmap(NULL, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    long sum = 0;
    for (int i = 0; i < 200; i++) {
        code[0] = movz_w0(i * 3);
        code[1] = RET;
        sync_code(code, 8);
        sum += ((fn0)code)();
    }
    printf("rwx rewrite sum %ld (expected %d)\n", sum, 3 * 199 * 200 / 2);

    /* 2. W^X: RW while writing, RX while running */
    uint32_t *wx = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    long wsum = 0;
    for (int i = 0; i < 50; i++) {
        mprotect(wx, 4096, PROT_READ | PROT_WRITE);
        wx[0] = movz_w0(1000 + i);
        wx[1] = RET;
        mprotect(wx, 4096, PROT_READ | PROT_EXEC);
        sync_code(wx, 8);
        wsum += ((fn0)wx)();
    }
    printf("w^x sum %ld (expected %d)\n", wsum, 50 * 1000 + 49 * 50 / 2);

    /* 3. generated code patching generated code in the same page:
     *    patch(x0 = address, w1 = instruction): str w1, [x0]; dc cvau; dsb; ic ivau; dsb; isb; ret */
    uint32_t *pg = code;
    uint32_t patch[] = { 0xb9000001, 0xd50b7b20, 0xd5033b9f, 0xd50b7520, 0xd5033b9f, 0xd5033fdf, RET };
    memcpy(pg + 64, patch, sizeof patch);
    pg[128] = movz_w0(1);
    pg[129] = RET;
    sync_code(pg, 4096);
    typedef void (*patch_fn)(uint32_t *, uint32_t);
    long psum = 0;
    for (int i = 0; i < 20; i++) {
        psum += ((fn0)(pg + 128))();
        ((patch_fn)(pg + 64))(pg + 128, movz_w0(10 * (i + 2)));
    }
    psum += ((fn0)(pg + 128))();
    printf("self-patching sum %ld (expected %d)\n", psum, 1 + 10 * ((2 + 21) * 20 / 2));

    /* 4. a generated loop: w0 = sum of 1..N; then N is patched */
    uint32_t loop[] = {
        0x52800000, /* mov w0, #0 */
        0x52800001, /* mov w1, #N (patched) */
        0x0b010000, /* add w0, w0, w1 */
        0x71000421, /* subs w1, w1, #1 */
        0x54ffffc1, /* b.ne -8 */
        RET,
    };
    uint32_t *lp = code + 256;
    long lsum = 0;
    for (int n = 10; n <= 1000; n *= 10) {
        loop[1] = 0x52800001 | (uint32_t)n << 5;
        memcpy(lp, loop, sizeof loop);
        sync_code(lp, sizeof loop);
        int r = ((fn0)lp)();
        printf("loop %d -> %d\n", n, r);
        lsum += r;
    }
    return lsum == 55 + 5050 + 500500 ? 0 : 1;
}
