/* pthreads under the translator: mutexes, condition variables, atomics (LDXR/STXR and
 * LDAXR/STLXR loops: built with -mno-outline-atomics and no LSE), thread-local storage,
 * many threads, pthread_exit/join, detached threads, barriers. Output is deterministic. */
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define NT 8
#define ITERS 20000

static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static long counter;
static atomic_long acounter;
static atomic_int acas;
static _Atomic unsigned char abyte;
static __thread long tls_value = 7;
static __thread char tls_buf[64];

static void *mutex_worker(void *arg) {
    long id = (long)arg;
    for (int i = 0; i < ITERS; i++) {
        pthread_mutex_lock(&mu);
        counter += id + 1;
        pthread_mutex_unlock(&mu);
    }
    return (void *)(id * 100);
}

static void *atomic_worker(void *arg) {
    long id = (long)arg;
    for (int i = 0; i < ITERS; i++) {
        atomic_fetch_add_explicit(&acounter, 2, memory_order_relaxed);
        int old = atomic_load(&acas), want;
        do {
            want = old + (int)id;
        } while (!atomic_compare_exchange_weak(&acas, &old, want));
        atomic_fetch_add(&abyte, 1);
    }
    return NULL;
}

static void *tls_worker(void *arg) {
    long id = (long)arg;
    tls_value += id * 1000;
    snprintf(tls_buf, sizeof tls_buf, "thread-%ld", id);
    usleep(1000 * (NT - id));
    long ok = tls_value == 7 + id * 1000 && strcmp(tls_buf, "thread-") > 0;
    char expect[64];
    snprintf(expect, sizeof expect, "thread-%ld", id);
    ok = ok && strcmp(tls_buf, expect) == 0;
    return (void *)ok;
}

/* bounded queue with two condition variables */
#define QN 16
static int queue[QN], qhead, qtail, qcount;
static pthread_mutex_t qmu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t notfull = PTHREAD_COND_INITIALIZER, notempty = PTHREAD_COND_INITIALIZER;

static void *producer(void *arg) {
    long base = (long)arg;
    for (int i = 1; i <= 2000; i++) {
        pthread_mutex_lock(&qmu);
        while (qcount == QN) pthread_cond_wait(&notfull, &qmu);
        queue[qtail] = (int)(base + i);
        qtail = (qtail + 1) % QN;
        qcount++;
        pthread_cond_signal(&notempty);
        pthread_mutex_unlock(&qmu);
    }
    return NULL;
}

static void *consumer(void *arg) {
    long *sum = arg;
    for (int i = 0; i < 2000; i++) {
        pthread_mutex_lock(&qmu);
        while (qcount == 0) pthread_cond_wait(&notempty, &qmu);
        *sum += queue[qhead];
        qhead = (qhead + 1) % QN;
        qcount--;
        pthread_cond_signal(&notfull);
        pthread_mutex_unlock(&qmu);
    }
    return NULL;
}

static atomic_int many_done;
static void *tiny(void *arg) {
    atomic_fetch_add(&many_done, 1);
    if ((long)arg % 3 == 0) pthread_exit((void *)((long)arg * 2));
    return (void *)((long)arg * 2);
}

/* a barrier from a mutex and a condition variable (macOS has no pthread_barrier_t) */
typedef struct { pthread_mutex_t m; pthread_cond_t c; int n, count, gen; } barrier_t;
static barrier_t barrier = { PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, NT, 0, 0 };
static void barrier_wait(barrier_t *b) {
    pthread_mutex_lock(&b->m);
    int gen = b->gen;
    if (++b->count == b->n) {
        b->count = 0;
        b->gen++;
        pthread_cond_broadcast(&b->c);
    } else {
        while (gen == b->gen) pthread_cond_wait(&b->c, &b->m);
    }
    pthread_mutex_unlock(&b->m);
}
static atomic_int phase_count[3];
static void *barrier_worker(void *arg) {
    (void)arg;
    for (int p = 0; p < 3; p++) {
        atomic_fetch_add(&phase_count[p], 1);
        barrier_wait(&barrier);
        if (atomic_load(&phase_count[p]) != NT) return (void *)0;
    }
    return (void *)1;
}

static atomic_int detached_ran;
static void *detached(void *arg) {
    (void)arg;
    atomic_fetch_add(&detached_ran, 1);
    return NULL;
}

int main(void) {
    pthread_t t[64];
    void *ret;
    long rsum = 0;

    for (long i = 0; i < NT; i++) pthread_create(&t[i], NULL, mutex_worker, (void *)i);
    for (int i = 0; i < NT; i++) {
        pthread_join(t[i], &ret);
        rsum += (long)ret;
    }
    printf("mutex counter %ld (expected %ld), join values %ld\n", counter, (long)ITERS * NT * (NT + 1) / 2, rsum);

    for (long i = 0; i < NT; i++) pthread_create(&t[i], NULL, atomic_worker, (void *)i);
    for (int i = 0; i < NT; i++) pthread_join(t[i], NULL);
    printf("atomic add %ld cas %d byte %d\n", atomic_load(&acounter), atomic_load(&acas), (int)atomic_load(&abyte));

    long ok = 0;
    for (long i = 0; i < NT; i++) pthread_create(&t[i], NULL, tls_worker, (void *)i);
    for (int i = 0; i < NT; i++) {
        pthread_join(t[i], &ret);
        ok += (long)ret;
    }
    printf("tls ok %ld of %d, main tls %ld\n", ok, NT, tls_value);

    long sums[2] = { 0, 0 };
    pthread_t p1, p2, c1, c2;
    pthread_create(&p1, NULL, producer, (void *)0);
    pthread_create(&p2, NULL, producer, (void *)100000);
    pthread_create(&c1, NULL, consumer, &sums[0]);
    pthread_create(&c2, NULL, consumer, &sums[1]);
    pthread_join(p1, NULL);
    pthread_join(p2, NULL);
    pthread_join(c1, NULL);
    pthread_join(c2, NULL);
    printf("condvar queue total %ld\n", sums[0] + sums[1]);

    long jsum = 0;
    for (long i = 0; i < 64; i++) {
        if (pthread_create(&t[i], NULL, tiny, (void *)i) != 0) {
            printf("create %ld failed\n", i);
            return 1;
        }
    }
    for (int i = 0; i < 64; i++) {
        pthread_join(t[i], &ret);
        jsum += (long)ret;
    }
    printf("64 threads done %d join sum %ld\n", atomic_load(&many_done), jsum);

    long bok = 0;
    for (long i = 0; i < NT; i++) pthread_create(&t[i], NULL, barrier_worker, (void *)i);
    for (int i = 0; i < NT; i++) {
        pthread_join(t[i], &ret);
        bok += (long)ret;
    }
    printf("barrier ok %ld\n", bok);

    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    for (int i = 0; i < 4; i++) {
        pthread_t d;
        pthread_create(&d, &attr, detached, NULL);
    }
    for (int i = 0; i < 200 && atomic_load(&detached_ran) < 4; i++) usleep(5000);
    printf("detached ran %d\n", atomic_load(&detached_ran));
    return 0;
}
