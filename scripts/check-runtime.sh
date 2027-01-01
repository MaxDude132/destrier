#!/usr/bin/env bash
# Compiles the runtime with the C compilers' warnings, any of which is an
# error: every part of it, in programs using each.
#
#     scripts/check-runtime.sh [dst]
#
# Needs GCC, and Clang with WebAssembly for the pages (see docs/installing.md).
# `dst` compiles the runtime of each program it builds and shows nothing when
# that works, warnings included: this is where they are seen.
set -euo pipefail
cd "$(dirname "$0")/.."
dst=${1:-target/release/dst}
cases=tests/cases/run
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Left out: parameters and functions some programs do not use, comparing
# signed with unsigned (sizes the C library counts both ways), structures
# filled in part, texts cut to their place on purpose, and GCC's guesses
# about `longjmp`.
export DESTRIER_RUNTIME_FLAGS="-Wall -Wextra -Werror -Wno-unused-parameter -Wno-unused-function \
    -Wno-sign-compare -Wno-missing-field-initializers -Wno-format-truncation \
    -Wno-clobbered -Wno-unknown-warning-option"
export DESTRIER_RUNTIME_WHOLE=1 DESTRIER_CACHE=off

check() {
    echo "$*"
    rm -rf "$work/program"  # (a page is a folder)
    "$dst" build -o "$work/program" "$@" < /dev/null
}

programs=(
    examples/spinning_cube.dst        # graphics, sound, websockets
    examples/task_board.dst           # the server, its security
    $cases/sound_encode_mp3.dst
    $cases/images_webp.dst
    $cases/gzip_module.dst
    $cases/html_pages.dst
    $cases/network_sockets.dst
    $cases/metrics_and_spans.dst
    $cases/sql_atomic.dst             # SQL, and Redis with it
    tests/mail/contact.dst
)
for program in "${programs[@]}"; do
    check "$program"
done
check --target web examples/counter.dst
check --target web examples/spinning_cube.dst
echo "no warnings"
