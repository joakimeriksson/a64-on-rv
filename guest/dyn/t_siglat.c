/* How quickly signals reach a translated program: a thread spinning in a loop, a thread
 * blocked in read(), a thread sleeping in a loop of nanosleep calls (signals sent at
 * random moments), and a busy child killed by a signal it does not handle. Each must take
 * well under 100 ms; the latencies are printed to stderr. */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static uint64_t now_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000 + (uint64_t)ts.tv_nsec / 1000;
}

static volatile uint64_t sent_at, got_at;
static volatile int got;
static void on_usr1(int sig) {
    (void)sig;
    got_at = now_us();
    got = 1;
}

static volatile int mode; /* 0 spin, 1 read, 2 sleep loop, -1 stop */
static int pipefd[2];

static void *sender(void *arg) {
    (void)arg;
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGUSR1);
    pthread_sigmask(SIG_BLOCK, &s, NULL); /* the kernel picks the main thread */
    return NULL;
}

static uint64_t max_lat;
static int send_and_wait(void) {
    got = 0;
    sent_at = now_us();
    kill(getpid(), SIGUSR1);
    while (!got) {
        if (now_us() - sent_at > 5000000) return -1;
        usleep(200);
    }
    uint64_t lat = got_at - sent_at;
    if (lat > max_lat) max_lat = lat;
    return 0;
}

struct job {
    int kind, n;
    int fails;
};

static void *signaller(void *arg) {
    struct job *j = arg;
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGUSR1);
    pthread_sigmask(SIG_BLOCK, &s, NULL);
    unsigned seed = 12345;
    for (int i = 0; i < j->n; i++) {
        usleep(j->kind == 2 ? 1000 + rand_r(&seed) % 4000 : 20000);
        if (send_and_wait()) j->fails++;
    }
    mode = -1;
    if (j->kind == 1) {
        /* wake the reader for good */
        if (write(pipefd[1], "x", 1) != 1) j->fails++;
    }
    return NULL;
}

static void run(const char *name, int kind, int n) {
    struct sigaction sa = { 0 };
    sa.sa_handler = on_usr1; /* no SA_RESTART: a blocked read returns EINTR */
    sigaction(SIGUSR1, &sa, NULL);
    struct job j = { kind, n, 0 };
    max_lat = 0;
    mode = kind;
    pthread_t t;
    pthread_create(&t, NULL, signaller, &j);
    volatile uint64_t spin = 0;
    char c;
    while (mode != -1) {
        if (kind == 0) {
            for (int i = 0; i < 1000; i++) spin += i;
        } else if (kind == 1) {
            if (read(pipefd[0], &c, 1) < 0 && errno != EINTR) break;
        } else {
            struct timespec ts = { 0, 200000000 };
            nanosleep(&ts, NULL);
        }
    }
    pthread_join(t, NULL);
    fprintf(stderr, "%s: max latency %llu us\n", name, (unsigned long long)max_lat);
    printf("%s: %s\n", name, j.fails == 0 && max_lat < 100000 ? "ok" : "SLOW");
    fflush(stdout);
}

int main(void) {
    (void)sender;
    if (pipe(pipefd)) return 1;
    run("busy loop", 0, 20);
    run("blocked read", 1, 20);
    run("sleep loop", 2, 100);

    /* a busy child, killed by a signal it does not handle */
    uint64_t worst = 0;
    int ok = 1;
    for (int i = 0; i < 5; i++) {
        pid_t p = fork();
        if (p == 0) {
            signal(SIGUSR1, SIG_DFL);
            volatile uint64_t x = 0;
            for (;;) x++;
        }
        usleep(50000);
        uint64_t t0 = now_us();
        kill(p, SIGUSR1);
        int st;
        waitpid(p, &st, 0);
        uint64_t lat = now_us() - t0;
        if (lat > worst) worst = lat;
        if (!WIFSIGNALED(st) || WTERMSIG(st) != SIGUSR1) ok = 0;
    }
    fprintf(stderr, "default action: max latency %llu us\n", (unsigned long long)worst);
    printf("default action: %s\n", ok && worst < 100000 ? "ok" : "SLOW");
    return 0;
}
