/* Host build of the runtime (libc), used to produce the expected output of a test. */
#include "rt.h"
#include <unistd.h>
#include <stdlib.h>

long rt_write(int fd, const void *buf, usize len) { return write(fd, buf, len); }
void rt_exit(int code) { exit(code); }
int main(int argc, char **argv, char **envp) { return test_main(argc, argv, envp); }
