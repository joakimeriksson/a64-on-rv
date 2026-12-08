#!/usr/bin/env python3
"""Time Claude Code start-up under the translator. Runs on the RISC-V board, from the
directory holding a64rv, sysroot/ and ./claude.arm64 or ./claude (the linux-arm64 binary,
not in the repo).

Each run gets a new, empty HOME (no configuration, no credentials are read or written).
usage: cc-timing.py [-n runs] [-a a64rv] [what...]   what: version nojit help p interactive
       sigUSR1, sigQUIT, ... (time from the signal to exit, 2 s after the first screen)
"""
import os, pty, re, select, shutil, signal, subprocess, sys, tempfile, time

A64RV = "./a64rv"
CLAUDE = "./claude.arm64" if os.path.exists("./claude.arm64") else "./claude"
# (the translation cache settings pass through: A64RV_CACHE=<dir> keeps the cache apart from
# the fresh HOME each run gets)
ENV_BASE = {k: v for k, v in os.environ.items() if not k.startswith("A64RV_") or k.startswith("A64RV_CACHE")}
ENV_BASE["A64RV_SYSROOT"] = os.path.abspath("sysroot")


def env_with(home, extra=None):
    e = dict(ENV_BASE)
    e["HOME"] = home
    e.update(extra or {})
    return e


def run_cmd(args, extra=None, want=None):
    home = tempfile.mkdtemp(prefix="a64rv-cc-home.")
    try:
        t = time.monotonic()
        p = subprocess.run([A64RV, CLAUDE] + args, stdin=subprocess.DEVNULL, env=env_with(home, extra), capture_output=True, timeout=600)
        dt = time.monotonic() - t
        out = p.stdout.decode(errors="replace")
        ok = want is None or re.search(want, out, re.M) is not None
        return dt, ok, p.returncode
    finally:
        shutil.rmtree(home, ignore_errors=True)


ANSI = re.compile(rb"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1b[()][A-Z0-9]|\x1b[=>]")


def run_signal(sig, delay=2.0, marker=rb"Syntaxtheme:", timeout=120):
    """Start the interactive first screen, wait `delay` s more, send `sig`; time to exit."""
    home = tempfile.mkdtemp(prefix="a64rv-cc-home.")
    try:
        env = env_with(home, {"TERM": "xterm-256color", "COLUMNS": "100", "LINES": "40"})
        t = time.monotonic()
        pid, fd = pty.fork()
        if pid == 0:
            os.execve(A64RV, [A64RV, CLAUDE], env)
        buf = b""
        seen = False
        while time.monotonic() - t < timeout and not seen:
            r, _, _ = select.select([fd], [], [], 0.5)
            if fd in r:
                try:
                    d = os.read(fd, 65536)
                except OSError:
                    break
                buf += d
                seen = re.search(marker, re.sub(rb"\s+", b"", ANSI.sub(b"", buf))) is not None
        def drain(timeout):
            r, _, _ = select.select([fd], [], [], timeout)
            if fd in r:
                try:
                    os.read(fd, 65536)
                except OSError:
                    pass

        end = time.monotonic() + delay
        while time.monotonic() < end:
            drain(0.1)
        t0 = time.monotonic()
        os.kill(pid, sig)
        while True:
            p, st = os.waitpid(pid, os.WNOHANG)
            if p:
                break
            if time.monotonic() - t0 > 30:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
                return None
            drain(0.01)
        os.close(fd)
        return time.monotonic() - t0
    finally:
        shutil.rmtree(home, ignore_errors=True)


def run_interactive(marker=rb"Syntaxtheme:", timeout=120):
    """Time until the first-run screen (its theme picker, ending with the syntax theme line)
    is drawn on a pseudo-terminal; then two Ctrl-C."""
    home = tempfile.mkdtemp(prefix="a64rv-cc-home.")
    try:
        env = env_with(home, {"TERM": "xterm-256color", "COLUMNS": "100", "LINES": "40"})
        t = time.monotonic()
        pid, fd = pty.fork()
        if pid == 0:
            os.execve(A64RV, [A64RV, CLAUDE], env)
        buf = b""
        dt = None
        while time.monotonic() - t < timeout:
            r, _, _ = select.select([fd], [], [], 0.5)
            if fd in r:
                try:
                    d = os.read(fd, 65536)
                except OSError:
                    break
                if not d:
                    break
                buf += d
                if re.search(marker, re.sub(rb"\s+", b"", ANSI.sub(b"", buf))):
                    dt = time.monotonic() - t
                    break
        try:
            os.write(fd, b"\x03")
            time.sleep(0.3)
            os.write(fd, b"\x03")
        except OSError:
            pass
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            p, _ = os.waitpid(pid, os.WNOHANG)
            if p:
                break
            r, _, _ = select.select([fd], [], [], 0.2)
            if fd in r:
                try:
                    os.read(fd, 65536)
                except OSError:
                    pass
        else:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(fd)
        if dt is None:
            sys.stderr.write("interactive: marker not seen; last output:\n%r\n" % ANSI.sub(b"", buf)[-400:])
        return dt
    finally:
        shutil.rmtree(home, ignore_errors=True)


TESTS = {
    "version": lambda: run_cmd(["--version"], want=r"\(Claude Code\)$"),
    "nojit": lambda: run_cmd(["--version"], {"BUN_JSC_useJIT": "0", "BUN_JSC_useRegExpJIT": "0"}, want=r"\(Claude Code\)$"),
    "help": lambda: run_cmd(["--help"], want=r"^Usage: claude"),
    "p": lambda: run_cmd(["-p", "hello"], want=r"^Not logged in"),
}


def main():
    global A64RV
    args = sys.argv[1:]
    n = 3
    while args and args[0].startswith("-"):
        if args[0] == "-n":
            n = int(args[1]); args = args[2:]
        elif args[0] == "-a":
            A64RV = args[1]; args = args[2:]
        else:
            sys.exit(__doc__)
    what = args or ["version", "nojit", "help", "p", "interactive"]
    for w in what:
        times = []
        for _ in range(n):
            if w == "interactive":
                dt = run_interactive()
                ok = dt is not None
            elif w.startswith("sig"):
                dt = run_signal(getattr(signal, "SIG" + w[3:]))
                ok = dt is not None
            else:
                dt, ok, rc = TESTS[w]()
            if not ok:
                print("%-12s FAILED" % w, flush=True)
                break
            times.append(dt)
        if times:
            times.sort()
            print("%-12s median %6.2f s  (min %.2f, max %.2f, %d runs)" % (w, times[len(times) // 2], times[0], times[-1], len(times)), flush=True)


main()
