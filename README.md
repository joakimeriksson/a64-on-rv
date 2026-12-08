# a64-on-rv

Run ARM64 Linux programs, such as the linux-arm64 builds of Claude Code and OpenAI's Codex
CLI, on a RISC-V 64 Linux board. a64-on-rv is a user-mode binary translator, like
qemu-user: the program's AArch64 code is translated to RISC-V code as it runs and its system
calls go to the board's own Linux kernel. There is no emulated machine and no ARM64 kernel,
and nothing needs root. It was built for, and is tested on, a StarFive VisionFive 2.

Not affiliated with or endorsed by Anthropic or OpenAI; Claude Code and Codex are
downloaded from their official sources and are subject to their own licenses and terms.

## Quick start

On the RISC-V board, as a normal user:

```sh
wget https://raw.githubusercontent.com/joakimeriksson/a64-on-rv/main/scripts/install.sh   # or curl -fsSLO
sh install.sh --all        # or --claude, or --codex
export PATH="$HOME/.local/bin:$PATH"
claude                     # Claude Code: log in as usual
codex                      # Codex
```

`install.sh` downloads the a64rv translator (from this repository's releases, checked against
its SHA-256), an ARM64 root with glibc and a few tools (Debian bookworm's arm64 packages,
checked against Debian's signed release file), and Claude Code (from
downloads.claude.ai) and/or Codex (from github.com/openai/codex releases), each checked
against the SHA-256 its publisher lists. Everything goes into `~/.local/share/a64-on-rv`
with `claude` and `codex` commands in `~/.local/bin` (`--prefix` and `--bindir` change that;
`--a64rv PATH` uses a translator you built). Neither program is redistributed here.

To update, run `install.sh` again: it fetches the current versions. Claude Code's own
auto-updater is turned off for this install (`DISABLE_AUTOUPDATER=1` in
`~/.local/share/a64-on-rv/claude.env`), since it would replace the binary in a layout it
does not know about.

Other ARM64 programs run with `a64rv -L ~/.local/share/a64-on-rv/sysroot ./program args`, or
through a launcher (see "Launchers" below).

## Requirements

- A RISC-V 64 Linux board whose CPU has the Zba and Zbb extensions (rv64gc + Zba/Zbb, e.g.
  the SiFive U74 in the VisionFive 2 and other JH7110 boards). The V (vector) extension is
  not needed. Tested: VisionFive 2 with 8 GB, Debian, kernel 6.6.
- a64rv itself is a static executable: it does not need the board's glibc. The ARM64 root it
  uses has its own.
- About 1 GB of disk for both programs (Claude Code is 385 MB, Codex 290 MB), plus the
  translation cache in `~/.cache/a64rv` (about 100 MB after some use; `A64RV_CACHE=off`
  turns it off).
- For `install.sh`: `curl` or `wget`, `dpkg-deb` or `ar`, `tar`, `gzip` and `sha256sum`,
  which a stock Debian has. `gpgv` and the Debian archive keyring are used when present.
- For Codex's sandbox: `bwrap` (bubblewrap) on the board.

## What works and what does not

- Claude Code runs: its first-run screen, `-p`, and its embedded tools (ripgrep, ugrep,
  bfs, which it starts through the launcher). The automated tests run it without logging
  in (they stop at "Not logged in"); logging in is done as on any machine. It is slower than on an ARM64 machine: on a
  VisionFive 2, `claude --version` takes 0.3 to 0.6 s, the interactive first screen 6 to 8
  s, and a `-p` run about 8 to 10 s before it reaches the network. Translated code runs about
  3 to 4 times slower than the same code compiled natively for the board, and translation
  itself is a large part of the start-up; the translation cache makes later starts faster.
  Model responses are not slowed down, but everything Claude Code does locally is.
- Codex runs (`--version`, `login`, `doctor`, `exec`, `sandbox`). TLS is slower than native:
  the board has no AES instructions, so a64rv computes AES and carry-less multiplies in
  software (constant time).
- Codex's sandbox: Codex confines the commands it runs with bubblewrap and seccomp filters
  (and landlock where available). Kernels without seccomp and landlock (the VisionFive 2's
  StarFive kernel has neither) cannot enforce the filters, so a64rv applies them itself, inside the translated process. That keeps the
  sandbox's rules for programs that behave, but it is not a security boundary: code that
  attacks the translator, or that the translator does not see (native programs are refused
  under a filter, but a64rv shares its address space with the guest), is not contained. Do
  not rely on it against hostile code. On kernels that have seccomp and landlock the normal
  protections apply in addition.
- Inside Codex's sandbox only ARM64 programs run (native programs would escape the filters),
  e.g. the coreutils, bash, grep, sed and find of the ARM64 root.
- Not supported: SVE and SME, 32-bit ARM (AArch32) programs, and debugging the ARM64
  program with ptrace-based tools (gdb, strace; `a64rv --strace` prints its system calls).
  System calls a64rv has no special handling for go to the kernel unchanged.

## Developer documentation

The rest of this file describes how the translator works, how to build and test it, and
what was measured.

A user-mode binary translator that runs AArch64 (ARM64) Linux programs on RISC-V 64 Linux.
There is no ARM64 kernel and no full-system emulation: the program's AArch64 code is
translated to RISC-V code at run time, block by block, and its system calls go to the host
RISC-V Linux kernel. Both architectures use the asm-generic system call table and mostly the
same structure layouts, so most system calls pass through unchanged.

The long-term goal is to run the linux-arm64 build of Claude Code (a Bun single-file
executable) on a StarFive VisionFive 2. Milestones 1 (static integer programs), 2
(dynamically linked glibc programs, floating point, Advanced SIMD), 3 (threads, signals,
self-modifying code), 4 (speed: guest registers in host registers, native SIMD, flag
elimination, longer blocks) and 5 (a persistent translation cache) are done: Claude Code
starts, shows its first-run screen and reports "Not logged in" for `-p`, without
credentials.

## Status

Works (tested on a VisionFive 2: SiFive U74, Debian, kernel 6.6):

- Static ET_EXEC and static-PIE executables, and dynamically linked programs: the program
  interpreter (`ld-linux-aarch64.so.1`) and the shared libraries come from an AArch64 root
  given with `-L` (for example Debian arm64 packages unpacked without root by
  `scripts/fetch-sysroot.sh`). Tested: Debian bookworm coreutils (`true`, `false`, `echo`,
  `ls -l`, `cat`, `sha256sum`, `wc`, `sort`, `date`, `seq`, `expr`), a C program using
  printf with floats, strtod, qsort, malloc, libm and fenv, and the Claude Code binary's
  `--version` and `--help` (see below).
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
- seccomp filters (emulated: see Design), so programs that sandbox themselves run (OpenAI's
  Codex CLI, below).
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
- System calls pass through, with the arm64/riscv64 differences converted (see below).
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
- Speed: 3.5-4x slower than the same C compiled natively (see Performance). The first run
  of a big program is dominated by translation; later runs take their translations from
  the persistent cache.

### Claude Code

Tested with the linux-arm64 build 2.1.339 and a new, empty `HOME` (no login, no
credentials), with JavaScriptCore's JIT on (the default):

```
$ ./claude --version                  # 0.54 s (also with BUN_JSC_useJIT=0)
2.1.339 (Claude Code)
$ ./claude --help | head -1           # 2.4 s
Usage: claude [options] [command] [prompt]
$ ./claude -p hello < /dev/null       # 10.4 s, exit status 1, 10 threads
Not logged in · Please run /login
$ ./claude                            # in a terminal: the first-run screen
```

(`./claude` is the launcher described below; `./a64rv ./claude.arm64` behaves the same.)
The interactive start shows "Welcome to Claude Code v2.1.339" and the theme picker after
8 s; a double Ctrl-C exits (status 1) and restores the terminal. Milestone 3 took 0.74 s,
3.6 s, 18 s and 12.9 s for the same four (`scripts/cc-timing.py` measures them on the board;
`-p` without the `< /dev/null` waits 3 s for input first). This build of Bun
runs most of its JavaScript as ahead-of-time compiled code mapped from the executable, so
JavaScriptCore's JIT generated no code in these runs.

`scripts/install.sh` and, for development, `scripts/test-board.sh` set Claude Code up with a
launcher (see "Launchers" below): the arm64 binary is `claude.arm64` and `claude` is a copy
of the translator that runs it. With test-board.sh's layout, start it as

```
$ cd ~/a64-on-rv && ./claude          # or put a symlink to it on PATH:
$ ln -s ~/a64-on-rv/claude ~/.local/bin/claude
```

(no `-L` or `A64RV_SYSROOT` needed: the launcher uses `sysroot/` next to it). Claude Code
re-executes its own binary for its embedded tools: its shell snapshot defines `grep` as
`exec -a ugrep <claude> ...`, and its Grep/Glob tools start `process.execPath` with
argv[0] `rg`, `ugrep` or `bfs`. With the launcher those paths are the launcher, a native
program, so native bash can run them. (`./a64rv ./claude.arm64` still works, but then
Claude Code's path is the AArch64 file, which native programs cannot execute.)

To log in yourself, run `./claude` on the board in an ssh session with a terminal
(`ssh -t ...`, `TERM` set), pick a theme and follow the login prompts; it prints a URL to
open in a browser and asks for the code shown there. It writes its configuration to
`~/.claude` and `~/.claude.json` on the board.

## Building

The translator is a Rust program (std only, no dependencies). It runs on riscv64 Linux with
the Zba and Zbb extensions and F/D (the translated code uses them). It is built as a static
musl executable; `.cargo/config.toml` links it with `rust-lld` from the Rust toolchain, so no
RISC-V C toolchain is needed:

```sh
rustup target add riscv64gc-unknown-linux-musl
cargo build --release --target riscv64gc-unknown-linux-musl
# -> target/riscv64gc-unknown-linux-musl/release/a64rv
```

The test programs in `guest/` are built with clang (`--target=aarch64-linux-gnu`) and linked
with rust-lld; the static ones need no sysroot, the glibc ones are built against the one from
`fetch-sysroot.sh`:

```sh
./scripts/fetch-sysroot.sh    # Debian bookworm arm64 packages -> sysroot/ (not in git)
./scripts/build-guests.sh     # -> guest/build/
```

## Running

```sh
a64rv [options] <aarch64-program> [args...]
  -L <dir>     AArch64 root for the dynamic linker and libraries (also A64RV_SYSROOT)
  -0 <argv0>   set the guest's argv[0]
  --strace     print guest system calls          (A64RV_STRACE=1)
  --trace      print each translated block        (A64RV_TRACE=1; 2 = every block run)
  --stats      print translation statistics at exit, per module and the most
               executed interpreted instructions (A64RV_STATS=1)
  A64RV_PROF=<file>  sample the host PC at every timer tick of CPU time and write a
               profile to <file>.<pid> at exit (summarize it with scripts/prof-report.py
               <file>.<pid> target/.../a64rv)
  A64RV_CACHE=<dir>|off  the persistent translation cache (default ~/.cache/a64rv)
  A64RV_CACHE_MAX=<MiB>  its size limit (default 512)

a64rv --pretranslate [--force] <file|dir>...   translate AArch64 ELF files into the cache
```

### The translation cache

Translations of the program and its libraries are kept on disk, so the second run of a
program starts without translating what the first one ran. Each run that translated new
code saves it when it exits (a detached process writes the files, so the exit does not
wait); `--stats` shows how much came from the cache. Libraries can be translated ahead of
time:

```sh
a64rv --pretranslate sysroot/lib/aarch64-linux-gnu     # every AArch64 ELF file in it
```

`--pretranslate` follows the code it can find from a file's entry point, its symbol tables
and its unwind table (`.eh_frame_hdr`), and the direct branches and call return sites from
there. That covers C libraries well; most of what Claude Code runs is reached only
indirectly (Bun's compiled JavaScript), so for it the run-time filling is what counts. The
cache is per user (`~/.cache/a64rv`, private directories and files; one that is not owned
by the user or is writable by others is not used), per version of the translator, and per
module file: a program or library that changes gets new entries, and the old ones go when
the cache is over its size limit (least recently used first). Removing the directory is
always safe.

With `-L`, the program interpreter is loaded from the root, and the guest's read-only lookups
of `/lib/...`, `/lib64/...`, `/usr/lib/...` and the ld.so cache and preload files are tried
in the root first (other paths, such as `/`, `/etc` or `/tmp`, are the host's). A program
given by an absolute path that is not an AArch64 program on the host is taken from the root,
so `a64rv -L sysroot /bin/ls -l /` runs the arm64 `ls` on the host's `/`.

Translator messages go to a private duplicate of stderr, so they survive programs that
close fd 2 before exiting (coreutils do).

Without `-L` or `A64RV_SYSROOT`, a directory `sysroot` next to the translator's executable is
the root, if there is one. The guest's environment gets `A64RV_SYSROOT` set to the root in
use (other `A64RV_*` variables are not passed on).

An AArch64 program started with `execve` or `execveat` from a guest (by path, through
`/proc/self/exe` or a file descriptor) is run under the translator again, with its argv[0],
arguments and environment (`/proc/self/exe --a64rv-exec -L root -0 argv0 path args...`).
Anything else is executed by the host.

### OpenAI's Codex CLI

The linux-arm64 musl build of Codex (0.174.0, tested on the board in a directory with
`codex.arm64` and a `codex` launcher, a new `HOME` and no login) runs: `--version`,
`--help`, `login status`, `doctor` (everything but the missing credentials and the
WebSocket's 401), `exec` (reaches the API over a WebSocket, then over HTTPS, and gets 401
Unauthorized, as it should without credentials) and `sandbox -- <command>`: Codex's sandbox
starts itself under bubblewrap (native) and installs seccomp filters, which a64rv applies.
The board's kernel has no seccomp, so a native program could not be filtered: inside the
sandbox only AArch64 programs run, e.g. coreutils from the sysroot
(`A64RV_SYSROOT=~/a64-on-rv/sysroot ./codex sandbox -- uname -m` prints
`aarch64`). TLS uses the AES and PMULL instructions, interpreted: about 1.1 µs per
AESE+AESMC and 0.6 µs per PMULL on the U74 (a native A72 does an AES round in about a
nanosecond); an `exec` run executes about half a million AES rounds, roughly half a second
of the run's CPU time.

### Launchers

Native programs cannot execute an AArch64 file. To give an AArch64 program a native
command, copy the translator next to it under the program's name and rename the program
to `<name>.arm64`:

```sh
mv prog prog.arm64 && cp a64rv prog     # a copy or a hard link; a symlink to the copy is fine
./prog args...                          # runs prog.arm64 under the translator
bash -c 'exec -a other ./prog'          # the guest's argv[0] is "other"
```

When the translator's own executable (`/proc/self/exe`; symlinks are resolved by the
kernel, so a symlink *to* the launcher works but a symlink named `prog` pointing at `a64rv`
does not) has a `.arm64` file next to it, it is a launcher: its whole argv, argv[0]
included, is the guest's, and it takes no options (the `A64RV_*` variables still work).
A file `prog.env` next to the launcher (KEY=VALUE lines, `#` comments) adds variables to the
program's environment where they are not set already. The guest's `readlink /proc/self/exe`
is the launcher, so a program that re-executes itself
(Bun's `process.execPath`) runs the launcher again, natively, from anywhere; opening or
stat'ing `/proc/self/exe` gives the AArch64 file.

### binfmt_misc (optional, needs root)

With a binfmt_misc registration the kernel runs every AArch64 executable through the
translator, so `./prog.arm64` works directly. The P flag keeps argv[0]: the kernel then
starts `a64rv <full path> <argv0> <args>` and sets AT_FLAGS_PRESERVE_ARGV0 in the
translator's auxv (kernel 5.12 or later), which the translator checks; F opens the
translator once at registration (it is static, so it also works in other mount
namespaces). As root, not done by any script here:

```sh
echo ':a64rv:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xb7\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/path/to/a64rv:FP' > /proc/sys/fs/binfmt_misc/register
echo -1 > /proc/sys/fs/binfmt_misc/a64rv    # to remove it again
```

The root is then `A64RV_SYSROOT` or `sysroot/` next to `a64rv`.

## Tests

- `cargo test` (any host): decoder, RISC-V encoder (checked against LLVM's assembler,
  including F/D), `li` constant materialization, ABI conversions, and the RV64 simulator
  (`src/rv/sim.rs`, RV64IMA + F/D + Zba/Zbb, RISC-V NaN rules) used to run translated code
  off-target.
- `tests/diff_native.rs` (aarch64 macOS only): differential testing against real hardware.
  Random A64 instructions from every handled encoding group (integer, loads/stores incl.
  LD1-LD4/ST1-ST4, branches, flag sequences, exclusives, CRC32, scalar FP, all Advanced SIMD
  groups) run natively in a MAP_JIT buffer and through the translator in the RV64 simulator,
  from the same registers, flags, vector registers and memory; everything must match bit for
  bit, NaN payloads included. `DIFF_SEED=n DIFF_ITERS=n` vary the run.
- `examples/scan.rs`: decodes every word of an AArch64 ELF's executable segments and lists the
  encodings the translator does not handle (`cargo run --release --example scan -- <elf>`).
- `scripts/test-board.sh`: builds the translator and the guest programs, copies them (and the
  sysroot, once) to a RISC-V board over ssh and runs `scripts/run-tests.sh` there:
  `BOARD=user@board ./scripts/test-board.sh` (also `BOARD_DIR`, default `a64-on-rv` in the
  remote home, `BOARD_SSH_OPTS`, and `CODEX_DIR` for the Codex tests). Each test program's stdout and exit status must match the
  expected output; the C tests' expected output comes from compiling them for the
  development host. The coreutils tests run the same command natively on the board and
  under the translator and compare.
- `scripts/ci-vf2.sh` (what CI runs on every push): the same `run-tests.sh` on
  [sbc-emu](https://github.com/joakimeriksson/sbc-emu)'s emulated VisionFive 2
  (`--board visionfive2`, a pinned commit, booted directly with OpenSBI, Alpine's mainline
  kernel and a BusyBox initramfs). The tests run chrooted in a minimal Debian trixie
  riscv64 root (GNU coreutils, bash) that the script appends to the initramfs, with
  a64rv, `build/` and the arm64 sysroot. Claude Code and Codex are not downloaded there, so
  their tests are skipped. It is an emulator: it has no U74 instruction-cache or timing
  behaviour, and the kernel is mainline Alpine, not StarFive's; the run on a real board,
  `test-board.sh`, is the reference for a release.

| test | what |
|---|---|
| hello, hello-pie | write + exit, as ET_EXEC and static-PIE |
| t_flags | compares of all widths, overflow builtins, 128-bit arithmetic, CCMP chains, NZCV via MRS/MSR, recursion, jump tables, function pointers, a long loop |
| t_mem | globals of every width, pointer walks, struct copies, memmove/memcpy, quicksort, linked list, unaligned accesses, inline-asm pre/post-index, pair, register-offset and literal loads |
| t_muldiv | mul/div edge cases (incl. /0 and INT_MIN/-1), SMULL/UMULH/SMULH, bitfield and bit-manipulation instructions, C bitfields, CRC-32, SHA-256 |
| t_sys | auxv contents (HWCAP), the ID registers, brk, mmap/mprotect/munmap, TPIDR_EL0, uname, files with arm64 open flags, readlink /proc/self/exe, fork + wait, counters, DC ZVA, unknown syscall |
| t_crypto | AES-128 (FIPS-197 C.1) encryption and decryption, GCM test case 2 with PMULL GHASH, SHA-256 of "abc", EOR3/BCAX/RAX1/XAR, through compiler intrinsics (expected output from the Mac's CPU) |
| t_seccomp | a BPF filter with ERRNO and TRAP (SIGSYS details), inherited by a child, kept across execve, a native execve refused, KILL_PROCESS, strict mode, a malformed filter rejected |
| cx-* | only when Codex is there (`CODEX_DIR`): `--version`, `login status`, `sandbox -- uname -m`, `exec` reaching 401, and the sandbox: no writes in the default read-only mode, and in workspace-write mode a write in the working directory succeeds while one outside it is refused; each with a new HOME and no login; a test fails if processes with its HOME are still running afterwards (they are killed) |
| t_undef, t_segv | unsupported instruction (SVE) and memory fault reporting |
| rust_std | a Rust std program, static musl (built only when the `aarch64-unknown-linux-musl` Rust target is installed) |
| t_libc | dynamically linked glibc: printf of floats, strtod, qsort, malloc/realloc, string functions, libm, rounding modes and exception flags |
| cu-* | Debian arm64 coreutils compared with the host's: true, false, echo, ls -l, cat, sha256sum, wc, sort, date, seq, expr, stdbuf (LD_PRELOAD of a library from the root) |
| sig-pipe | `yes \| head -1`: yes dies of SIGPIPE (status 141) |
| cache-* | the persistent cache, each with a new cache directory: a second run of a glibc program takes its blocks from the cache with the same output; a program file replaced by another is not run from the old translations; a truncated cache file and a damaged segment are not used; four processes filling the same cache at once, then a run using it; self-modifying code in a cached page of the program's text (`t_smcfile`, run twice); `--pretranslate` of libc used by a program's first run |
| t_forkstress | fork + exec of itself, fork + exec of a native program and posix_spawn (CLONE_VM \| CLONE_VFORK), while four threads keep translating new code and making system calls; no child may hang (a child that inherited a lock held by a vanished thread would) |
| t_smcfile | rewriting a function in the program's own text (mprotect, store, IC IVAU) that cached code calls with a direct branch |
| t_siglat | signal delivery to a spinning thread, a blocked read, a nanosleep loop, and a busy child killed by a default action (each must be under 100 ms; about 0.2 ms on the board) |
| t_threads | pthreads: mutex, condition variables, LDXR/STXR and LDAXR/STLXR atomics, TLS, 64 threads, pthread_exit/join, detached threads, a barrier |
| t_signals | handlers with siginfo, the mask and pending signals, interval timer and sigsuspend, a timer interrupting a busy loop, SIGSEGV recovered with siglongjmp, sigaltstack, SA_RESTART vs EINTR, a thread-directed signal, SA_RESETHAND |
| t_jit | code generated at run time: RWX rewrite + run, W^X with mprotect, generated code patching generated code in the same page, a generated loop |
| t_regs | all general registers and NZCV at a fault in translated code and in an interpreted SIMD load (the handler checks and changes the frame's registers), at a timer signal interrupting a loop, self-modifying code with live registers, BLR X30 |
| t_exec | execve of AArch64 programs keeps argv[0], arguments and environment: by path, `/proc/self/exe`, execveat by path and with AT_EMPTY_PATH, posix_spawn; a native `/bin/sh`; SIGPIPE at its default in the guest and in a shell it starts; a missing program |
| launch-* | a launcher (copy of a64rv) for t_exec started by native bash with `exec -a foo`; t_exec run through a launcher (its children re-execute the launcher natively); `tlaunch.env` settings reach the program |
| cc-* | only when the Claude Code binary is present (`./claude.arm64`, or `./claude`): `--version` (JIT on and off), `--help`, `-p hello` without a login (each with a new empty HOME); through the launcher from native bash: `--version`, `exec -a ugrep` (`--version` and a search), `exec -a rg` (the same), `exec -a bfs`; as with cx-*, a test that leaves processes behind fails |

The C tests are built at -O0, -O2 and (static ones) -O2 static-PIE. `run-tests.sh` runs
everything with the persistent cache in `build/a64c` unless `A64RV_CACHE` says otherwise
(`A64RV_CACHE=off sh run-tests.sh` runs without it; run it twice for a warm cache).
`scripts/bench-board.sh` runs `guest/bench.c` under the translator and natively.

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
| seccomp | emulated (see Design) |

## Performance

`scripts/bench-board.sh` on the VisionFive 2 (U74 at 1.5 GHz):

| part | native (gcc -O2) | translated (clang -O2 AArch64) | milestone 3 |
|---|---|---|---|
| loop (50M iterations) | 137 ms | 496 ms | 1241 ms |
| sha256 (4 MiB) | 146 ms | 605 ms | 783 ms |
| quicksort (300k) | 59 ms | 161 ms | 299 ms |
| fib(30) | 15 ms | 53 ms | 113 ms |

Claude Code's start-up is mostly translation: `-p hello` translates 340,000 blocks (3.2
million guest instructions, 70 MB of code) in about 3 s of its 10.4 s, plus about 1 s
inserting them, and goes through the dispatcher 660,000 times. Translation costs about
0.5 µs per guest instruction in isolation (`examples/tbench.rs`), more in the real run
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

## Layout

```
src/a64/decode.rs   A64 decoder
src/a64/simd.rs     SIMD/FP interpreter called from translated code
src/translate.rs    block translator, entry trampoline; src/vtrans.rs  native Advanced SIMD
src/rv/asm.rs       RV64 encoder;  src/rv/sim.rs  RV64 simulator for tests
src/state.rs        guest CPU state layout and exit codes
src/elf.rs          ELF parsing;   src/abi.rs     arm64/riscv64 ABI conversions
src/linux/          runtime (riscv64 Linux only): loader, code cache, dispatcher, threads
                    (mod.rs, rt.rs), signals (signal.rs), syscalls, profiler (prof.rs),
                    persistent translation cache (tcache.rs)
guest/              AArch64 test programs and their freestanding runtime; guest/dyn: glibc tests
examples/scan.rs    static coverage scan of an AArch64 ELF; examples/tbench.rs translator speed;
                    examples/tdump.rs one block's translation
scripts/            sysroot fetch, guest build, board test and benchmark scripts, Claude Code
                    start-up timing (cc-timing.py), profile report (prof-report.py)
tests/              differential tests against native AArch64
```

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
