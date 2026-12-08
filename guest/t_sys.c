/* Linux interface checks under the translator: initial stack and auxv, brk, mmap, TLS,
 * uname, files (with the arm64 open flag values), readlink of /proc/self/exe, fork + wait,
 * the counter registers. Prints fixed text; any deviation shows up in the diff. */
#include "rt.h"

long rt_syscall(long n, long a, long b, long c, long d, long e, long f);
#define SYS(n, ...) rt_syscall(n, __VA_ARGS__)

enum { AT_PHDR = 3, AT_PHENT = 4, AT_PHNUM = 5, AT_PAGESZ = 6, AT_ENTRY = 9, AT_PLATFORM = 15, AT_HWCAP = 16,
       AT_RANDOM = 25, AT_HWCAP2 = 26, AT_EXECFN = 31 };

extern void _start(void);

static void check(const char *what, int ok) {
    print(what);
    print(ok ? " ok\n" : " FAILED\n");
}

static int ends_with(const char *s, const char *suffix) {
    usize a = rt_strlen(s), b = rt_strlen(suffix);
    return a >= b && rt_strcmp(s + a - b, suffix) == 0;
}

int test_main(int argc, char **argv, char **envp) {
    put_u("argc", (u64)argc);
    for (int k = 1; k < argc; k++) { print("arg "); print(argv[k]); print("\n"); }
    check("argv0", ends_with(argv[0], "t_sys-O1"));
    char **e = envp;
    int have_marker = 0;
    while (*e) { if (rt_strcmp(*e, "T_SYS_MARKER=1") == 0) have_marker = 1; e++; }
    check("envp", have_marker);
    u64 *auxv = (u64 *)(e + 1);
    u64 hwcap = 99, hwcap2 = 99, pagesz = 0, entry = 0, phdr = 0, phnum = 0, phent = 0;
    const char *platform = "", *execfn = "";
    const u8 *random = 0;
    for (u64 *a = auxv; a[0]; a += 2) {
        switch (a[0]) {
        case AT_HWCAP: hwcap = a[1]; break;
        case AT_HWCAP2: hwcap2 = a[1]; break;
        case AT_PAGESZ: pagesz = a[1]; break;
        case AT_ENTRY: entry = a[1]; break;
        case AT_PHDR: phdr = a[1]; break;
        case AT_PHNUM: phnum = a[1]; break;
        case AT_PHENT: phent = a[1]; break;
        case AT_PLATFORM: platform = (const char *)a[1]; break;
        case AT_EXECFN: execfn = (const char *)a[1]; break;
        case AT_RANDOM: random = (const u8 *)a[1]; break;
        }
    }
    put_x("hwcap", hwcap);
    put_x("hwcap2", hwcap2);
    {
        /* the ID registers Linux emulates for user space (HWCAP_CPUID), consistent with HWCAP */
        u64 midr, isar0, pfr0, other;
        __asm__ volatile("mrs %0, midr_el1" : "=r"(midr));
        __asm__ volatile("mrs %0, id_aa64isar0_el1" : "=r"(isar0));
        __asm__ volatile("mrs %0, id_aa64pfr0_el1" : "=r"(pfr0));
        __asm__ volatile("mrs %0, s3_0_c0_c7_7" : "=r"(other));
        put_x("midr_el1", midr);
        put_x("id_aa64isar0_el1", isar0);
        put_x("id_aa64pfr0_el1", pfr0);
        put_x("unallocated id reg", other);
    }
    put_u("pagesz", pagesz);
    check("at_entry", entry == (u64)&_start);
    check("at_phdr", phdr != 0 && phent == 56 && phnum > 0 && *(const u32 *)phdr != 0);
    print("platform "); print(platform); print("\n");
    check("at_execfn", ends_with(execfn, "t_sys-O1"));
    check("at_random", random != 0 && (random[0] | random[1] | random[2] | random[3] | random[4] | random[5]) != 0);
    check("sp-aligned", ((u64)argv & 7) == 0 && (((u64)argv - 8) & 15) == 0);

    /* brk */
    u64 b0 = (u64)SYS(214, 0, 0, 0, 0, 0, 0);
    u64 b1 = (u64)SYS(214, (long)(b0 + 300000), 0, 0, 0, 0, 0);
    check("brk-grow", b1 == b0 + 300000);
    u8 *heap = (u8 *)b0;
    for (u64 k = 0; k < 300000; k += 4096) heap[k] = (u8)k;
    heap[299999] = 7;
    u64 b2 = (u64)SYS(214, (long)(b0 + 1000), 0, 0, 0, 0, 0);
    check("brk-shrink", b2 == b0 + 1000 && heap[999] == 0 && heap[0] == 0);

    /* mmap / munmap / mprotect */
    u8 *m = (u8 *)SYS(222, 0, 65536, 3, 0x22, -1, 0);
    check("mmap", (i64)m > 0);
    for (int k = 0; k < 65536; k += 512) m[k] = (u8)(k >> 9);
    int sum = 0;
    for (int k = 0; k < 65536; k += 512) sum += m[k];
    put_u("mmap-sum", (u64)sum);
    check("mprotect", SYS(226, (long)m, 4096, 1 | 0x10 /* PROT_BTI */, 0, 0, 0) == 0);
    check("munmap", SYS(215, (long)m, 65536, 0, 0, 0, 0) == 0);

    /* TPIDR_EL0 */
    u64 tp = 0x1234567890abcdefULL, tp2;
    __asm__ volatile("msr tpidr_el0, %1\nmrs %0, tpidr_el0" : "=r"(tp2) : "r"(tp));
    check("tpidr_el0", tp2 == tp);

    /* uname */
    u8 uts[6 * 65];
    check("uname", SYS(160, (long)uts, 0, 0, 0, 0, 0) == 0);
    print("machine "); print((const char *)uts + 4 * 65); print("\n");

    /* files: O_CREAT|O_WRONLY|O_TRUNC, write, read back; O_DIRECTORY with arm64's value */
    const char *path = "/tmp/a64rv-t_sys.tmp";
    long fd = SYS(56, -100, (long)path, 01 | 0100 | 01000, 0644, 0, 0);
    check("open-create", fd >= 0);
    check("write", SYS(64, fd, (long)"file data\n", 10, 0, 0, 0) == 10);
    SYS(57, fd, 0, 0, 0, 0, 0);
    fd = SYS(56, -100, (long)path, 0, 0, 0, 0);
    u8 rb[32];
    long n = SYS(63, fd, (long)rb, 32, 0, 0, 0);
    check("read-back", n == 10 && rb[0] == 'f' && rb[9] == '\n');
    long fl = SYS(25, fd, 3 /* F_GETFL */, 0, 0, 0, 0);
    put_x("getfl", (u64)fl & 0777777);
    SYS(57, fd, 0, 0, 0, 0, 0);
    check("open-dir", (fd = SYS(56, -100, (long)"/tmp", 040000 /* arm64 O_DIRECTORY */, 0, 0, 0)) >= 0);
    SYS(57, fd, 0, 0, 0, 0, 0);
    check("open-notdir", SYS(56, -100, (long)path, 040000, 0, 0, 0) == -20 /* ENOTDIR */);
    check("unlink", SYS(35, -100, (long)path, 0, 0, 0, 0) == 0);

    /* readlink /proc/self/exe */
    char lb[256];
    n = SYS(78, -100, (long)"/proc/self/exe", (long)lb, 255, 0, 0);
    if (n > 0) lb[n] = 0; else lb[0] = 0;
    check("proc-self-exe", ends_with(lb, "/t_sys-O1"));

    /* fork + wait4 */
    long pid = SYS(220, 17 /* SIGCHLD */, 0, 0, 0, 0, 0);
    if (pid == 0) {
        print("child running\n");
        rt_exit(42);
    }
    int status = 0;
    long w = SYS(260, pid, (long)&status, 0, 0, 0, 0);
    check("fork-wait", w == pid && ((status >> 8) & 0xff) == 42);

    /* counters */
    u64 c1, c2, fr;
    __asm__ volatile("mrs %0, cntvct_el0" : "=r"(c1));
    for (volatile int k = 0; k < 100000; k++) {}
    __asm__ volatile("mrs %0, cntvct_el0" : "=r"(c2));
    __asm__ volatile("mrs %0, cntfrq_el0" : "=r"(fr));
    check("cntvct", c2 > c1);
    check("cntfrq", fr > 0);
    u64 ts[2];
    check("clock_gettime", SYS(113, 1, (long)ts, 0, 0, 0, 0) == 0 && ts[0] > 0);
    u64 dczid;
    __asm__ volatile("mrs %0, dczid_el0" : "=r"(dczid));
    put_x("dczid", dczid);
    u8 zb[192];
    for (int k = 0; k < 192; k++) zb[k] = 0xff;
    __asm__ volatile("dc zva, %0" : : "r"(((u64)zb + 64) & ~63ULL) : "memory");
    int zeros = 0;
    for (int k = 0; k < 192; k++) zeros += zb[k] == 0;
    put_u("dc-zva-zeroed", (u64)zeros);
    check("unknown-syscall", SYS(244, 0, 0, 0, 0, 0, 0) == -38);
    return 3;
}
