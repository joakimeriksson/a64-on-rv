/* Several threads write at the same moment to pages of generated code that were just run
 * (a JIT's code heap: the translator write-protects the pages it translated from, and the
 * first write to such a page faults into the translator, which drops the page's
 * translations and makes the page writable again). Every thread's write must go through,
 * also the ones that faulted while another thread was unprotecting the same page (the
 * translator once passed those faults to the program as a SIGSEGV: Claude Code crashed in
 * memset now and then). */
#define _GNU_SOURCE
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>

#define NTHREADS 4
#define PAGES 16
#define ROUNDS 300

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

static uint8_t *heap;
static long page;
static volatile int go_round;   /* round the threads may start */
static volatile int done[NTHREADS];

static void *writer(void *arg) {
    int t = (int)(long)arg;
    for (int r = 1; r <= ROUNDS; r++) {
        while (go_round < r) __asm__ volatile("yield");
        /* every thread hits the same pages in the same order, at about the same time */
        for (int p = 0; p < PAGES; p++) {
            uint8_t v[32];
            memset(v, (r + t) & 0xff, sizeof v);
            memcpy(heap + p * page + 1024 + 256 * t, v, sizeof v);
        }
        __atomic_store_n(&done[t], r, __ATOMIC_RELEASE);
    }
    return NULL;
}

int main(void) {
    page = 4096;
    heap = mmap(NULL, PAGES * page, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (heap == MAP_FAILED) return 1;
    pthread_t th[NTHREADS];
    for (long t = 0; t < NTHREADS; t++) pthread_create(&th[t], NULL, writer, (void *)t);
    long sum = 0, bad = 0;
    for (int r = 1; r <= ROUNDS; r++) {
        /* generate and run code in every page: the pages are translated (and protected) */
        for (int p = 0; p < PAGES; p++) {
            uint32_t *c = (uint32_t *)(heap + p * page);
            c[0] = movz_w0(r + p);
            c[1] = RET;
            sync_code(c, 8);
            sum += ((fn0)c)();
        }
        go_round = r;
        for (int t = 0; t < NTHREADS; t++)
            while (__atomic_load_n(&done[t], __ATOMIC_ACQUIRE) < r) __asm__ volatile("yield");
        for (int t = 0; t < NTHREADS; t++)
            for (int p = 0; p < PAGES; p++)
                for (int i = 0; i < 32; i++)
                    if (heap[p * page + 1024 + 256 * t + i] != ((r + t) & 0xff)) bad++;
    }
    for (int t = 0; t < NTHREADS; t++) pthread_join(th[t], NULL);
    long want = 0;
    for (int r = 1; r <= ROUNDS; r++)
        for (int p = 0; p < PAGES; p++) want += r + p;
    printf("rounds %d, pages %d, threads %d: code sum %s, writes %s\n", ROUNDS, PAGES, NTHREADS,
           sum == want ? "ok" : "WRONG", bad == 0 ? "ok" : "WRONG");
    return 0;
}
