#!/bin/sh
# Build the translator (riscv64, static musl) and the AArch64 tests on this machine, copy
# them to a RISC-V Linux board over ssh and run the tests there. If the board directory has
# the linux-arm64 Claude Code binary as ./claude, it is renamed to ./claude.arm64 and
# ./claude becomes its launcher (a copy of a64rv).
#
# Settings (environment): BOARD (required), BOARD_DIR, BOARD_SSH_OPTS, see the usage below;
# CODEX_DIR, a directory on the board with OpenAI's Codex CLI (codex.arm64), to refresh its
# launcher there and run the cx-* tests.
set -eu
cd "$(dirname "$0")/.."
if [ -z "${BOARD:-}" ]; then
    echo "usage: BOARD=user@host [BOARD_DIR=dir] [BOARD_SSH_OPTS='-i key ...'] $0" >&2
    echo "  BOARD          ssh destination of the RISC-V board (required)" >&2
    echo "  BOARD_DIR      working directory there, relative to the remote home (default a64-on-rv)" >&2
    echo "  BOARD_SSH_OPTS extra ssh/scp options (default: none; your ssh config applies)" >&2
    exit 2
fi
BOARD_DIR=${BOARD_DIR:-a64-on-rv}
OPTS=${BOARD_SSH_OPTS:-}

cargo build --release --target riscv64gc-unknown-linux-musl
./scripts/build-guests.sh
# shellcheck disable=SC2086
ssh $OPTS "$BOARD" "rm -rf $BOARD_DIR/build && mkdir -p $BOARD_DIR/build"
# (a64rv through a new name and a rename: a running copy keeps its file)
# shellcheck disable=SC2086
scp -q $OPTS target/riscv64gc-unknown-linux-musl/release/a64rv "$BOARD:$BOARD_DIR/a64rv.new"
# shellcheck disable=SC2086
scp -q $OPTS scripts/run-tests.sh scripts/cc-timing.py "$BOARD:$BOARD_DIR/"
# The Claude Code launcher: the AArch64 binary becomes claude.arm64 and ./claude a copy of
# the translator that runs it (see the README, "Running Claude Code").
# shellcheck disable=SC2086
ssh $OPTS "$BOARD" "cd $BOARD_DIR && mv a64rv.new a64rv && \
  if [ -f claude ] && [ ! -e claude.arm64 ] && [ \"\$(od -An -tx1 -j18 -N2 claude | tr -d ' ')\" = b700 ]; then mv claude claude.arm64; fi && \
  if [ -f claude.arm64 ]; then cp a64rv claude.new && mv claude.new claude; fi && \
  if [ -n '${CODEX_DIR:-}' ] && [ -f '${CODEX_DIR:-}/codex.arm64' ]; then cp a64rv '${CODEX_DIR:-}/codex.new' && mv '${CODEX_DIR:-}/codex.new' '${CODEX_DIR:-}/codex'; fi"
# shellcheck disable=SC2086
scp -q $OPTS $(ls guest/build/* | grep -v -e '\.o$' -e '\.host$' -e '\.hostout$' -e '\.out$' -e '\.err$') "$BOARD:$BOARD_DIR/build/"
# The arm64 sysroot (scripts/fetch-sysroot.sh), copied once; delete the remote
# $BOARD_DIR/sysroot/.copied to copy it again.
if [ -d sysroot ]; then
    # shellcheck disable=SC2086
    if ! ssh $OPTS "$BOARD" "test -f $BOARD_DIR/sysroot/.copied"; then
        # shellcheck disable=SC2086
        tar -C sysroot -cf - . | ssh $OPTS "$BOARD" "mkdir -p $BOARD_DIR/sysroot && tar -C $BOARD_DIR/sysroot -xf - && touch $BOARD_DIR/sysroot/.copied"
    fi
fi
# shellcheck disable=SC2086
ssh $OPTS "$BOARD" "cd $BOARD_DIR && CODEX_DIR='${CODEX_DIR:-}' sh ./run-tests.sh $*"
