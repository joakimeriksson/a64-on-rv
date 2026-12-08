#!/bin/sh
# Run the whole-program test suite (run-tests.sh) on an emulated VisionFive 2: sbc-emu's
# `--board visionfive2` (github.com/joakimeriksson/sbc-emu), booted directly with its own
# fixture (OpenSBI, Alpine's mainline kernel, a BusyBox initramfs). This is how CI runs the
# suite on RISC-V; the real board (scripts/test-board.sh) stays the reference.
#
#   usage: SBC_EMU=path/to/sbc-emu FIXTURE=dir scripts/ci-vf2.sh
#
#   SBC_EMU   the sbc-emu binary
#   FIXTURE   the output of sbc-emu's scripts/visionfive2-fixture.sh (Image, fw_dynamic.bin,
#             jh7110-starfive-visionfive-2-v1.3b.dtb, initramfs.cpio.gz)
#   WORK      scratch directory (default build/ci-vf2)
#   RV_CACHE  download cache for the riscv64 packages (default sysroot-cache-riscv64)
#   RAM_MB    the emulated board's RAM (default 4096)
#   TIMEOUT   host seconds before the run is given up (default 2400)
#   STRESS_RUNS  runs of the fork stress test (t_forkstress with 300 children, cache off
#             and on in turn) after the suite (default 4)
#
# Needs, built beforehand: target/riscv64gc-unknown-linux-musl/release/a64rv,
# guest/build (scripts/build-guests.sh) and sysroot/ (scripts/fetch-sysroot.sh).
#
# The guest's userland for the tests is a minimal Debian trixie riscv64 root (GNU coreutils,
# bash, dash, diffutils, findutils, grep, sed; checked against Debian's signed release file
# by install.sh), like the board's Debian: the cu-* tests compare the arm64 coreutils with
# native GNU ones, and the launcher tests start a64rv from native bash. The initramfs gets
# it, a64rv, build/ and the arm64 sysroot appended as a second cpio archive under /ci; the
# tests run chrooted there.
set -eu
cd "$(dirname "$0")/.."
: "${SBC_EMU:?set SBC_EMU to the sbc-emu binary}" "${FIXTURE:?set FIXTURE to the VisionFive 2 fixture directory}"
WORK=${WORK:-build/ci-vf2}
RV_CACHE=${RV_CACHE:-sysroot-cache-riscv64}
RAM_MB=${RAM_MB:-4096}
TIMEOUT=${TIMEOUT:-2400}
STRESS_RUNS=${STRESS_RUNS:-4}
A64RV=target/riscv64gc-unknown-linux-musl/release/a64rv
RV_PACKAGES="coreutils libacl1 libc6 libgcc-s1 libattr1 libcap2 libgmp10 libselinux1 libpcre2-8-0 libssl3t64 libzstd1 zlib1g libsystemd0 bash libtinfo6 base-files dash diffutils findutils grep sed netbase"
for f in "$A64RV" guest/build/hello sysroot/lib/ld-linux-aarch64.so.1 "$FIXTURE/Image" "$FIXTURE/initramfs.cpio.gz"; do
    [ -e "$f" ] || { echo "ci-vf2.sh: $f is missing" >&2; exit 1; }
done

rm -rf "$WORK"
mkdir -p "$WORK/initrd"
ROOT=$WORK/initrd/ci
DIST=trixie sh scripts/install.sh --sysroot-only "$ROOT" --cache "$RV_CACHE" --arch riscv64 --packages "$RV_PACKAGES"
# merged /usr (base-files would make these links when installed)
for d in bin sbin lib; do [ -e "$ROOT/$d" ] || ln -s usr/$d "$ROOT/$d"; done
[ -e "$ROOT/bin/sh" ] || ln -s dash "$ROOT/usr/bin/sh"
mkdir -p "$ROOT/proc" "$ROOT/sys" "$ROOT/dev" "$ROOT/tmp" "$ROOT/root" "$ROOT/etc/ssh"
chmod 1777 "$ROOT/tmp"
echo a64rv-ci > "$ROOT/etc/hostname"
printf '/bin/sh\n/usr/bin/sh\n/bin/bash\n/usr/bin/bash\n/bin/dash\n/usr/bin/dash\n' > "$ROOT/etc/shells"
printf '# placeholder for the cu-ls test\n' > "$ROOT/etc/ssh/ssh_config"

T=$ROOT/a64rv-test
mkdir -p "$T"
cp "$A64RV" scripts/run-tests.sh "$T/"
cp -R guest/build "$T/build"
cp -R sysroot "$T/sysroot"
printf '#!/bin/sh\nSTRESS_RUNS=%s\n' "$STRESS_RUNS" > "$ROOT/ci-run.sh"
cat >> "$ROOT/ci-run.sh" <<'EOF'
export PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root
unset LANG LC_ALL
cd /a64rv-test
echo "kernel: $(uname -r), $(grep -c ^processor /proc/cpuinfo) harts"
start=$(date +%s)
sh ./run-tests.sh
status=$?
echo "suite time: $(( $(date +%s) - start )) s (emulated clock)"
# the fork stress test at full size (300 children), with the translation cache off and on
export A64RV_SYSROOT=$PWD/sysroot
k=0
while [ $k -lt $STRESS_RUNS ]; do
    k=$((k + 1))
    if [ $((k % 2)) = 1 ]; then c=off; else rm -rf build/stress-cache; c=$PWD/build/stress-cache; fi
    out=$(A64RV_CACHE=$c timeout 600 ./a64rv build/t_forkstress-O2 100 2> build/stress.err)
    r=$?
    echo "fork stress $k (cache ${c##*/}): $out (exit $r)"
    [ $r = 0 ] || { status=1; head -3 build/stress.err; }
done
echo "A64RV_CI_STATUS=$status"
EOF
chmod 755 "$ROOT/ci-run.sh"

# the fixture's initramfs, padded to 4 bytes, then ours (uncompressed: quick to unpack)
INITRD=$WORK/initramfs.cpio
cp "$FIXTURE/initramfs.cpio.gz" "$INITRD"
pad=$(( (4 - $(wc -c < "$INITRD") % 4) % 4 ))
[ $pad = 0 ] || head -c $pad /dev/zero >> "$INITRD"
(cd "$WORK/initrd" && find . | LC_ALL=C sort | cpio -o -H newc -R 0:0 2> /dev/null) >> "$INITRD"
echo "initrd: $(( $(wc -c < "$INITRD") / 1048576 )) MiB"

# the serial script: boot, chroot into /ci, run the suite, wait for its end
cat > "$WORK/run.txt" <<'EOF'
wait-serial JH7110_BOOT_OK
serial mount -t proc proc /ci/proc; mount -t sysfs sysfs /ci/sys; mount -o bind /dev /ci/dev; mount -t tmpfs tmpfs /ci/tmp; chroot /ci /ci-run.sh; echo A64RV_CI_""DONE\n
wait-serial A64RV_CI_DONE
quit
EOF
LOG=$WORK/serial.log
start=$(date +%s)
"$SBC_EMU" run --board visionfive2 --ram-mb "$RAM_MB" --net none \
    --firmware "$FIXTURE/fw_dynamic.bin" --kernel "$FIXTURE/Image" \
    --dtb "$FIXTURE/jh7110-starfive-visionfive-2-v1.3b.dtb" --initrd "$INITRD" \
    --script "$WORK/run.txt" --timeout "$TIMEOUT" < /dev/null 2>&1 | tee "$LOG"
echo "host time: $(( $(date +%s) - start )) s"
tr -d '\r' < "$LOG" > "$LOG.txt"
grep -q '^A64RV_CI_STATUS=0$' "$LOG.txt" && grep -Eq '^[0-9]+ passed, 0 failed$' "$LOG.txt"
