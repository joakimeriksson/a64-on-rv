#!/bin/sh
# Build the AArch64 test programs (guest/) and their expected output.
#
# The AArch64 Linux binaries are compiled with clang (--target=aarch64-linux-gnu, freestanding)
# and linked with rust-lld from the Rust toolchain; no AArch64 sysroot is needed. Each C test
# is also compiled for the development host and run there to produce guest/build/<test>.expected
# (stdout and exit status); on an AArch64 host this is the same program run natively.
# Several of them use AArch64 inline assembly, so on another host (an x86-64 CI runner) the
# reference output recorded on AArch64 hardware in guest/expected/ is used instead; on an
# AArch64 host the script checks that the recorded output is still what the host prints.
set -eu
cd "$(dirname "$0")/.."
OUT=guest/build
rm -rf "$OUT"; mkdir -p "$OUT"

TOOLCHAIN_BIN=${TOOLCHAIN_BIN:-$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin}
LLD="$TOOLCHAIN_BIN/rust-lld"
[ -x "$LLD" ] || { echo "rust-lld not found at $LLD (set TOOLCHAIN_BIN)" >&2; exit 1; }
CC=${CC:-clang}
HOSTCC=${HOSTCC:-cc}
case $(uname -m) in aarch64 | arm64) AARCH64_HOST=1 ;; *) AARCH64_HOST= ;; esac
# hostref name cmd...: the reference output of test <name> into $OUT/<name>.hostout
hostref() {
    name=$1; shift
    if [ -n "$AARCH64_HOST" ]; then
        set +e
        "$@" > $OUT/$name.hostout
        echo "exit $?" >> $OUT/$name.hostout
        set -e
        cmp -s $OUT/$name.hostout guest/expected/$name.expected ||
            echo "warning: $name's output on this host differs from guest/expected/$name.expected (update it?)" >&2
    else
        cp guest/expected/$name.expected $OUT/$name.hostout
    fi
}

CFLAGS="--target=aarch64-linux-gnu -ffreestanding -nostdlib -fno-stack-protector -mgeneral-regs-only -fno-asynchronous-unwind-tables -Wall -Wno-unused-function"

link() { # out objs...
    out=$1; shift
    "$LLD" -flavor gnu -static -o "$out" "$@"
}
link_pie() {
    out=$1; shift
    "$LLD" -flavor gnu -static -pie --no-dynamic-linker -o "$out" "$@"
}

# hello world, as ET_EXEC and as static-PIE
$CC $CFLAGS -c guest/hello.S -o $OUT/hello.o
link $OUT/hello $OUT/hello.o
link_pie $OUT/hello-pie $OUT/hello.o
printf 'Hello, world!\n' > $OUT/hello.expected; echo "exit 0" >> $OUT/hello.expected
cp $OUT/hello.expected $OUT/hello-pie.expected

build_c() { # name opt [pie]
    name=$1; opt=$2; pie=${3:-}
    if [ -n "$pie" ]; then pic=-fpie; suffix=-pie; else pic=-fno-pic; suffix=; fi
    bin=$OUT/$name$opt$suffix
    for src in rt_linux rt_common $name; do
        $CC $CFLAGS $pic $opt -c guest/$src.c -o $OUT/$src$opt$suffix.o
    done
    if [ -n "$pie" ]; then
        link_pie $bin $OUT/rt_linux$opt$suffix.o $OUT/rt_common$opt$suffix.o $OUT/$name$opt$suffix.o
    else
        link $bin $OUT/rt_linux$opt$suffix.o $OUT/rt_common$opt$suffix.o $OUT/$name$opt$suffix.o
    fi
}

# Self-checking and host-diffed tests
for t in t_flags t_mem t_muldiv; do
    for opt in -O0 -O2; do
        build_c $t $opt
    done
    build_c $t -O2 pie
    # expected output from the host build of the same source
    [ -z "$AARCH64_HOST" ] || $HOSTCC -O1 -w -o $OUT/$t.host guest/rt_host.c guest/rt_common.c guest/$t.c
    hostref $t $OUT/$t.host
    for v in -O0 -O2 -O2-pie; do cp $OUT/$t.hostout $OUT/$t$v.expected; done
done

# benchmark (also built natively on the board by scripts/bench-board.sh)
build_c bench -O2

# Linux-specific tests with fixed expected output
for t in t_sys t_undef t_segv; do
    build_c $t -O1
    cp guest/expected/$t.expected $OUT/$t-O1.expected
done
# Dynamically linked glibc programs, built against the Debian arm64 sysroot (fetch-sysroot.sh)
SYSROOT=${SYSROOT:-sysroot}
if [ -f "$SYSROOT/usr/lib/aarch64-linux-gnu/Scrt1.o" ]; then
    L=$SYSROOT/usr/lib/aarch64-linux-gnu
    build_dyn() { # name opt [extra flags]
        $CC --target=aarch64-linux-gnu --sysroot=$SYSROOT $2 ${3:-} -fPIE -mno-outline-atomics -Wall \
            -c guest/dyn/$1.c -o $OUT/$1$2.o
        "$LLD" -flavor gnu --sysroot=$SYSROOT -pie --dynamic-linker /lib/ld-linux-aarch64.so.1 \
            -o $OUT/$1$2 $L/Scrt1.o $L/crti.o $OUT/$1$2.o -L$L -L$SYSROOT/lib/aarch64-linux-gnu \
            -lm -lpthread -lc $L/crtn.o
    }
    # expected output from the host build
    for t in t_libc t_threads t_signals; do
        for opt in -O0 -O2; do build_dyn $t $opt; done
        [ -z "$AARCH64_HOST" ] || $HOSTCC -O1 -w -o $OUT/$t.host guest/dyn/$t.c -lm -lpthread
        hostref $t $OUT/$t.host
        for v in -O0 -O2; do cp $OUT/$t.hostout $OUT/$t$v.expected; done
    done
    # the cryptographic extension: expected output from the host build (an AArch64 Mac has
    # these instructions)
    CRYPTO="-march=armv8.4-a+crypto+sha3"
    for opt in -O0 -O2; do build_dyn t_crypto $opt "$CRYPTO"; done
    if [ -n "$AARCH64_HOST" ] && $HOSTCC -O1 $CRYPTO -o $OUT/t_crypto.host guest/dyn/t_crypto.c 2>/dev/null; then
        hostref t_crypto $OUT/t_crypto.host
    else
        cp guest/expected/t_crypto.expected $OUT/t_crypto.hostout
    fi
    for v in -O0 -O2; do cp $OUT/t_crypto.hostout $OUT/t_crypto$v.expected; done
    # fixed expected output (AArch64 Linux only)
    for t in t_jit t_exec t_regs t_siglat t_smcfile t_seccomp t_forkstress t_smcrace; do
        for opt in -O0 -O2; do build_dyn $t $opt; cp guest/expected/$t.expected $OUT/$t$opt.expected; done
    done
else
    echo "note: no sysroot at $SYSROOT (scripts/fetch-sysroot.sh); skipping the glibc tests" >&2
fi

# Rust std program (static musl), if the aarch64-unknown-linux-musl target is installed
if rustc --print sysroot >/dev/null 2>&1 && [ -d "$(rustc --print sysroot)/lib/rustlib/aarch64-unknown-linux-musl" ]; then
    (cd guest/rust_std && \
     RUSTFLAGS="-C target-feature=+crt-static -C link-self-contained=yes" \
     cargo build -q --release --target aarch64-unknown-linux-musl \
        --config 'target.aarch64-unknown-linux-musl.linker="rust-lld"' && \
     { [ -z "$AARCH64_HOST" ] || cargo build -q --release; })
    cp guest/rust_std/target/aarch64-unknown-linux-musl/release/rust_std $OUT/rust_std
    hostref rust_std guest/rust_std/target/release/rust_std one two
    mv $OUT/rust_std.hostout $OUT/rust_std.expected
else
    echo "note: aarch64-unknown-linux-musl not installed; skipping the Rust std test" >&2
fi
echo "built: $(ls $OUT | grep -v '\.' | tr '\n' ' ')"
