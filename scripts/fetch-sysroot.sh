#!/bin/sh
# Download Debian bookworm arm64 packages from deb.debian.org and unpack them into a guest
# sysroot (no root needed: the .debs are unpacked with dpkg-deb, or ar and tar; nothing is
# installed). The packages are checked against Debian's signed release file (see
# install.sh, which does the work).
#
#   usage: fetch-sysroot.sh [sysroot-dir] [cache-dir]
#   default sysroot: sysroot/ in the repository (ignored by git), cache: sysroot-cache/
#
# Runtime packages: glibc (libc6) and what coreutils needs. Build packages: libc6-dev and
# linux-libc-dev, for compiling the dynamically linked C test against glibc.
set -eu
cd "$(dirname "$0")/.."
PACKAGES=${PACKAGES:-"libc6 libgcc-s1 coreutils libacl1 libattr1 libselinux1 libpcre2-8-0 libgmp10 libc6-dev linux-libc-dev"}
exec sh scripts/install.sh --sysroot-only "${1:-sysroot}" --cache "${2:-sysroot-cache}" --packages "$PACKAGES"
