/* Freestanding AArch64 Linux runtime: entry point, system calls, the mem* functions the
 * compiler may call. */
#include "rt.h"

long rt_syscall(long n, long a, long b, long c, long d, long e, long f) {
    register long x8 __asm__("x8") = n;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    register long x3 __asm__("x3") = d;
    register long x4 __asm__("x4") = e;
    register long x5 __asm__("x5") = f;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory");
    return x0;
}

long rt_write(int fd, const void *buf, usize len) { return rt_syscall(64, fd, (long)buf, (long)len, 0, 0, 0); }

void rt_exit(int code) {
    for (;;) rt_syscall(94, code, 0, 0, 0, 0, 0);
}

/* Static-PIE: apply our own R_AARCH64_RELATIVE relocations before anything uses them (what
 * glibc's _dl_relocate_static_pie does). In an ET_EXEC build _DYNAMIC is undefined (0). */
#pragma GCC visibility push(hidden)
extern const u64 _DYNAMIC[] __attribute__((weak));
extern const char __ehdr_start[];
#pragma GCC visibility pop

static void self_relocate(void) {
    const u64 *dyn = _DYNAMIC;
    if (!dyn) return;
    u64 base = (u64)__ehdr_start; /* linked at 0 */
    u64 rela = 0, relasz = 0, relaent = 24;
    for (; dyn[0]; dyn += 2) {
        if (dyn[0] == 7) rela = dyn[1];
        if (dyn[0] == 8) relasz = dyn[1];
        if (dyn[0] == 9) relaent = dyn[1];
    }
    for (u64 off = 0; off < relasz; off += relaent) {
        const u64 *r = (const u64 *)(base + rela + off);
        if ((r[1] & 0xffffffff) == 1027 /* R_AARCH64_RELATIVE */)
            *(u64 *)(base + r[0]) = base + r[2];
    }
}

void rt_start_c(long *sp) {
    self_relocate();
    int argc = (int)sp[0];
    char **argv = (char **)(sp + 1);
    char **envp = argv + argc + 1;
    rt_exit(test_main(argc, argv, envp));
}

__asm__(".text\n.globl _start\n.type _start,%function\n_start:\n"
        "  mov x29, #0\n  mov x30, #0\n  mov x0, sp\n  bl rt_start_c\n  brk #1\n");

void *memcpy(void *d, const void *s, usize n) {
    u8 *dp = d; const u8 *sp = s;
    while (n--) *dp++ = *sp++;
    return d;
}
void *memmove(void *d, const void *s, usize n) {
    u8 *dp = d; const u8 *sp = s;
    if (dp < sp) { while (n--) *dp++ = *sp++; }
    else { dp += n; sp += n; while (n--) *--dp = *--sp; }
    return d;
}
void *memset(void *d, int c, usize n) {
    u8 *dp = d;
    while (n--) *dp++ = (u8)c;
    return d;
}
int memcmp(const void *a, const void *b, usize n) {
    const u8 *x = a, *y = b;
    for (; n; n--, x++, y++) if (*x != *y) return *x - *y;
    return 0;
}
