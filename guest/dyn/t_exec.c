/* execve of AArch64 programs from a translated program: argv[0], arguments and the
 * environment arrive unchanged, through execve, /proc/self/exe, execveat (path and
 * AT_EMPTY_PATH), posix_spawn (vfork-style); a native program still runs; SIGPIPE is at
 * its default, also in a program started from here. */
#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static char self[4096];

static int child(int argc, char **argv) {
    char buf[4096];
    ssize_t n = readlink("/proc/self/exe", buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    const char *base = strrchr(buf, '/') ? strrchr(buf, '/') + 1 : buf;
    printf("child argv0=%s self=%.*s env=%s args:", argv[0], (int)strcspn(base, "-"), base,
           getenv("T_EXEC_ENV") ? getenv("T_EXEC_ENV") : "(none)");
    for (int i = 2; i < argc; i++) printf(" [%s]", argv[i]);
    printf("\n");
    return 3;
}

static void wait_report(const char *what, pid_t p) {
    int st = 0;
    if (p < 0) { printf("%s: fork/spawn failed\n", what); return; }
    waitpid(p, &st, 0);
    if (WIFSIGNALED(st))
        printf("%s: killed by signal %d\n", what, WTERMSIG(st));
    else
        printf("%s: exit %d\n", what, WIFEXITED(st) ? WEXITSTATUS(st) : -1);
    fflush(stdout);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "child")) return child(argc, argv);
    ssize_t n = readlink("/proc/self/exe", self, sizeof self - 1);
    if (n <= 0) { printf("readlink failed\n"); return 1; }
    self[n] = 0;
    setenv("T_EXEC_ENV", "kept", 1);
    fflush(stdout);
    pid_t p;

    if ((p = fork()) == 0) {
        char *av[] = { "first-name", "child", "a b", "", NULL };
        execv(self, av);
        _exit(99);
    }
    wait_report("execve by path", p);

    if ((p = fork()) == 0) {
        char *av[] = { "second-name", "child", NULL };
        execv("/proc/self/exe", av);
        _exit(99);
    }
    wait_report("execve /proc/self/exe", p);

    if ((p = fork()) == 0) {
        char *av[] = { "third-name", "child", "x", NULL };
        syscall(SYS_execveat, AT_FDCWD, self, av, environ, 0);
        _exit(99);
    }
    wait_report("execveat path", p);

    if ((p = fork()) == 0) {
        int fd = open(self, O_RDONLY);
        char *av[] = { "fourth-name", "child", NULL };
        syscall(SYS_execveat, fd, "", av, environ, AT_EMPTY_PATH);
        _exit(99);
    }
    wait_report("execveat fd", p);

    {
        char *av[] = { "spawned-name", "child", "y", NULL };
        if (posix_spawn(&p, self, NULL, NULL, av, environ) != 0) p = -1;
        wait_report("posix_spawn", p);
    }

    if ((p = fork()) == 0) {
        char *av[] = { "sh", "-c", "echo native shell ran; exit 5", NULL };
        execv("/bin/sh", av);
        _exit(99);
    }
    wait_report("native /bin/sh", p);

    /* SIGPIPE is not ignored, here or in programs started from here */
    struct sigaction old;
    sigaction(SIGPIPE, NULL, &old);
    printf("SIGPIPE: %s\n", old.sa_handler == SIG_DFL ? "default" : old.sa_handler == SIG_IGN ? "ignored" : "handled");
    fflush(stdout);
    if ((p = fork()) == 0) {
        char *av[] = { "sh", "-c", "kill -PIPE $$; echo SIGPIPE ignored in the child", NULL };
        execv("/bin/sh", av);
        _exit(99);
    }
    wait_report("sh: kill -PIPE $$", p);

    if ((p = fork()) == 0) {
        char *av[] = { "x", NULL };
        execv("/nonexistent/program", av);
        _exit(42);
    }
    wait_report("missing program", p);
    return 0;
}
