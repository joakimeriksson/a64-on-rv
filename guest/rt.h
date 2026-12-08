/* Minimal runtime for the guest test programs. The same test sources build two ways:
 *  - for AArch64 Linux, freestanding (rt_linux.c: _start, raw system calls), run under a64rv;
 *  - for the development host (rt_host.c, on top of libc), to produce the expected output.
 * Tests must not depend on the signedness of plain char (signed on macOS, unsigned on
 * AArch64 Linux): use explicit signed/unsigned types. */
#ifndef RT_H
#define RT_H

typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
typedef unsigned long long u64;
typedef signed char i8;
typedef short i16;
typedef int i32;
typedef long long i64;
typedef unsigned long usize;

int test_main(int argc, char **argv, char **envp);

long rt_write(int fd, const void *buf, usize len);
void rt_exit(int code) __attribute__((noreturn));

void print(const char *s);
void print_u64(u64 v);
void print_i64(i64 v);
void print_hex(u64 v);
/* "name value\n" helpers */
void put_u(const char *name, u64 v);
void put_i(const char *name, i64 v);
void put_x(const char *name, u64 v);

usize rt_strlen(const char *s);
int rt_strcmp(const char *a, const char *b);

/* Keep a value opaque to the optimizer. */
#define OPAQUE(x) ({ __auto_type _v = (x); __asm__ volatile("" : "+r"(_v)); _v; })

#endif
