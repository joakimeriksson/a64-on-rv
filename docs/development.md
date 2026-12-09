# Development

How to build the translator, run its tests and find your way around the source tree. Back to the [README](../README.md).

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
