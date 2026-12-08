#!/bin/sh
# Run the guest tests under the translator. Runs on the RISC-V machine, from the directory
# holding a64rv, build/ and (for the dynamically linked tests) sysroot/.
#   usage: run-tests.sh [test-name...]
# Two kinds of tests:
#  - build/<name> with build/<name>.expected: stdout + exit status must match;
#  - coreutils from the arm64 sysroot (names starting with "cu-"): stdout + exit status must
#    match the same command run natively on the host;
#  - if OpenAI's Codex CLI is there ($CODEX_DIR/codex.arm64 and its launcher codex): "cx-"
#    checks without a login, each with a new HOME: --version, login status, a command in
#    its sandbox (which installs seccomp filters), exec reaching the API (401);
#  - the persistent translation cache ("cache-"): hits, a changed program file, damaged
#    cache files, concurrent writers, self-modifying code in cached text, --pretranslate;
#  - signals ("sig-"): `yes | head -1` must end yes with SIGPIPE (status 141);
#  - launchers ("launch-"): a copy of a64rv next to an AArch64 test program, started by
#    native bash with `exec -a`;
#  - if the linux-arm64 Claude Code binary (not part of the repository) is there, as
#    ./claude.arm64 (with ./claude its launcher, see test-board.sh) or as ./claude, "cc-"
#    checks of commands that need no login: each runs with a new, empty HOME, so no
#    configuration or credentials are read or written. With the launcher, also its
#    embedded tools (ugrep, rg, bfs) started the way Claude Code's shell snapshot does.
cd "$(dirname "$0")"
A64RV=${A64RV:-./a64rv}
SYSROOT=$(pwd)/sysroot
export A64RV_SYSROOT=$SYSROOT
# The persistent translation cache: a directory of its own for the tests (A64RV_CACHE=off
# runs them without it). The cache-* tests use directories of their own in any case.
export A64RV_CACHE=${A64RV_CACHE:-$(pwd)/build/a64c}
pass=0; fail=0; failed=""

# name | command line (run natively, and under a64rv with the arm64 binary of the same path)
coreutils_tests() {
    cat <<'LIST'
cu-true|/bin/true
cu-false|/bin/false
cu-echo|/bin/echo hello from an arm64 echo
cu-ls|/bin/ls -l /usr /etc/ssh
cu-ls-sysroot|/bin/ls -la sysroot/lib/aarch64-linux-gnu
cu-cat|/bin/cat /etc/os-release /etc/hostname
cu-sha256sum|/usr/bin/sha256sum a64rv run-tests.sh
cu-wc|/usr/bin/wc /etc/services
cu-sort|/usr/bin/sort -r /etc/shells
cu-date|/bin/date -u -d @1700000000
cu-seq|/usr/bin/seq 1 3 40
cu-expr|/usr/bin/expr 6 \* 7
cu-stdbuf|/usr/bin/stdbuf -oL /bin/echo line buffered
LIST
}

# The AArch64 Claude Code binary, and its launcher if set up.
CLAUDE=
LAUNCHER=
if [ -f ./claude.arm64 ]; then
    CLAUDE=./claude.arm64
    [ -x ./claude ] && LAUNCHER=./claude
elif [ -x ./claude ] && [ "$(od -An -tx1 -j18 -N2 ./claude | tr -d ' ')" = "b700" ]; then
    CLAUDE=./claude
fi

# name | arguments | extended regexp the output must match | expected exit status | env
claude_tests() {
    cat <<'LIST'
cc-version|--version|^[0-9]+\.[0-9]+\.[0-9]+ \(Claude Code\)$|0|
cc-version-nojit|--version|^[0-9]+\.[0-9]+\.[0-9]+ \(Claude Code\)$|0|BUN_JSC_useJIT=0 BUN_JSC_useRegExpJIT=0
cc-help|--help|^Usage: claude \[options\] \[command\] \[prompt\]$|0|
cc-not-logged-in|-p hello|^Not logged in|1|
LIST
}

# Through the launcher, from native bash: name | bash command | regexp | exit status
launcher_tests() {
    cat <<'LIST'
cc-launch-version|./claude --version|^[0-9]+\.[0-9]+\.[0-9]+ \(Claude Code\)$|0
cc-ugrep|exec -a ugrep ./claude --version|^ugrep [0-9]|0
cc-ugrep-search|exec -a ugrep "$PWD/claude" -e '^ID=' /etc/os-release|^ID=[a-z]+$|0
cc-rg|exec -a rg ./claude --version|^ripgrep [0-9]|0
cc-rg-search|exec -a rg ./claude --no-config '^ID=' /etc/os-release|^ID=[a-z]+$|0
cc-bfs|exec -a bfs ./claude /etc/os-release|^/etc/os-release$|0
LIST
}

# OpenAI's Codex CLI (linux-arm64 musl build), when present: $CODEX_DIR (default .) holds
# codex.arm64 and its launcher codex (a copy of a64rv). Each command runs from a new working
# directory with a new HOME (both under build/, not /tmp), without a login.
# name | bash command ($CX is the launcher) | regexp | exit status (- for any)
CODEX_DIR=${CODEX_DIR:-.}
[ -n "$CODEX_DIR" ] || CODEX_DIR=.
codex_tests() {
    cat <<'LIST'
cx-version|$CX --version|^codex-cli [0-9]+\.[0-9]+|0
cx-login-status|$CX login status|^Not logged in|-
cx-sandbox-uname|$CX sandbox -- uname -m|^aarch64$|0
cx-exec-401|$CX exec --skip-git-repo-check "say hi" < /dev/null|401 Unauthorized|-
cx-sandbox-readonly|$CX sandbox -- touch inside.txt; test -e inside.txt; echo "exists=$?"|^exists=1$|-
cx-sandbox-write-inside|$CX sandbox -c 'sandbox_mode="workspace-write"' -- touch inside.txt; test -e inside.txt; echo "exists=$?"|^exists=0$|-
cx-sandbox-write-denied|$CX sandbox -c 'sandbox_mode="workspace-write"' -- touch "$HOME/outside.txt"; test -e "$HOME/outside.txt"; echo "exists=$?"|^exists=1$|-
LIST
}

# Persistent cache tests; each uses a new cache directory and saves synchronously.
# prints its output; returns 0 when it passed
cache_test() {
    d=$(pwd)/build/cache-$1
    rm -rf "$d"
    run() { A64RV_CACHE=$d A64RV_CACHE_SYNC=1 $A64RV --stats "$@"; }
    used() { sed -n 's/.* \([0-9]*\) blocks used from it.*/\1/p' "$1"; }
    case $1 in
    cache-hit)
        # the second run takes (nearly) everything from the cache, with the same output
        run build/t_libc-O2 > build/$1.out1 2> build/$1.err1
        run build/t_libc-O2 > build/$1.out2 2> build/$1.err2
        echo "first run: $(used build/$1.err1) cached blocks used, second run: $(used build/$1.err2)"
        cmp -s build/$1.out1 build/$1.out2 && [ "$(used build/$1.err1)" = 0 ] && [ "$(used build/$1.err2)" -gt 500 ]
        ;;
    cache-change)
        # a program file that changes is not run from the old file's translations
        cp build/t_libc-O2 build/cprog && run build/cprog > /dev/null 2>&1 && run build/cprog > /dev/null 2>&1
        cp build/t_threads-O2 build/cprog
        run build/cprog > build/$1.out 2> build/$1.err; echo "exit $?" >> build/$1.out
        rm -f build/cprog
        cmp -s build/$1.out build/t_threads-O2.expected
        ;;
    cache-corrupt)
        # truncated and damaged cache files are not used
        run build/t_libc-O2 > /dev/null 2>&1
        big=$(find "$d" -name '*.a64c' -size +100k | head -1)
        small=$(find "$d" -name '*.a64c' ! -path "$big" | head -1)
        truncate -s 1000 "$small"
        printf '\377\377\377\377\377\377\377\377' | dd of="$big" bs=1 seek=100000 conv=notrunc 2>/dev/null
        run build/t_libc-O2 > build/$1.out 2> build/$1.err; echo "exit $?" >> build/$1.out
        grep -E 'not valid|damaged' build/$1.err
        cmp -s build/$1.out build/t_libc-O2.expected && grep -q 'not valid' build/$1.err && grep -q 'damaged' build/$1.err
        ;;
    cache-concurrent)
        # several processes filling the same cache at once, then using it
        for k in 1 2 3 4; do (run build/t_threads-O2 > build/$1.out$k 2>/dev/null; echo "exit $?" >> build/$1.out$k) & done
        wait
        run build/t_threads-O2 > build/$1.out5 2> build/$1.err5; echo "exit $?" >> build/$1.out5
        ok=0
        for k in 1 2 3 4 5; do cmp -s build/$1.out$k build/t_threads-O2.expected || ok=1; done
        echo "$(find "$d" -name '*.a64c' | wc -l) cache files, $(find "$d" -name '.tmp-*' | wc -l) temporary files, then $(used build/$1.err5) cached blocks used"
        [ $ok = 0 ] && [ -z "$(find "$d" -name '.tmp-*')" ] && [ "$(used build/$1.err5)" -gt 500 ]
        ;;
    cache-smc)
        # code rewritten in a cached page of the program's text
        run build/t_smcfile-O2 > build/$1.out1 2>/dev/null; echo "exit $?" >> build/$1.out1
        run build/t_smcfile-O2 > build/$1.out2 2> build/$1.err2; echo "exit $?" >> build/$1.out2
        echo "second run: $(used build/$1.err2) cached blocks used"
        cmp -s build/$1.out1 build/t_smcfile-O2.expected && cmp -s build/$1.out2 build/t_smcfile-O2.expected && [ "$(used build/$1.err2)" -gt 100 ]
        ;;
    cache-pretranslate)
        # libc translated ahead of time, then used by a program's first run
        A64RV_CACHE=$d $A64RV --pretranslate sysroot/lib/aarch64-linux-gnu/libc.so.6
        run build/t_libc-O2 > build/$1.out 2> build/$1.err; echo "exit $?" >> build/$1.out
        echo "first run: $(used build/$1.err) cached blocks used"
        cmp -s build/$1.out build/t_libc-O2.expected && [ "$(used build/$1.err)" -gt 300 ]
        ;;
    esac
}

# Processes a test left behind: everything still running with the test's own HOME (each cc-*
# and cx-* test has a new one) after a short grace period. They are listed and killed, and
# the test fails. Prints nothing and returns 0 when there are none.
leftovers() { # home
    k=0
    while :; do
        pids=$(grep -lzx "HOME=$1" /proc/[0-9]*/environ 2>/dev/null | sed 's|^/proc/||; s|/environ$||' | grep -vx "$$")
        [ -z "$pids" ] && return 0
        [ $k -ge 20 ] && break
        k=$((k + 1)); sleep 0.1
    done
    for p in $pids; do
        echo "     left behind: pid $p: $(tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null | cut -c1-120)"
        kill -9 "$p" 2>/dev/null
    done
    return 1
}

report() { # name ms ok
    if [ "$3" = ok ]; then
        pass=$((pass + 1)); printf 'PASS %-18s %6d ms\n' "$1" "$2"
    else
        fail=$((fail + 1)); failed="$failed $1"; printf 'FAIL %-18s %6d ms\n' "$1" "$2"
    fi
}

tests="$*"
if [ -z "$tests" ]; then
    tests="$(cd build && ls *.expected | sed 's/\.expected$//')"
    [ -d sysroot ] && tests="$tests $(coreutils_tests | cut -d'|' -f1)"
    [ -d sysroot ] && [ -f build/t_exec-O2 ] && tests="$tests launch-argv0 launch-env launch-t_exec"
    [ -x sysroot/usr/bin/yes ] && tests="$tests sig-pipe"
    [ -f build/t_libc-O2 ] && [ -f build/t_smcfile-O2 ] && tests="$tests cache-hit cache-change cache-corrupt cache-concurrent cache-smc cache-pretranslate"
    [ -n "$CLAUDE" ] && [ -d sysroot ] && tests="$tests $(claude_tests | cut -d'|' -f1)"
    [ -n "$LAUNCHER" ] && [ -d sysroot ] && tests="$tests $(launcher_tests | cut -d'|' -f1)"
    [ -f "$CODEX_DIR/codex.arm64" ] && [ -x "$CODEX_DIR/codex" ] && tests="$tests $(codex_tests | cut -d'|' -f1)"
fi
for t in $tests; do
    case $t in
    cx-*)
        line=$(codex_tests | grep "^$t|")
        cmd=$(echo "$line" | cut -d'|' -f2)
        re=$(echo "$line" | cut -d'|' -f3)
        want=$(echo "$line" | cut -d'|' -f4)
        work=$(mktemp -d "$(pwd)/build/cx-work.XXXXXX")
        home=$(mktemp -d "$(pwd)/build/cx-home.XXXXXX")
        start=$(date +%s%N)
        (cd "$work" && env HOME="$home" CX="$(cd "$CODEX_DIR" && pwd)/codex" CODEX_DIR="$(cd "$CODEX_DIR" && pwd)" bash -c "$cmd") > build/$t.out 2> build/$t.err < /dev/null
        status=$?
        end=$(date +%s%N)
        left=$(leftovers "$home")
        rm -rf "$home" "$work"
        ms=$(( (end - start) / 1000000 ))
        if [ -n "$left" ]; then
            report $t $ms bad
            echo "$left"
        elif grep -qE "$re" build/$t.out build/$t.err && { [ "$want" = - ] || [ "$status" = "$want" ]; }; then
            report $t $ms ok
        else
            report $t $ms bad
            echo "     exit $status (want $want), output:"; tail -3 build/$t.out; tail -3 build/$t.err
        fi
        continue
        ;;
    cache-*)
        start=$(date +%s%N)
        if cache_test $t > build/$t.log 2>&1; then r=ok; else r=bad; fi
        end=$(date +%s%N)
        report $t $(( (end - start) / 1000000 )) $r
        sed 's/^/     /' build/$t.log | head -5
        continue
        ;;
    cc-launch-*|cc-ugrep*|cc-rg*|cc-bfs*)
        line=$(launcher_tests | grep "^$t|")
        cmd=$(echo "$line" | cut -d'|' -f2)
        re=$(echo "$line" | cut -d'|' -f3)
        want=$(echo "$line" | cut -d'|' -f4)
        home=$(mktemp -d /tmp/a64rv-cc-home.XXXXXX)
        start=$(date +%s%N)
        env -u A64RV_SYSROOT HOME=$home bash -c "$cmd" > build/$t.out 2> build/$t.err < /dev/null
        status=$?
        end=$(date +%s%N)
        left=$(leftovers "$home")
        rm -rf "$home"
        ms=$(( (end - start) / 1000000 ))
        if [ -n "$left" ]; then
            report $t $ms bad
            echo "$left"
        elif grep -qE "$re" build/$t.out && [ "$status" = "$want" ]; then
            report $t $ms ok
        else
            report $t $ms bad
            echo "     exit $status (want $want), output:"; head -5 build/$t.out; head -3 build/$t.err
        fi
        continue
        ;;
    cc-*)
        line=$(claude_tests | grep "^$t|")
        args=$(echo "$line" | cut -d'|' -f2)
        re=$(echo "$line" | cut -d'|' -f3)
        want=$(echo "$line" | cut -d'|' -f4)
        envs=$(echo "$line" | cut -d'|' -f5)
        home=$(mktemp -d /tmp/a64rv-cc-home.XXXXXX)
        start=$(date +%s%N)
        # shellcheck disable=SC2086
        env HOME=$home $envs $A64RV $CLAUDE $args > build/$t.out 2> build/$t.err < /dev/null
        status=$?
        end=$(date +%s%N)
        left=$(leftovers "$home")
        rm -rf "$home"
        ms=$(( (end - start) / 1000000 ))
        if [ -n "$left" ]; then
            report $t $ms bad
            echo "$left"
        elif grep -qE "$re" build/$t.out && [ "$status" = "$want" ]; then
            report $t $ms ok
        else
            report $t $ms bad
            echo "     exit $status (want $want), output:"; head -5 build/$t.out
        fi
        continue
        ;;
    sig-*)
        # signal dispositions the guest inherits: yes | head ends yes with SIGPIPE
        printf 'y\nstatus 141\n' > build/$t.expected
        start=$(date +%s%N)
        bash -c "set -o pipefail; $A64RV sysroot/usr/bin/yes | head -1; echo status \$?" > build/$t.out 2> build/$t.err
        end=$(date +%s%N)
        ;;
    launch-*)
        # a launcher: a copy of a64rv named tlaunch, its program next to it as
        # tlaunch.arm64, the root found as ./sysroot next to it
        cp "$A64RV" tlaunch && cp build/t_exec-O2 tlaunch.arm64
        if [ $t = launch-argv0 ]; then
            printf 'child argv0=foo self=tlaunch env=(none) args: [z]\nexit 3\n' > build/$t.expected
            set -- -c 'exec -a foo ./tlaunch child z'
        elif [ $t = launch-env ]; then
            # tlaunch.env adds to the environment (a variable that is set already wins)
            printf '# comment\nT_EXEC_ENV=from-the-file\nHOME=/not-used\n' > tlaunch.env
            printf 'child argv0=foo self=tlaunch env=from-the-file args:\nexit 3\n' > build/$t.expected
            set -- -c 'exec -a foo ./tlaunch child'
        else
            sed 's/self=t_exec/self=tlaunch/' build/t_exec-O2.expected > build/$t.expected
            set -- -c 'exec ./tlaunch'
        fi
        start=$(date +%s%N)
        env -u A64RV_SYSROOT bash "$@" > build/$t.out 2> build/$t.err; echo "exit $?" >> build/$t.out
        end=$(date +%s%N)
        rm -f tlaunch tlaunch.arm64 tlaunch.env
        ;;
    cu-*)
        cmd=$(coreutils_tests | grep "^$t|" | cut -d'|' -f2-)
        sh -c "$cmd" > build/$t.expected 2>/dev/null; echo "exit $?" >> build/$t.expected
        start=$(date +%s%N)
        sh -c "$A64RV $cmd" > build/$t.out 2> build/$t.err; echo "exit $?" >> build/$t.out
        end=$(date +%s%N)
        rm -f build/$t.expected.keep
        ;;
    *)
        case $t in
            t_sys-O1) set -- one "two words" ;;
            rust_std) set -- one two ;;
            *) set -- ;;
        esac
        start=$(date +%s%N)
        T_SYS_MARKER=1 $A64RV build/$t "$@" > build/$t.out 2> build/$t.err
        echo "exit $?" >> build/$t.out
        end=$(date +%s%N)
        ;;
    esac
    ms=$(( (end - start) / 1000000 ))
    if cmp -s build/$t.out build/$t.expected; then
        report $t $ms ok
    else
        report $t $ms bad
        diff build/$t.expected build/$t.out | head -20
        head -5 build/$t.err
    fi
    if [ -s build/$t.err ]; then sed 's/^/     stderr: /' build/$t.err | head -3; fi
    case $t in cu-*) rm -f build/$t.expected ;; esac
done
echo "$pass passed, $fail failed${failed:+:$failed}"
[ $fail -eq 0 ]
