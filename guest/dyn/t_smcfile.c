/* Self-modifying code in a program's own (file-backed) text, as cached by the persistent
 * translation cache: the function is called through a direct branch (pre-linked in cached
 * code), then rewritten in place after mprotect, then called again. Run twice with the same
 * cache: the second run executes cached code and must see the new instruction too. */
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>

asm(".text\n.p2align 4\n.global patch_me\npatch_me:\n mov w0, #1\n ret\n");
extern int patch_me(void);

__attribute__((noinline)) static int caller(void) { return patch_me() * 10; }

int main(void) {
    int sum = 0;
    for (int i = 0; i < 1000; i++) sum += caller();
    printf("%d %d\n", caller(), sum);
    uintptr_t page = (uintptr_t)patch_me & ~(uintptr_t)4095;
    if (mprotect((void *)page, 4096, PROT_READ | PROT_WRITE | PROT_EXEC)) {
        printf("mprotect failed\n");
        return 1;
    }
    *(volatile uint32_t *)patch_me = 0x52800040; /* mov w0, #2 */
    asm volatile("dc cvau, %0\n dsb ish\n ic ivau, %0\n dsb ish\n isb\n" : : "r"(patch_me) : "memory");
    printf("%d\n", caller());
    mprotect((void *)page, 4096, PROT_READ | PROT_EXEC);
    sum = 0;
    for (int i = 0; i < 1000; i++) sum += caller();
    printf("%d %d\n", caller(), sum);
    return 0;
}
