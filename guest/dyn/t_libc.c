/* A dynamically linked glibc program: printf with floats, strtod, qsort, malloc/realloc/free,
 * string functions (glibc's NEON versions), libm. The expected output comes from building
 * the same source for the development host; results are printed so that correctly rounded
 * operations print exactly and libm results with fewer digits. */
#include <fenv.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int cmp_double(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}
static int cmp_str(const void *a, const void *b) { return strcmp(*(char *const *)a, *(char *const *)b); }

struct node { struct node *next; char *key; long count; };

int main(int argc, char **argv) {
    printf("argc %d\n", argc);
    /* printf of floats */
    double vals[] = { 0.0, -0.0, 1.0, -1.5, 3.141592653589793, 1e-300, 1.7976931348623157e308, 123456.789, 0.1, 2.5, 1e21, 5e-324 };
    for (unsigned i = 0; i < sizeof vals / sizeof vals[0]; i++)
        printf("%g | %.17g | %e | %.3f | %10.4f\n", vals[i], vals[i], vals[i], vals[i], vals[i]);
    printf("float %f %g %.9g\n", 1.0f / 3.0f, (double)(2.0f / 7.0f), (double)(float)0.1);
    printf("inf %f %g nan %f\n", INFINITY, -INFINITY, NAN);

    /* strtod and friends */
    const char *nums[] = { "0", "1e10", "-2.5e-3", "3.14159265358979323846264338327950288", "0x1.8p3", "inf", "1e400", "4.9e-324", "123abc", "  -17.25" };
    for (unsigned i = 0; i < sizeof nums / sizeof nums[0]; i++) {
        char *end;
        double d = strtod(nums[i], &end);
        printf("strtod(%s) = %.17g rest '%s'\n", nums[i], d, end);
    }
    printf("strtol %ld %ld %lu\n", strtol("-12345", NULL, 10), strtol("ff", NULL, 16), strtoul("777", NULL, 8));
    printf("atof %.17g\n", atof("2.718281828459045"));

    /* qsort */
    double arr[2000];
    uint64_t s = 88172645463325252ULL;
    for (int i = 0; i < 2000; i++) {
        s ^= s << 13; s ^= s >> 7; s ^= s << 17;
        arr[i] = (double)(int64_t)(s % 2000001) / 1000.0 - 1000.0;
    }
    qsort(arr, 2000, sizeof arr[0], cmp_double);
    double sum = 0;
    for (int i = 0; i < 2000; i++) sum += arr[i] * (i % 7);
    printf("qsort min %.3f max %.3f median %.3f weighted sum %.6f\n", arr[0], arr[1999], arr[1000], sum);
    const char *words[] = { "pear", "apple", "fig", "banana", "kiwi", "cherry", "date", "grape", "lemon", "mango" };
    char *copy[10];
    for (int i = 0; i < 10; i++) copy[i] = strdup(words[i]);
    qsort(copy, 10, sizeof copy[0], cmp_str);
    for (int i = 0; i < 10; i++) printf("%s%c", copy[i], i == 9 ? '\n' : ' ');

    /* malloc: a hash table of word counts, realloc growth */
    struct node *table[64] = { 0 };
    const char *text = "it was the best of times it was the worst of times it was the age of wisdom it was the age of foolishness";
    char *buf = strdup(text);
    for (char *w = strtok(buf, " "); w; w = strtok(NULL, " ")) {
        unsigned h = 0;
        for (char *c = w; *c; c++) h = h * 31 + (unsigned char)*c;
        struct node **p = &table[h % 64];
        while (*p && strcmp((*p)->key, w)) p = &(*p)->next;
        if (!*p) {
            *p = calloc(1, sizeof **p);
            (*p)->key = strdup(w);
        }
        (*p)->count++;
    }
    long total = 0, distinct = 0;
    for (int i = 0; i < 64; i++)
        for (struct node *n = table[i]; n; n = n->next) { total += n->count; distinct++; }
    printf("words %ld distinct %ld\n", total, distinct);
    size_t cap = 1;
    long *v = malloc(cap * sizeof *v);
    for (long i = 0; i < 100000; i++) {
        if ((size_t)i == cap) { cap *= 2; v = realloc(v, cap * sizeof *v); }
        v[i] = i * i;
    }
    long long acc = 0;
    for (long i = 0; i < 100000; i += 997) acc += v[i];
    printf("realloc cap %zu acc %lld\n", cap, acc);
    free(v);
    void *big = malloc(50 << 20); /* mmap'd */
    memset(big, 0x5a, 50 << 20);
    printf("big %d\n", ((unsigned char *)big)[(50 << 20) - 1]);
    free(big);

    /* string functions */
    char line[200];
    snprintf(line, sizeof line, "%s-%05d-%x-%c-%.2f", "snprintf", 42, 0xbeef, 'Z', 9.999);
    printf("%s len %zu\n", line, strlen(line));
    printf("strchr %s strrchr %s strstr %s\n", strchr(line, '-'), strrchr(line, '-'), strstr(line, "beef"));
    printf("memcmp %d %d strncmp %d\n", memcmp("abcd", "abce", 4) < 0, memcmp("same", "same", 4), strncmp("hello", "help", 3));
    char longs[5000];
    for (int i = 0; i < 4999; i++) longs[i] = 'a' + i % 26;
    longs[4999] = 0;
    printf("long strlen %zu memchr %td\n", strlen(longs), (char *)memchr(longs, 'q', 4999) - longs);

    /* libm */
    printf("sqrt %.17g cbrt %.12g\n", sqrt(2.0), cbrt(27.5));
    printf("exp %.12g log %.12g pow %.12g\n", exp(1.5), log(10.0), pow(2.0, 0.5));
    printf("sin %.12g cos %.12g atan2 %.12g\n", sin(1.0), cos(1.0), atan2(1.0, -1.0));
    printf("floor %g ceil %g round %g trunc %g rint %g fmod %g\n", floor(-2.5), ceil(-2.5), round(-2.5), trunc(-2.7), rint(2.5), fmod(10.5, 3.0));
    printf("lrint %ld llround %lld fabs %g hypot %.12g\n", lrint(3.5), llround(-4.5), fabs(-3.25), hypot(3.0, 4.0));
    /* rounding modes and exception flags (FPCR / FPSR) */
    volatile double one = 1.0, three = 3.0, huge = 1e308, zero = 0.0, two5 = 2.5, m15 = -1.5;
    int modes[] = { FE_TONEAREST, FE_UPWARD, FE_DOWNWARD, FE_TOWARDZERO };
    const char *mname[] = { "nearest", "upward", "downward", "towardzero" };
    for (int k = 0; k < 4; k++) {
        fesetround(modes[k]);
        volatile double q = one / three, nq = -one / three;
        printf("%-10s %.17g %.17g rint(2.5)=%g rint(-1.5)=%g lrint(2.5)=%ld\n", mname[k], q, nq, rint(two5), rint(m15), lrint(two5));
    }
    fesetround(FE_TONEAREST);
    feclearexcept(FE_ALL_EXCEPT);
    volatile double r1 = one / three;
    printf("inexact %d overflow %d divbyzero %d invalid %d\n", !!fetestexcept(FE_INEXACT), !!fetestexcept(FE_OVERFLOW), !!fetestexcept(FE_DIVBYZERO), !!fetestexcept(FE_INVALID));
    volatile double r2 = huge * 10.0, r3 = one / zero, r4 = zero / zero;
    printf("inexact %d overflow %d divbyzero %d invalid %d\n", !!fetestexcept(FE_INEXACT), !!fetestexcept(FE_OVERFLOW), !!fetestexcept(FE_DIVBYZERO), !!fetestexcept(FE_INVALID));
    feclearexcept(FE_ALL_EXCEPT);
    printf("cleared %d\n", fetestexcept(FE_ALL_EXCEPT));
    (void)r1; (void)r2; (void)r3; (void)r4;

    float f = 1.0f;
    for (int i = 0; i < 20; i++) f = f * 1.1f + 0.3f;
    printf("float loop %.9g sqrtf %.9g\n", (double)f, (double)sqrtf(f));
    return 3;
}
