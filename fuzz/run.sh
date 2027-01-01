#!/usr/bin/env bash
# Gives random bytes to the parts of the runtime that read strangers' bytes
# (fuzz.c), each for some seconds, and stops at the first one that breaks.
#
#     fuzz/run.sh [seconds] [target...]
#
# Needs Clang with libFuzzer (`clang` and `libclang-rt-18-dev`), named by
# CLANG. What was learned is kept in fuzz/work (not committed), so that the
# next run goes on from there; an input that broke a target is written there
# too, as `<target>-crash-...`: run `fuzz/work/<target> <file>` to see it again.
set -euo pipefail
cd "$(dirname "$0")"
seconds=${1:-60}
shift || true
targets=("$@")
if [ ${#targets[@]} = 0 ]; then
    targets=(request multipart frame json unzip gunzip html image regex)
fi
clang=${CLANG:-clang-18}
mkdir -p work
# The libraries the runtime calls, compiled once.
if [ ! -e work/libraries.a ]; then
    mkdir -p work/libraries
    sources=(../runtime/webp/{src/{dec,dsp,enc,utils},sharpyuv}/*.c
        ../runtime/mbedtls/library/*.c ../runtime/tls.c ../runtime/argon2.c)
    compile() {
        "$1" -c -O1 -g -w -fsanitize=address,fuzzer-no-link -I../runtime/webp \
            -I../runtime/mbedtls/include -I../runtime/mbedtls/library \
            "$2" -o "work/libraries/$(echo "$2" | tr -d . | tr / _).o"
    }
    export -f compile
    printf '%s\n' "${sources[@]}" |
        xargs -P "$(nproc)" -I{} bash -c 'compile "$@"' compile "$clang" {}
    ar rcs work/libraries.a work/libraries/*.o
fi
# (Nothing added to no pointer, and nothing copied from it, do no harm.)
for target in "${targets[@]}"; do
    "$clang" -O1 -g -std=c11 -w -fsanitize=address,undefined,fuzzer \
        -fno-sanitize-recover=undefined -fno-sanitize=pointer-overflow,nonnull-attribute -ffp-contract=off -I../runtime -I../runtime/stb \
        -I../runtime/webp "-DFUZZ=$target" fuzz.c work/libraries.a -lm -pthread -ldl \
        -o "work/$target"
    mkdir -p "work/$target-inputs"
    echo "== $target, for $seconds s"
    "work/$target" -max_total_time="$seconds" -timeout=10 -rss_limit_mb=4096 -max_len=8192 \
        -artifact_prefix="work/$target-" -print_final_stats=1 \
        "work/$target-inputs" seeds/"$target" > "work/$target.log" 2>&1 || {
        tail -50 "work/$target.log"
        exit 1
    }
    grep -E "^stat::number_of_executed|^#.*DONE" "work/$target.log"
done
