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
through a launcher (see [Launchers](docs/usage.md#launchers)).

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
  2 to 3.5 times slower than the same code compiled natively for the board, and translation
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

## Documentation

- [docs/usage.md](docs/usage.md): running a64rv, its options and `A64RV_*` variables, the
  translation cache, Claude Code and Codex details, launchers and binfmt_misc.
- [docs/status.md](docs/status.md): the milestones, what the translator supports and what
  does not work yet.
- [docs/design.md](docs/design.md): how the translator works, and what was measured.
- [docs/development.md](docs/development.md): building, the tests (including CI on an
  emulated VisionFive 2) and the layout of the source tree.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
