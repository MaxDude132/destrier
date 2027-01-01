#!/usr/bin/env bash
# Runs the tests whose programs read and keep the most memory with the
# runtime under AddressSanitizer: a program that reads past an object, or one
# already freed, stops with where.
#
#     scripts/sanitize.sh [more arguments for cargo test]
#
# The sanitizer watches the runtime's C code (the allocator is the system's
# then), not the code `dst` generates, which has no bounds of its own to check.
# Needs GCC's or Clang's libasan, and what the tests need.
set -euo pipefail
cd "$(dirname "$0")/.."
export DESTRIER_SANITIZE=address
# Left to the runtime: its own stack for signals, and a stack overflow's
# message. Programs are stopped in the middle on purpose, so what they leave
# is no leak. One test puts a library before the program's.
export ASAN_OPTIONS=detect_leaks=0:use_sigaltstack=0:handle_segv=0:verify_asan_link_order=0
cargo test --no-fail-fast --test cases --test http --test server --test server_auth \
    --test uploads --test websocket_client --test mail --test oauth --test sound "$@"
