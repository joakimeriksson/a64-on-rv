# Design and performance

How the translator works and what was measured. Back to the [README](../README.md).

A user-mode binary translator that runs AArch64 (ARM64) Linux programs on RISC-V 64 Linux.
There is no ARM64 kernel and no full-system emulation: the program's AArch64 code is
translated to RISC-V code at run time, block by block, and its system calls go to the host
RISC-V Linux kernel. Both architectures use the asm-generic system call table and mostly the
same structure layouts, so most system calls pass through unchanged.

## Design

**Address space.** Guest addresses are host addresses: the guest image, libraries, stack,
heap and mmaps live in the translator's own address space, and guest pointers are passed
straight to the kernel. The translator is linked at 0x70000000 (below 2 GiB because musl's
libc.a is built for the medlow code model) and keeps out of the usual AArch64 load addresses.
PIE programs and the dynamic linker are placed where the kernel's mmap puts them. Segments
are mapped from the file (private), or copied when a segment shares a page with the previous
one. The guest stack is a MAP_GROWSDOWN mapping, so it has the kernel's guard gap below it.
RISC-V Sv39 gives 256 GiB of user address space, less than arm64's 256 TiB.

**Translation.** `src/a64/decode.rs` decodes an instruction word into an `Inst`.
`src/translate.rs` translates a block (up to 128 instructions, ending at an unconditional or
indirect branch, SVC, BRK or an undefined instruction; a conditional branch leaves through an
exit stub when taken and the block goes on) into one host function
`extern "C" fn(state: *mut CpuState, block_pc: u64) -> exit_reason`, entered through a
trampoline (below). `src/rv/asm.rs` encodes RV64IMAFD + Zba + Zbb.

**State and registers.** `CpuState` (`src/state.rs`) holds X0-X30, SP, PC, the flags, TPIDR_EL0,
FPCR/FPSR, the exclusive monitor, V0-V31, the interpreter's address and a table of SIMD
constants. Translated code keeps the state pointer in a0 and the block's guest PC in a1.
Twelve guest registers live in host registers in all translated code: SP, X0-X4, X9, X19,
X20, X26, X29 and X30 in s0-s11 (chosen by how often Claude Code's code uses them), so
chained blocks pass them along; the others are loaded into temporaries (t0-t6, a2, a3,
ft0-ft3) and stored back. Results are computed straight into the mapped registers. The entry
trampoline (generated at start-up into the code cache, `translate::emit_trampoline`) saves the
host's callee-saved registers, loads the mapped registers and flags from `CpuState`, calls the
block, and stores them back when translated code returns, so `CpuState` is complete whenever
the runtime looks at it. A call to the SIMD/FP interpreter stores the mapped registers it can
read (all of them for a load or store, which may fault) and reloads the one it can write.

**Register cache.** Within a block, the other guest registers are also kept in the
temporaries between instructions: a value loaded from or stored to `CpuState` stays in its
temporary until the temporary is needed for something else (free temporaries are handed out
first). Writes still go to `CpuState` (write-through), so it stays complete for faults,
signals and the interpreter; the cache only saves loads. An entry an instruction makes is
kept only if the RISC-V code it emitted does not write that temporary afterwards, call out,
or bind a label a path skipping the entry could join at (`Tr::begin_unit`/`end_unit`).
`tests/diff_native.rs` (`diff_sequences`) checks random instruction sequences against the
CPU.

**Flags.** N, Z, C and V are 0/1 values in a4-a7 (kept in `CpuState` around interpreter
calls). A backward liveness pass over the block, per flag, decides which flags each
flag-setting instruction computes; at a block exit the flags live are those the code at the
target reads before writing them, found by a short scan of the target's code (in the
block's own pages, following direct branches; calls and returns end the flags' lifetime, as
AAPCS64 keeps none across them; not for guest-writable code, whose targets may change). A
CMP/SUBS/TST whose flags only feed a B.cond (possibly with one independent ALU instruction
in between) becomes a single RISC-V compare-and-branch.

**Floating point and SIMD.** Common scalar FP instructions are translated to RISC-V F/D
instructions with the dynamic rounding mode. A RISC-V operation that produces a NaN always
gives the canonical NaN, while A64 propagates an input NaN's payload; so when the result is a
NaN, the translated code calls the interpreter to redo the instruction (two extra
instructions on the normal path). Float-to-integer conversions fix up NaN (A64 gives 0).
The Advanced SIMD instructions programs use most (integer arithmetic and compares, min/max,
pairwise and across-lane reductions, CNT, REV, narrowing and widening, shifts, permutes, EXT,
TBL/TBX, LD1/ST1 single and multiple, ...: `src/vtrans.rs`) are translated to scalar code on
the two 64-bit halves of a register (SWAR with Zbb: `orc.b` finds zero bytes, min/max and
`rev8` do lanes and byte order); on `claude -p hello` this leaves 0.46 million of 7.2
million SIMD instructions to the interpreter. Everything else in the SIMD/FP space goes to
an interpreter written in Rust (`src/a64/simd.rs`, A64 semantics, lane by lane): the
translated code calls it through a function pointer in `CpuState` with the instruction
word, saving its own a1 and ra on the host stack. Vector registers live in `CpuState`. MSR FPCR sets the host `frm`; FPSR's
exception bits are the host `fflags` (bit order reversed), the others (QC) are kept in the
state.

**Position independence.** Translated code contains no absolute addresses. Guest addresses it
needs (branch targets, link values, ADR/ADRP results, literal addresses) are a1 plus a
constant, and the constant depends only on the instruction bytes, their offset in the block
and the block's offset within its 4 KiB page; helpers are reached through the state. So a
block's translation is a pure function of the module bytes and the module-relative address,
which is what an ahead-of-time translation cache keyed by file hash needs.

**Modules.** Every file-backed executable mapping (the program, ld.so, each library mmap'd by
ld.so with PROT_EXEC) is recorded as a module: path, address range and file offset, and its
file's identity for the persistent cache. Each translated block records its module file,
its file offset, its exit stubs and the guest bytes the translation read. `--stats` lists
blocks per module.

**Persistent translation cache** (`src/linux/tcache.rs`). A block's translation depends only
on the module's bytes and the block's file offset (see Position independence), so it can be
reused by any process that maps the same file. Cache files live in
`$A64RV_CACHE/<translator version>/<file name>-<file key>/`; the translator version is a hash
of the translator's sources (`build.rs`), the file key a hash of the module file's size,
modification and status-change times, inode, device and first 4 KiB. A cache file is a
header (magic, versions, key, checksum of header and directory), a directory of segments,
and segments of up to 256 KiB of code: block records (file offset, code, instruction map,
exit stubs, the range of guest bytes the translation read), the maps, the stub lists and
the code. Direct branches between blocks of the same segment are saved linked
(PC-relative), so cached code runs chained. A run maps a module file's cache files into
the code cache's address range (private, writable, executable), checks a segment's
checksum when the dispatcher first looks up one of its blocks (pre-linked jumps never leave
a segment, so unchecked or damaged code never runs), and registers a block with the code
cache when it is looked up, without copying it; the signal handler maps a host address in
a cache file back to the guest instruction through the file's own tables. A cached block
is used only where the bytes it was translated from belong to the same module and are
executable and not writable, as when it was saved; a translation that read outside them,
or guest-writable code, is never saved. When part of a module is unmapped or made
writable, the pre-linked jumps into it are unlinked. At exit (and before an execve) the new
blocks are written as a new file: complete in a temporary file, then renamed, so readers
never see a partial file and concurrent writers do not interfere; a damaged file fails its
checksums. A module with more than 8 files has all but its largest merged; the least
recently used files go when the cache is over `A64RV_CACHE_MAX`.

**Code cache, dispatch and chaining.** Blocks are appended to one 1 GiB RWX mapping
(reserved, not committed) and never moved or reused, so a thread can finish a block after
it was invalidated. A hash map gives guest PC -> block, a page index gives guest page ->
blocks, and an append-only, lock-free block index gives host address -> guest instruction
(for fault handling). A direct branch leaves its block through a stub; once the target is
translated, the dispatcher links the stub by rewriting one word (`j target`, or a jump to a
far `auipc; jalr` pair written first), so other harts see either the old or the new path.
Unchained, a stub returns to the dispatcher. Backward-branch stubs and indirect branches
test `CpuState::interrupt` first. Indirect branches (BR, BLR, RET) look the target up in the
thread's 65536-entry table inline and jump there, or return to the dispatcher. A new block
is flushed from the writing hart's instruction cache with one `riscv_flush_icache` (local,
which also marks the other harts stale for the kernel) before it runs; a thread executes
`fence.i` before running code it got from the dispatcher when another thread wrote code
since its last fence. Links are not flushed: a hart that still fetches the unlinked stub
takes the slower, equally correct path, and fences when it comes back through it. Code is
fetched only from guest ranges mapped executable; those ranges are mapped without host
execute permission. Blocks run through the entry trampoline, which records the host stack
pointer, so a signal handler can abandon a block (its abandon paths store the mapped
registers from a fault in translated code, or skip them for a fault in a helper). The
dispatcher reads the time CSR only for `--stats`: on the U74 it traps to the firmware.

**Threads.** `clone` with CLONE_VM starts a host thread (Rust's `std::thread`, so the host
libc knows it is multithreaded) with a copy of the parent's guest state; it writes the tid
for CLONE_PARENT_SETTID/CLONE_CHILD_SETTID, points the kernel's clear-child-tid at the
guest's word for CLONE_CHILD_CLEARTID (so pthread_join's futex wake comes from the kernel)
and sets TPIDR_EL0 for CLONE_SETTLS. Futexes and the robust list pass through. Shared runtime
state (code cache, executable ranges, modules, brk) is behind one lock that is never held
while the runtime writes guest memory. Each thread has its own state, lookup table,
translation buffers and signal state.

**Signals** (`src/linux/signal.rs`). The guest's sigactions are a lock-free table; the host
handler is installed for every signal the guest handles, plus the fault signals. The host
handler never runs guest code: an asynchronous signal is recorded in the thread (siginfo
kept) and `CpuState::interrupt` set, so translated code leaves at its next back-edge or
indirect branch and the dispatcher delivers it. A fault in translated code is mapped to the
guest instruction through the block index; the handler redirects the host context to
the trampoline's abandon path, and the signal is delivered with that PC (guest registers
are in `CpuState` or in the mapped host registers at instruction boundaries; dead flags are
not, which is safe since they are not read). Delivery builds the Linux/arm64 `rt_sigframe` on the guest stack or the alternate
stack: siginfo, ucontext with sigcontext (x0-x30, sp, pc, pstate) and an fpsimd_context
(FPSR, FPCR, V0-V31), and a frame record; the handler returns through the guest's
sa_restorer or a small `rt_sigreturn` trampoline page. The guest mask is mirrored into the
host mask (minus the fault signals), so the kernel routes process signals as it would
natively. A system call interrupted with EINTR is restarted after the handler if it asked for
SA_RESTART. System calls go through `a64rv_safe_syscall`, which does not start the call when
a signal is pending, and the handler moves a thread that is past that check but before the
`ecall` to a path that returns EINTR, so a signal never waits for a blocking call to end.
The dispositions the process was started with are recorded before Rust's runtime starts
(it ignores SIGPIPE) and are what the guest and the programs it executes inherit.

**Self-modifying code.** Pages of guest-writable executable memory (RWX) that code was
translated from are made read-only on the host. A guest write there faults; the handler
drops that page's translations (unlinking stubs that jump into them, interrupting every
thread so it refreshes its lookup table), makes the page writable again and lets the store
retry. A system call that fails with EFAULT writing into such a page is retried after
unprotecting. mprotect/munmap/mmap over executable ranges drop translations (mprotect that
keeps code executable and read-only keeps them), and IC IVAU drops the translations of its
cache line.

**Cryptographic extension** (`src/a64/crypto.rs`, interpreted). The hardware instructions
take the same time for any data, and TLS relies on it, so the emulation does too: no table
lookups and no branches on data. SubBytes computes the S-box as the GF(2^8) inverse (x^254 by
an addition chain: 4 multiplications, 7 linear squarings) on the state in bit planes (16
bytes in 8 words of 16 bits, transposed with multiplications), then the affine map;
MixColumns doubles with masks; PMULL multiplies with masks. Tested against FIPS-197, the GCM
specification's test vectors and, every encoding, the Mac's CPU.

**seccomp** (`src/linux/seccomp.rs`). The board's kernel has no seccomp, and a host filter
could not tell the guest's calls from the translator's own. The guest's classic BPF
programs are run on each guest system call before it is made, with the data the arm64
kernel would give them (AUDIT_ARCH_AARCH64, arm64 numbers, the guest's arguments, the PC
after the SVC), and the kernel's precedence of actions. Filters are inherited by threads
and children and kept across execve of an AArch64 program (the new translator gets them in
its environment, where the guest cannot add or remove them); executing a native program is
refused while a filter is installed. The guest shares its address space with the
translator, so a program that writes into the translator's memory can bypass its filters:
they hold for programs that follow the rules, not against hostile code (the namespaces a
sandbox like bubblewrap sets up are enforced by the kernel and still hold).

**Exclusives.** LDXR records address, value and size in the state; STXR is a compare-and-swap
against the recorded value through an LR/SC loop (byte and halfword through the containing
word). This is exact for a single thread and the usual approach for threads (it does not see
an ABA change between LDXR and STXR).

**System calls** (`src/linux/syscall.rs`, `src/abi.rs`). Same numbers and arguments on both
sides except:

| call | difference handled |
|---|---|
| brk | emulated (the host break belongs to the translator's allocator) |
| openat, openat2, fcntl F_GETFL/F_SETFL | arm64's O_DIRECTORY, O_NOFOLLOW, O_DIRECT, O_LARGEFILE values differ from asm-generic; converted both ways |
| renameat (38) | arm64 only; becomes renameat2(..., 0) |
| clone | arm64 argument order (CLONE_BACKWARDS: tls before child_tid); CLONE_VM starts a host thread (see Threads); CLONE_SETTLS sets the guest TPIDR_EL0, never the host thread pointer; a new stack becomes the guest SP; vfork-style runs as fork |
| clone3 | ENOSYS (callers fall back to clone) |
| rt_sigaction, rt_sigprocmask, sigaltstack, rt_sigsuspend, rt_sigpending, rt_sigtimedwait, rt_sigreturn | emulated (see Signals); arm64's struct sigaction has sa_restorer, riscv64's does not |
| execve, execveat | an AArch64 ELF is started under the translator (`/proc/self/exe --a64rv-exec -L root -0 argv0 path args`); `/proc/self/exe` as the path means the guest's executable |
| uname | machine = "aarch64" |
| readlinkat /proc/self/exe | the guest program's path, or its launcher's |
| openat (read-only), newfstatat, statx of /proc/self/exe | the guest program |
| openat (read-only), newfstatat, faccessat(2), readlinkat, statx, getxattr, listxattr, statfs | library paths redirected into the `-L` root when the file exists there |
| mmap, mprotect | arm64 PROT_BTI/PROT_MTE dropped; PROT_EXEC recorded, not given to the host; file-backed executable mappings recorded as modules |
| mmap MAP_FIXED, munmap | refused over the translator's image and code cache |
| rseq, 244..259 (riscv_hwprobe, riscv_flush_icache) | ENOSYS |
| prctl | arm64 SVE/PAC/tagged-address/SME and riscv vector options: EINVAL; PR_SET_SECCOMP, PR_GET_SECCOMP emulated |
| seccomp | emulated (see seccomp above) |

## Performance

`scripts/bench-board.sh` on the VisionFive 2 (U74 at 1.5 GHz):

| part | native (gcc -O2) | translated (clang -O2 AArch64) | v0.1.1 | milestone 3 | qemu-user 10.0 |
|---|---|---|---|---|---|
| loop (50M iterations) | 135 ms | 345 ms | 478 ms | 1241 ms | 1101 ms |
| sha256 (4 MiB) | 144 ms | 345 ms | 605 ms | 783 ms | 493 ms |
| quicksort (300k) | 58 ms | 125 ms | 165 ms | 299 ms | 309 ms |
| fib(30) | 14 ms | 50 ms | 53 ms | 113 ms | 233 ms |

(v0.1.1: before the register cache. qemu-user: Debian's 10.0.13 build on the same board.)

Claude Code's start-up is mostly translation: `-p hello` translates 340,000 blocks (3.2
million guest instructions, 70 MB of code) in about 3 s of its 10.4 s, plus about 1 s
inserting them, and goes through the dispatcher 660,000 times. Translation costs about
0.6 µs per guest instruction in isolation (`examples/tbench.rs`; the register cache made it
about 25% slower, and a warm `-p hello` about 5% faster), more in the real run
(cold caches, first touches of the program's pages). `A64RV_PROF` and
`scripts/prof-report.py` show where the time goes; `examples/tdump.rs` writes one block's
translation for `objdump -b binary -m riscv:rv64 -D`.

With the persistent cache (cold: an empty cache; warm: after one run):

| | no cache (milestone 4) | cold | warm |
|---|---|---|---|
| `claude --version` | 0.54 s | 0.61 s | 0.27 s |
| `claude --version`, JavaScriptCore JIT off | 0.55 s | 0.63 s | 0.26 s |
| `claude --help` | 2.4 s | 2.6 s | 1.4 s |
| `claude -p hello` to "Not logged in" | 10.3 s | 11.5 s | 8.1 s |
| interactive first screen | 8.0 s | 8.7 s | 6.3 s |
| 100 x `ls -l /usr` (native: 0.39 s) | 9.4 s | | 4.2 s |
| `run-tests.sh` (all tests) | 33 s | 32 s | 26 s |

(Claude Code with a new empty `HOME` each run and the cache in its own directory,
`scripts/cc-timing.py`. Cold runs pay for recording what to save; the file itself is written
after the program has exited. The cache holds 100 MB after the Claude Code runs above, 132
MB after the test suite. A warm `-p hello` still runs about 6 s of translated code: from
here on it is execution speed that counts.)
