/* A guest memory fault is reported with the guest PC. */
#include "rt.h"
int test_main(int argc, char **argv, char **envp) {
    (void)argc; (void)argv; (void)envp;
    print("before\n");
    *(volatile u64 *)OPAQUE((u64 *)16) = 1;
    print("after (should not be printed)\n");
    return 0;
}
