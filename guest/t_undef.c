/* An instruction the translator does not handle (SVE) must stop the program with
 * a clear message, not run as something else. */
#include "rt.h"
int test_main(int argc, char **argv, char **envp) {
    (void)argc; (void)argv; (void)envp;
    print("before\n");
    __asm__ volatile(".inst 0x2518e3e0"); /* ptrue p0.b (SVE, never advertised) */
    print("after (should not be printed)\n");
    return 0;
}
