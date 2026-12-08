#!/bin/sh
# Compare guest/bench.c run under the translator with the same source compiled natively
# (gcc -O2 on the board). Run test-board.sh first (it copies the translator and build/).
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
# shellcheck disable=SC2086
ssh $OPTS "$BOARD" "mkdir -p $BOARD_DIR/native"
# shellcheck disable=SC2086
scp -q $OPTS guest/bench.c guest/rt.h guest/rt_host.c guest/rt_common.c "$BOARD:$BOARD_DIR/native/"
# shellcheck disable=SC2086
ssh $OPTS "$BOARD" "cd $BOARD_DIR && gcc -O2 -o native/bench native/bench.c native/rt_host.c native/rt_common.c && \
  for part in loop sha sort fib; do \
    s=\$(date +%s%N); ./native/bench \$part > /dev/null; m=\$(date +%s%N); ./a64rv build/bench-O2 \$part > /dev/null; e=\$(date +%s%N); \
    printf '%-5s native %5d ms   translated %5d ms\n' \$part \$(( (m - s) / 1000000 )) \$(( (e - m) / 1000000 )); \
  done"
