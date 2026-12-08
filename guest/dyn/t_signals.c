/* Signals under the translator: handlers with siginfo, raise, a timer, SIGSEGV recovered
 * with siglongjmp, the signal mask, sigaltstack, SA_RESTART on an interrupted read,
 * thread-directed signals, SA_RESETHAND. Output is deterministic. */
#include <errno.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <unistd.h>

static volatile sig_atomic_t got_usr1, got_alrm, last_signo;
static void on_usr1(int sig, siginfo_t *info, void *uc) {
    (void)uc;
    got_usr1++;
    last_signo = info->si_signo;
    (void)sig;
}

static void on_alrm(int sig) {
    (void)sig;
    got_alrm++;
}

static sigjmp_buf jb;
static volatile void *fault_addr;
static void on_segv(int sig, siginfo_t *info, void *uc) {
    (void)sig;
    (void)uc;
    fault_addr = info->si_addr;
    siglongjmp(jb, 1);
}

static char altstack[65536];
static volatile int on_alt;
static void on_usr2(int sig) {
    (void)sig;
    char local;
    on_alt = (uintptr_t)&local >= (uintptr_t)altstack && (uintptr_t)&local < (uintptr_t)altstack + sizeof altstack;
}

static int pipefd[2];
static void on_alrm_write(int sig) {
    (void)sig;
    char c = 'x';
    write(pipefd[1], &c, 1);
}

static volatile pthread_t handler_thread;
static void on_usr1_thread(int sig) {
    (void)sig;
    handler_thread = pthread_self();
}
static atomic_int worker_ready, worker_stop;
static void *spin_worker(void *arg) {
    (void)arg;
    atomic_store(&worker_ready, 1);
    volatile unsigned long n = 0;
    while (!atomic_load(&worker_stop)) n++;
    return NULL;
}

static volatile int resethand_count;
static void on_resethand(int sig) {
    (void)sig;
    resethand_count++;
}

int main(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);

    /* raise with SA_SIGINFO */
    sa.sa_sigaction = on_usr1;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGUSR1, &sa, NULL);
    raise(SIGUSR1);
    raise(SIGUSR1);
    printf("usr1 handled %d signo ok %d\n", (int)got_usr1, last_signo == SIGUSR1);

    /* blocked signal stays pending until unblocked */
    sigset_t set, old, pend;
    sigemptyset(&set);
    sigaddset(&set, SIGUSR1);
    sigprocmask(SIG_BLOCK, &set, &old);
    raise(SIGUSR1);
    sigpending(&pend);
    printf("blocked: handled %d pending %d\n", (int)got_usr1, sigismember(&pend, SIGUSR1));
    sigprocmask(SIG_SETMASK, &old, NULL);
    printf("unblocked: handled %d\n", (int)got_usr1);

    /* interval timer and sigsuspend */
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alrm;
    sigaction(SIGALRM, &sa, NULL);
    struct itimerval it = { { 0, 20000 }, { 0, 20000 } };
    setitimer(ITIMER_REAL, &it, NULL);
    sigset_t none;
    sigemptyset(&none);
    while (got_alrm < 5) sigsuspend(&none);
    struct itimerval off = { { 0, 0 }, { 0, 0 } };
    setitimer(ITIMER_REAL, &off, NULL);
    printf("timer ticks >= 5: %d\n", got_alrm >= 5);

    /* a timer interrupting a busy loop (asynchronous delivery in translated code) */
    got_alrm = 0;
    struct itimerval once = { { 0, 0 }, { 0, 30000 } };
    setitimer(ITIMER_REAL, &once, NULL);
    volatile unsigned long spins = 0;
    while (!got_alrm) spins++;
    printf("busy loop interrupted: %d\n", (int)got_alrm);

    /* SIGSEGV recovered with siglongjmp, three times; the mask is restored each time */
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_segv;
    sa.sa_flags = SA_SIGINFO;
    sigaction(SIGSEGV, &sa, NULL);
    int recovered = 0;
    for (int i = 0; i < 3; i++) {
        if (sigsetjmp(jb, 1) == 0) {
            *(volatile int *)(uintptr_t)(0x10 + i * 8) = 1;
            printf("no fault?\n");
        } else {
            recovered++;
        }
    }
    sigprocmask(SIG_SETMASK, NULL, &old);
    printf("segv recovered %d, last address %#lx, segv blocked after %d\n", recovered, (unsigned long)(uintptr_t)fault_addr,
           sigismember(&old, SIGSEGV));

    /* sigaltstack */
    stack_t ss = { .ss_sp = altstack, .ss_size = sizeof altstack, .ss_flags = 0 };
    sigaltstack(&ss, NULL);
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr2;
    sa.sa_flags = SA_ONSTACK;
    sigaction(SIGUSR2, &sa, NULL);
    raise(SIGUSR2);
    printf("handler on alternate stack: %d\n", (int)on_alt);

    /* SA_RESTART: a read interrupted by a signal is restarted and gets the byte the
     * handler wrote; without SA_RESTART it fails with EINTR */
    pipe(pipefd);
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_alrm_write;
    sa.sa_flags = SA_RESTART;
    sigaction(SIGALRM, &sa, NULL);
    setitimer(ITIMER_REAL, &once, NULL);
    char c = 0;
    ssize_t n = read(pipefd[0], &c, 1);
    printf("restarted read: %zd '%c'\n", n, c);
    sa.sa_flags = 0;
    sa.sa_handler = on_alrm;
    sigaction(SIGALRM, &sa, NULL);
    setitimer(ITIMER_REAL, &once, NULL);
    n = read(pipefd[0], &c, 1);
    printf("interrupted read: %zd %s\n", n, n < 0 && errno == EINTR ? "EINTR" : "?");

    /* a signal sent to one thread runs there */
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_usr1_thread;
    sigaction(SIGUSR1, &sa, NULL);
    pthread_t w;
    pthread_create(&w, NULL, spin_worker, NULL);
    while (!atomic_load(&worker_ready)) usleep(1000);
    pthread_kill(w, SIGUSR1);
    for (int i = 0; i < 500 && !handler_thread; i++) usleep(2000);
    printf("thread-directed signal ran in the target thread: %d\n", pthread_equal(handler_thread, w) != 0);
    atomic_store(&worker_stop, 1);
    pthread_join(w, NULL);

    /* SA_RESETHAND: the second signal gets the default action (ignored for SIGCHLD) */
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_resethand;
    sa.sa_flags = SA_RESETHAND;
    sigaction(SIGCHLD, &sa, NULL);
    raise(SIGCHLD);
    raise(SIGCHLD);
    printf("resethand count %d\n", (int)resethand_count);
    return 0;
}
