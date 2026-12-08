/* fork, vfork-style posix_spawn and exec from a multithreaded program while other threads
 * keep the translator busy (each generates new code and runs it, so the translator
 * translates, allocates and takes its locks all the time). A child that inherited one of
 * the translator's locks (or its allocator's) held by a thread that does not exist in the
 * child would wait forever: every child must finish within a few seconds.
 *
 *   t_forkstress [iterations per kind, default 30; the stress runs use more]
 * The busy threads also make system calls with paths, for which the translator allocates
 * outside its own lock. Kinds: fork + run new code + exec of this AArch64 program; fork + exec of a native program
 * (/bin/true); posix_spawn (clone with CLONE_VM | CLONE_VFORK) of this program. */
#define _GNU_SOURCE
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

#define NTHREADS 4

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

/* new code at a new place each time: a translation each call */
static int run_new_code(uint32_t *page, unsigned k) {
    unsigned slot = (k % 512) * 2;
    page[slot] = movz_w0(k & 0xffff);
    page[slot + 1] = RET;
    sync_code(page + slot, 8);
    return ((fn0)(page + slot))();
}

static volatile int stop;
static long thread_runs[NTHREADS];
static int bad;

static void *busy(void *arg) {
    long id = (long)arg;
    uint32_t *page = mmap(NULL, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    unsigned k = (unsigned)id * 100000;
    while (!stop) {
        if (run_new_code(page, k) != (int)(k & 0xffff)) __atomic_store_n(&bad, 1, __ATOMIC_RELAXED);
        void *p = malloc(64 + k % 4000); /* the guest's allocator too */
        free(p);
        /* system calls with paths: the translator allocates for each (path checks) */
        struct stat sb;
        for (int j = 0; j < 8; j++) {
            stat("/proc/self/exe", &sb);
            access("/usr/lib/aarch64-linux-gnu/no-such-library.so.1", F_OK);
        }
        k++;
        thread_runs[id]++;
    }
    return NULL;
}

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

/* wait for the child, at most `limit` seconds; 0 = exited with status 0 */
static int wait_child(pid_t pid, double limit) {
    double end = now() + limit;
    for (;;) {
        int st;
        pid_t r = waitpid(pid, &st, WNOHANG);
        if (r == pid) return WIFEXITED(st) && WEXITSTATUS(st) == 0 ? 0 : 1;
        if (r < 0) return 1;
        if (now() > end) {
            kill(pid, SIGKILL);
            waitpid(pid, &st, 0);
            return 2;
        }
        struct timespec d = {0, 1000000};
        nanosleep(&d, NULL);
    }
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "child") == 0) {
        /* exec'd child: some new code of its own, then exit */
        uint32_t *page = mmap(NULL, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        return run_new_code(page, 7) == 7 ? 0 : 1;
    }
    int n = argc > 1 ? atoi(argv[1]) : 30;
    pthread_t th[NTHREADS];
    for (long i = 0; i < NTHREADS; i++) pthread_create(&th[i], NULL, busy, (void *)i);
    uint32_t *page = mmap(NULL, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int hangs = 0, fails = 0;
    char *child_argv[] = {"t_forkstress", "child", NULL};
    char *true_argv[] = {"true", NULL};
    for (int i = 0; i < 3 * n; i++) {
        pid_t pid;
        int kind = i % 3;
        if (kind == 2) {
            if (posix_spawn(&pid, "/proc/self/exe", NULL, NULL, child_argv, environ) != 0) {
                fails++;
                continue;
            }
        } else {
            pid = fork();
            if (pid == 0) {
                if (kind == 0) {
                    /* the child translates new code before it executes anything */
                    if (run_new_code(page, 60000 + i) != 60000 + i) _exit(3);
                    execv("/proc/self/exe", child_argv);
                } else {
                    execv("/bin/true", true_argv);
                }
                _exit(127);
            }
            if (pid < 0) {
                fails++;
                continue;
            }
        }
        int r = wait_child(pid, 20.0);
        if (r == 2) {
            hangs++;
            fprintf(stderr, "child %d (kind %d, iteration %d) hung\n", pid, kind, i);
        } else if (r) {
            fails++;
            fprintf(stderr, "child %d (kind %d, iteration %d) failed\n", pid, kind, i);
        }
    }
    stop = 1;
    long runs = 0;
    for (int i = 0; i < NTHREADS; i++) {
        pthread_join(th[i], NULL);
        runs += thread_runs[i];
    }
    fprintf(stderr, "busy threads ran %ld pieces of new code\n", runs);
    printf("children %d, hung %d, failed %d, busy threads %s\n", 3 * n, hangs, fails,
           bad || runs < NTHREADS ? "WRONG" : "ok");
    return hangs || fails || bad;
}
