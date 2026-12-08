/* Guest registers and flags across the points where the translator must have them in
 * CpuState (AArch64 Linux only): a fault in translated code and in an interpreted SIMD
 * load (the handler reads and changes the registers in the signal frame), an asynchronous
 * signal interrupting a loop, self-modifying code with registers live, and an indirect
 * call through a function pointer held in x30. All general registers hold known values. */
#define _GNU_SOURCE
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/time.h>
#include <ucontext.h>
#include <unistd.h>

/* in[0..30] = values for x0..x30 (x18 is the test's address register); out = after */
uint64_t t_in[32], t_out[32];
#define in t_in
#define out t_out
static volatile int seen_ok;

static void fill(void) {
    for (int i = 0; i < 31; i++) in[i] = 0x0101010101010101ULL * (uint64_t)(i + 1) ^ ((uint64_t)i << 60);
}

/* load x0-x17, x19-x30 from in (x18 = &in on entry; x29 saved on the stack first, see
 * SAVE_FP), then run the test, then store them to the address in x18 and NZCV to
 * [x18, #248], restoring x29 */
#define SAVE_FP "str x29, [sp, #-16]!\n"
#define LOAD_ALL                                                                       \
    "ldp x0, x1, [x18, #0]\n ldp x2, x3, [x18, #16]\n ldp x4, x5, [x18, #32]\n"        \
    "ldp x6, x7, [x18, #48]\n ldp x8, x9, [x18, #64]\n ldp x10, x11, [x18, #80]\n"     \
    "ldp x12, x13, [x18, #96]\n ldp x14, x15, [x18, #112]\n ldp x16, x17, [x18, #128]\n" \
    "ldp x19, x20, [x18, #152]\n ldp x21, x22, [x18, #168]\n ldp x23, x24, [x18, #184]\n" \
    "ldp x25, x26, [x18, #200]\n ldp x27, x28, [x18, #216]\n ldp x29, x30, [x18, #232]\n"
#define STORE_ALL                                                                      \
    "stp x0, x1, [x18, #0]\n stp x2, x3, [x18, #16]\n stp x4, x5, [x18, #32]\n"        \
    "stp x6, x7, [x18, #48]\n stp x8, x9, [x18, #64]\n stp x10, x11, [x18, #80]\n"     \
    "stp x12, x13, [x18, #96]\n stp x14, x15, [x18, #112]\n stp x16, x17, [x18, #128]\n" \
    "stp x19, x20, [x18, #152]\n stp x21, x22, [x18, #168]\n stp x23, x24, [x18, #184]\n" \
    "stp x25, x26, [x18, #200]\n stp x27, x28, [x18, #216]\n stp x29, x30, [x18, #232]\n"   \
    "mrs x0, nzcv\n str x0, [x18, #248]\n ldr x29, [sp], #16\n"
#define CLOBBERS                                                                        \
    "x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8", "x9", "x10", "x11", "x12", "x13", \
        "x14", "x15", "x16", "x17", "x18", "x19", "x20", "x21", "x22", "x23", "x24", "x25",  \
        "x26", "x27", "x28", "x30", "v0", "cc", "memory"

/* Fault handler: check the frame's registers, change x0 and x19, point x18 at out, skip
 * the faulting instruction. */
static void on_segv(int sig, siginfo_t *info, void *ucv) {
    (void)sig;
    (void)info;
    ucontext_t *uc = ucv;
    int ok = 1;
    for (int i = 0; i < 31; i++)
        if (i != 18 && uc->uc_mcontext.regs[i] != in[i]) ok = 0;
    if ((uc->uc_mcontext.pstate & 0xf0000000) != 0x80000000) ok = 0;
    seen_ok = ok;
    uc->uc_mcontext.regs[0] = 0xabcdef;
    uc->uc_mcontext.regs[19] += 1;
    uc->uc_mcontext.regs[18] = (uint64_t)out;
    uc->uc_mcontext.pc += 4;
}

static int check(const char *what, uint64_t x0, uint64_t x19_delta) {
    int ok = 1;
    for (int i = 0; i < 31; i++) {
        if (i == 18) continue;
        uint64_t want = i == 0 ? x0 : i == 19 ? in[19] + x19_delta : in[i];
        if (out[i] != want) {
            printf("%s: x%d = %#llx, want %#llx\n", what, i, (unsigned long long)out[i], (unsigned long long)want);
            ok = 0;
        }
    }
    return ok;
}

static void fault_test(int simd) {
    memset(out, 0, sizeof out);
    seen_ok = 0;
    if (simd) {
        asm volatile(SAVE_FP "adrp x18, t_in\n add x18, x18, :lo12:t_in\n" LOAD_ALL
                     "cmp x0, x1\n"
                     "mov x18, #16\n"
                     "ld1 {v0.16b}, [x18]\n" /* faults in the SIMD interpreter */
                     STORE_ALL
                     :
                     :
                     : CLOBBERS);
    } else {
        asm volatile(SAVE_FP "adrp x18, t_in\n add x18, x18, :lo12:t_in\n" LOAD_ALL
                     "cmp x0, x1\n"
                     "mov x18, #16\n"
                     "ldr x18, [x18]\n" /* faults in translated code */
                     STORE_ALL
                     :
                     :
                     : CLOBBERS);
    }
    uint64_t nzcv = out[31];
    int ok = check(simd ? "simd fault" : "fault", 0xabcdef, 1);
    printf("%s: handler saw the registers and flags %s, after return %s, flags %s\n",
           simd ? "fault in a SIMD load" : "fault in a load", seen_ok ? "ok" : "WRONG", ok ? "ok" : "WRONG",
           nzcv == 0x80000000 ? "ok" : "WRONG");
}

volatile uint64_t t_stop;
#define stop t_stop
static void on_alrm(int sig) {
    (void)sig;
    stop = 1;
}

/* A loop counting in x19 until a timer signal sets `stop`. */
static void async_test(void) {
    memset(out, 0, sizeof out);
    stop = 0;
    struct itimerval it = { { 0, 0 }, { 0, 20000 } };
    setitimer(ITIMER_REAL, &it, NULL);
    asm volatile(SAVE_FP "adrp x18, t_in\n add x18, x18, :lo12:t_in\n" LOAD_ALL
                 "cmp x1, x0\n" /* N=0 Z=0 C=1 V=0 */
                 "1: add x19, x19, #1\n"
                 "adrp x18, t_stop\n"
                 "ldr x18, [x18, :lo12:t_stop]\n"
                 "cbz x18, 1b\n"
                 "adrp x18, t_out\n add x18, x18, :lo12:t_out\n" STORE_ALL
                 :
                 :
                 : CLOBBERS);
    uint64_t nzcv = out[31];
    uint64_t n = out[19] - in[19];
    out[19] = in[19];
    int ok = check("async", in[0], 0);
    printf("signal during a loop: registers %s, flags %s, loop ran %s\n", ok ? "ok" : "WRONG",
           nzcv == 0x20000000 ? "ok" : "WRONG", n > 1000 ? "ok" : "too short");
}

/* Generated code that patches its own next instruction (with the cache maintenance A64
 * requires), with registers live: returns x19 + x20 + x9 after the patch. */
static void smc_test(void) {
    uint32_t *p = mmap(NULL, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) {
        printf("mmap failed\n");
        return;
    }
    int k = 0;
    p[k++] = 0xb9000041; /* str w1, [x2] */
    p[k++] = 0xd50b7522; /* ic ivau, x2 */
    p[k++] = 0xd5033b9f; /* dsb ish */
    p[k++] = 0xd5033fdf; /* isb */
    p[k++] = 0xd503201f; /* nop: becomes add x0, x19, x20 */
    p[k++] = 0x8b090000; /* add x0, x0, x9 */
    p[k++] = 0xd65f03c0; /* ret */
    asm volatile("dc cvau, %0\n dsb ish\n ic ivau, %0\n dsb ish\n isb\n" : : "r"(p) : "memory");
    uint64_t r1, r2;
    for (int round = 0; round < 2; round++) {
        uint64_t res;
        asm volatile("mov x19, #1000\n"
                     "mov x20, #200\n"
                     "mov x9, #30\n"
                     "mov x0, #0\n"
                     "mov w1, %w2\n"
                     "add x2, %1, #16\n"
                     "blr %1\n"
                     "mov %0, x0\n"
                     : "=r"(res)
                     : "r"(p), "r"(round == 0 ? 0x8b140260u /* add x0, x19, x20 */ : 0xcb140260u /* sub */)
                     : "x0", "x1", "x2", "x9", "x19", "x20", "x30", "memory");
        if (round == 0) r1 = res; else r2 = res;
    }
    printf("self-modifying code with live registers: %llu %llu\n", (unsigned long long)r1, (unsigned long long)r2);
}

/* BLR x30 and BR through mapped registers */
static uint64_t callee(uint64_t a) { return a * 3 + 1; }
static void indirect_test(void) {
    uint64_t res;
    asm volatile("mov x0, #5\n"
                 "mov x30, %1\n"
                 "blr x30\n"
                 "mov %0, x0\n"
                 : "=r"(res)
                 : "r"(callee)
                 : "x0", "x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8", "x9", "x10", "x11", "x12", "x13",
                   "x14", "x15", "x16", "x17", "x30", "memory");
    printf("blr x30: %llu\n", (unsigned long long)res);
}

int main(void) {
    fill();
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_segv;
    sa.sa_flags = SA_SIGINFO | SA_NODEFER;
    sigaction(SIGSEGV, &sa, NULL);
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alrm;
    sigaction(SIGALRM, &sa, NULL);
    for (int r = 0; r < 2; r++) {
        fault_test(0);
        fault_test(1);
    }
    async_test();
    async_test();
    smc_test();
    indirect_test();
    return 0;
}
