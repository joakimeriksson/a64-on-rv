# Using a64rv

How to run ARM64 programs with a64rv: its options, the translation cache, Claude Code and Codex, launchers and binfmt_misc. Back to the [README](../README.md).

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
  A64RV_FAULTLOG=1  report each fault (guest PC, address, instruction, module) that is
               handed to the program's own signal handler, e.g. a crash the program reports
               itself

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

## Claude Code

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

(`./claude` is the launcher described in [Launchers](#launchers); `./a64rv ./claude.arm64` behaves the same.)
The interactive start shows "Welcome to Claude Code v2.1.339" and the theme picker after
8 s; a double Ctrl-C exits (status 1) and restores the terminal. Milestone 3 took 0.74 s,
3.6 s, 18 s and 12.9 s for the same four (`scripts/cc-timing.py` measures them on the board;
`-p` without the `< /dev/null` waits 3 s for input first). This build of Bun
runs most of its JavaScript as ahead-of-time compiled code mapped from the executable, so
JavaScriptCore's JIT generated no code in these runs.

`scripts/install.sh` and, for development, `scripts/test-board.sh` set Claude Code up with a
launcher (see [Launchers](#launchers)): the arm64 binary is `claude.arm64` and `claude` is a
copy of the translator that runs it. With test-board.sh's layout, start it as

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

## OpenAI's Codex CLI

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

## Launchers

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

## binfmt_misc (optional, needs root)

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
