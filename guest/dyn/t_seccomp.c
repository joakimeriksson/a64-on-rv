/* seccomp under the translator: a BPF filter (ERRNO and TRAP actions) applied to the
 * program, inherited by a child process and across execve of an AArch64 program, execve of
 * a native program refused, KILL_PROCESS, strict mode, a malformed filter rejected. */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int install(struct sock_filter *f, unsigned short n) {
    struct sock_fprog prog = { n, f };
    return (int)syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0, &prog);
}

static volatile int trapped_nr, trapped_code, trapped_errno;
static volatile unsigned trapped_arch;
static void on_sys(int sig, siginfo_t *si, void *uc) {
    (void)sig;
    ucontext_t *u = uc;
    trapped_nr = si->si_syscall;
    trapped_arch = si->si_arch;
    trapped_code = si->si_code;
    trapped_errno = si->si_errno;
    u->uc_mcontext.regs[0] = 4242; /* the trapped call's result */
}

static void report(const char *what, pid_t p) {
    int st;
    waitpid(p, &st, 0);
    if (WIFSIGNALED(st))
        printf("%s: killed by signal %d\n", what, WTERMSIG(st));
    else
        printf("%s: exit %d\n", what, WEXITSTATUS(st));
    fflush(stdout);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "child")) {
        errno = 0;
        long r = syscall(SYS_getppid);
        printf("after execve: getppid %ld errno %d, prctl(PR_GET_SECCOMP) %d\n", r, errno, prctl(PR_GET_SECCOMP));
        return 0;
    }
    struct sock_filter bad[] = { BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, 1, 5, 0), BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW) };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)) {
        printf("no_new_privs failed\n");
        return 1;
    }
    printf("malformed filter: %d errno %d\n", install(bad, 2), errno);
    printf("prctl(PR_GET_SECCOMP) before: %d\n", prctl(PR_GET_SECCOMP));

    struct sock_filter f[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_AARCH64, 1, 0),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_getppid, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_getuid, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRAP | 7),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_sys;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSYS, &sa, NULL);
    printf("install: %d\n", install(f, sizeof f / sizeof f[0]));
    printf("prctl(PR_GET_SECCOMP) after: %d\n", prctl(PR_GET_SECCOMP));
    errno = 0;
    long r = syscall(SYS_getppid);
    printf("getppid: %ld errno %d\n", r, errno);
    r = syscall(SYS_getuid);
    printf("getuid trapped: result %ld, si_syscall %d, si_arch %#x, si_code %d, si_errno %d\n", r, trapped_nr, trapped_arch, trapped_code, trapped_errno);
    printf("getpid works: %d\n", getpid() > 0);
    fflush(stdout);

    pid_t p = fork();
    if (p == 0) {
        errno = 0;
        long v = syscall(SYS_getppid);
        printf("child: getppid %ld errno %d\n", v, errno);
        fflush(stdout);
        _exit(0);
    }
    report("child", p);

    if ((p = fork()) == 0) {
        char self[4096];
        ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
        self[n > 0 ? n : 0] = 0;
        char *av[] = { "t_seccomp", "child", NULL };
        execv(self, av);
        _exit(99);
    }
    report("execve of itself", p);

    if ((p = fork()) == 0) {
        char *av[] = { "sh", "-c", "echo native shell ran", NULL };
        execv("/bin/sh", av);
        printf("execve of a native program: errno %d\n", errno);
        fflush(stdout);
        _exit(3);
    }
    report("native execve", p);

    if ((p = fork()) == 0) {
        struct sock_filter k[] = {
            BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
            BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_getpid, 0, 1),
            BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
            BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        };
        install(k, 4);
        syscall(SYS_getpid);
        _exit(0);
    }
    report("kill process filter", p);

    if ((p = fork()) == 0) {
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_STRICT);
        write(1, "strict mode: write works\n", 25);
        syscall(SYS_getpid);
        _exit(0);
    }
    report("strict mode getpid", p);
    return 0;
}
