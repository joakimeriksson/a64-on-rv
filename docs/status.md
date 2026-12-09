# Status

The milestones reached, what the translator supports and what does not work yet. Back to the [README](../README.md).

The long-term goal is to run the linux-arm64 build of Claude Code (a Bun single-file
executable) on a StarFive VisionFive 2. Milestones 1 (static integer programs), 2
(dynamically linked glibc programs, floating point, Advanced SIMD), 3 (threads, signals,
self-modifying code), 4 (speed: guest registers in host registers, native SIMD, flag
elimination, longer blocks) and 5 (a persistent translation cache) are done: Claude Code
starts, shows its first-run screen and reports "Not logged in" for `-p`, without
credentials.

Works (tested on a VisionFive 2: SiFive U74, Debian, kernel 6.6):

- Static ET_EXEC and static-PIE executables, and dynamically linked programs: the program
  interpreter (`ld-linux-aarch64.so.1`) and the shared libraries come from an AArch64 root
  given with `-L` (for example Debian arm64 packages unpacked without root by
  `scripts/fetch-sysroot.sh`). Tested: Debian bookworm coreutils (`true`, `false`, `echo`,
  `ls -l`, `cat`, `sha256sum`, `wc`, `sort`, `date`, `seq`, `expr`), a C program using
  printf with floats, strtod, qsort, malloc, libm and fenv, and the Claude Code binary's
  `--version` and `--help` (see [Claude Code](usage.md#claude-code)).
- The initial stack and auxv like Linux/arm64 (AT_PHDR, AT_PHENT, AT_PHNUM, AT_PAGESZ,
  AT_BASE, AT_ENTRY, AT_RANDOM, AT_PLATFORM "aarch64", AT_EXECFN, AT_HWCAP = FP, ASIMD,
  AES, PMULL, SHA1, SHA2, CRC32, CPUID, SHA3, SHA512, AT_HWCAP2 = 0, uid/gid, AT_CLKTCK,
  AT_SECURE).
- The A64 integer instruction set: data processing (immediate, shifted and extended register,
  with carry, bitmask immediates, bitfield, EXTR, conditional select/compare, CLZ/CLS/RBIT/
  REV*, shifts, multiply, divide, CRC32/CRC32C), all branches, SVC, BRK, the hint space (NOP,
  PAC and BTI hints), barriers, loads and stores of all sizes and addressing modes, pairs,
  LDXR/STXR/LDAXR/STLXR, LDAR/STLR, PRFM, DC ZVA.
- Floating point: the scalar instructions (arithmetic, fused multiply-add, sqrt, min/max,
  rounding, conversions, compares, conditional select/compare, immediates) with A64
  semantics, including NaN propagation. FPCR's rounding mode is applied; FPSR's cumulative
  exception flags work (glibc's fenv functions).
- Advanced SIMD: loads/stores of single and multiple structures (LD1-LD4, ST1-ST4, LD1R,
  post-index), the integer and floating-point three-same, three-different, two-register,
  across-lanes, pairwise, shift-immediate, by-element, permute, EXT, TBL/TBX, copy and
  modified-immediate groups, vector and scalar forms.
- The cryptographic extension: AESE/AESD/AESMC/AESIMC (in constant time), PMULL/PMULL2,
  SHA1*, SHA256*, SHA512*, EOR3/BCAX/RAX1/XAR.
- System registers: TPIDR_EL0, NZCV, FPCR, FPSR, CNTVCT_EL0, CNTFRQ_EL0, DCZID_EL0,
  CTR_EL0, DIT/SSBS, and the ID registers Linux lets user space read (MIDR_EL1,
  ID_AA64ISAR0_EL1, ID_AA64PFR0_EL1, ...), consistent with HWCAP.
- seccomp filters (emulated: see [Design](design.md#design)), so programs that sandbox
  themselves run ([OpenAI's Codex CLI](usage.md#openais-codex-cli)).
- Threads: one host thread per guest thread (glibc pthreads: mutexes, condition variables,
  atomics, TLS, joins, detached threads).
- Signals: guest handlers run with the arm64 signal frame (`rt_sigframe` with sigcontext and
  fpsimd_context), SA_SIGINFO, SA_RESTART, SA_ONSTACK/sigaltstack, SA_NODEFER,
  SA_RESETHAND, per-thread masks, rt_sigsuspend/rt_sigpending/rt_sigtimedwait,
  rt_sigreturn; faults (SIGSEGV, SIGBUS, ...) are delivered with the faulting guest PC;
  asynchronous signals interrupt running translated code at the next loop back-edge, and a
  system call about to start returns EINTR instead of blocking (delivery takes well under
  1 ms, `t_siglat`); the guest inherits the signal dispositions the translator was started
  with (not Rust's ignored SIGPIPE).
- Self-modifying code: guest code that writes code (RWX memory, W^X with mprotect, code
  patching code in the same page) runs the new code; IC IVAU is honoured.
- System calls pass through, with the arm64/riscv64 differences converted (see the system
  call table in [Design](design.md#design)).
- An instruction the translator does not handle stops the program with its address and
  encoding (exit status 132); a guest memory fault is reported with the guest PC (status
  128 + signal).

Does not work yet:

- vfork-style clone runs as a fork (posix_spawn's error reporting through shared memory is
  lost).
- Real-time signals are not queued (one pending instance per signal per thread).
- A guest thread's host stack and the host thread's own bookkeeping are not reclaimed when
  it exits (2 MiB per thread).
- Code written through a second mapping of the same memory (a memfd mapped twice) is not
  noticed.
- Instructions HWCAP does not advertise: LSE atomics, LDXP/STXP, SVE, SME, SM3/SM4, dot
  product, half-precision arithmetic, FRECPE/FRSQRTE and other estimates, pointer
  authentication (other than the hint-space forms), MTE.
- seccomp: filters apply to the whole process (as with TSYNC), no user-notification
  listeners, and a native program cannot be executed while a filter is installed.
- FPCR.FZ, FPCR.DN and FPCR.AH are ignored; FPSR.IDC is never set.
- Speed: 2-3.5x slower than the same C compiled natively (see
  [Performance](design.md#performance)). The first run of a big program is dominated by
  translation; later runs take their translations from the persistent cache.
