#!/bin/bash
# The tests on macOS and in the iOS simulator, run on your own Mac (Apple
# silicon): CI has no macOS jobs. The groups are those of the Linux jobs,
# with the same test files, read from .github/workflows/ci.yml.
#
#     scripts/test-mac.sh                    # everything
#     scripts/test-mac.sh language ios       # only these groups
#
# Groups: databases, language, tools, runtime, ios. Every group runs even
# when one before it fails; the last lines say which passed, and each
# group's output is kept in target/test-mac/<group>.log.
#
# Needs Homebrew, Rust, and Xcode with an iOS simulator for `ios`. Missing
# Homebrew packages are installed; wasi-sdk, wgpu-native and pgvector are
# kept in ~/Library/Caches/destrier-tests. Postgres and Redis are started for
# the run alone, on ports of their own and with empty data, and stopped at
# the end: your own servers are never touched.
set -euo pipefail
cd "$(dirname "$0")/.."

all="databases language tools runtime ios"
if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    sed -n '2,/^set /p' "$0" | sed '$d; s/^# \{0,1\}//'
    exit 0
fi
groups=${*:-$all}
for group in $groups; do
    case " $all " in
        *" $group "*) ;;
        *) echo "no group named $group (there are: $all)"; exit 2 ;;
    esac
done
if [ "$(uname -sm)" != "Darwin arm64" ]; then
    echo "this runs on a Mac with Apple silicon"
    exit 2
fi
for tool in brew cargo; do
    if ! command -v "$tool" > /dev/null; then
        echo "$tool is not installed"
        exit 2
    fi
done

wants() {
    case " $groups " in *" $1 "*) return 0 ;; *) return 1 ;; esac
}

# The test files of a group: its `tests:` line in the Linux jobs, which come
# first in ci.yml.
tests_of() {
    awk -v group="$1" '
        $1 == "-" && $2 == "group:" { found = ($3 == group && NF == 3) }
        found && $1 == "tests:" { sub(/^ *tests: */, ""); print; exit }
    ' .github/workflows/ci.yml
}

logs=target/test-mac
kept="$HOME/Library/Caches/destrier-tests"
# Short, as the path of a Postgres socket has to be.
work=$(mktemp -d /tmp/destrier-tests.XXXXXX)
mkdir -p "$logs" "$kept"
postgres_port=${DESTRIER_TEST_POSTGRES_PORT:-54329}
redis_port=${DESTRIER_TEST_REDIS_PORT:-63799}
postgres=
redis=
booted=
# shellcheck disable=SC2329 # called by the trap
clean_up() {
    if [ -n "$redis" ]; then kill "$redis" 2> /dev/null || true; fi
    if [ -n "$postgres" ]; then "$postgres/pg_ctl" -D "$work/pg" -m immediate stop > /dev/null || true; fi
    if [ -n "$booted" ]; then xcrun simctl shutdown "$booted" || true; fi
    rm -rf "$work"
}
trap clean_up EXIT
trap 'exit 130' INT TERM

# The Mac stays awake until the script ends.
caffeinate -i -w $$ &

# brew_install <package>...: those not installed yet.
brew_install() {
    local package
    for package in "$@"; do
        if ! brew list --versions "$package" > /dev/null; then
            echo "== installing $package"
            HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 brew install "$package"
        fi
    done
}

# download <url> <sha256> <file>
download() {
    curl -sSfL -o "$3" "$1"
    echo "$2  $3" | shasum -a 256 -c -
}

brew_install llvm@18 zstd
command -v node > /dev/null || brew_install node
LLVM_SYS_181_PREFIX=$(brew --prefix llvm@18)
export LLVM_SYS_181_PREFIX
LIBRARY_PATH="$(brew --prefix)/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
export LIBRARY_PATH
# As in CI: the compiler built with light optimisation, and the thread
# stress test (tests/parallel.rs) running each program 5 times.
export CARGO_PROFILE_DEV_OPT_LEVEL=1 CARGO_PROFILE_TEST_OPT_LEVEL=1
export DESTRIER_STRESS_RUNS="${DESTRIER_STRESS_RUNS:-5}"
# Objects of the test programs, kept from run to run.
export DESTRIER_CACHE="$kept/dst-cache" DESTRIER_CACHE_FILES=12000
mkdir -p "$DESTRIER_CACHE"

# Pages and the admin build WebAssembly with the wasi-sdk's clang.
wasi="$kept/wasi-sdk-25.0-arm64-macos"
if [ ! -d "$wasi" ]; then
    echo "== downloading the wasi-sdk"
    download https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-25/wasi-sdk-25.0-arm64-macos.tar.gz \
        e1e529ea226b1db0b430327809deae9246b580fa3cae32d31c82dfe770233587 "$work/wasi-sdk.tar.gz"
    mkdir "$work/wasi"
    tar xzf "$work/wasi-sdk.tar.gz" -C "$work/wasi"
    mv "$work/wasi/wasi-sdk-25.0-arm64-macos" "$wasi"
fi
export DESTRIER_WEB_CC="$wasi/bin/clang"

# tests/graphics.rs draws off screen: wgpu-native on Metal; ffmpeg for the
# video tests.
prepare_graphics() {
    local wgpu="$kept/wgpu-29.0.1.1"
    command -v ffmpeg > /dev/null || brew_install ffmpeg
    if [ ! -d "$wgpu" ]; then
        echo "== downloading wgpu-native"
        download https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/wgpu-macos-aarch64-release.zip \
            a5797a37b1adf720bcd5dcffb291edbbd5b7b14be0a3874c28e6393a655a7a3e "$work/wgpu.zip"
        unzip -q "$work/wgpu.zip" -d "$work/wgpu"
        mv "$work/wgpu" "$wgpu"
    fi
    export DESTRIER_GRAPHICS_LIBRARIES="$wgpu/lib"
}

# Postgres 17 with pgvector, and Redis, empty and for this run only.
prepare_databases() {
    local pg port
    for port in "$postgres_port" "$redis_port"; do
        if nc -z 127.0.0.1 "$port" 2> /dev/null; then
            echo "port $port is taken: name others with DESTRIER_TEST_POSTGRES_PORT and DESTRIER_TEST_REDIS_PORT"
            return 1
        fi
    done
    brew_install postgresql@17 redis
    pg="$(brew --prefix postgresql@17)/bin"
    # pgvector built for this Postgres, once (again after an upgrade of it).
    if [ ! -f "$("$pg/pg_config" --sharedir)/extension/vector.control" ]; then
        echo "== building pgvector"
        git clone --quiet --depth 1 --branch v0.8.0 https://github.com/pgvector/pgvector.git "$work/pgvector"
        make -C "$work/pgvector" PG_CONFIG="$pg/pg_config" > /dev/null
        make -C "$work/pgvector" PG_CONFIG="$pg/pg_config" install > /dev/null
    fi
    # Postgres on macOS does not start without a valid locale.
    export LC_ALL="${LC_ALL:-en_US.UTF-8}"
    "$pg/initdb" -D "$work/pg" -U postgres --locale-provider=builtin --builtin-locale=C.UTF-8 -E UTF8 > /dev/null
    "$pg/pg_ctl" -D "$work/pg" -l "$logs/postgres.log" -o "-p $postgres_port -k $work -h localhost" start > /dev/null
    postgres=$pg
    "$pg/psql" -q -h "$work" -p "$postgres_port" -U postgres -c "CREATE USER destrier WITH PASSWORD 'secret' CREATEDB;"
    "$pg/createdb" -h "$work" -p "$postgres_port" -U postgres -O destrier destrier_test
    "$pg/psql" -q -h "$work" -p "$postgres_port" -U postgres -d destrier_test -c "CREATE EXTENSION vector;"
    "$(brew --prefix redis)/bin/redis-server" --port "$redis_port" --bind 127.0.0.1 --save "" \
        --appendonly no --dir "$work" > "$logs/redis.log" &
    redis=$!
    export DESTRIER_POSTGRES_URL="postgres://destrier:secret@localhost:$postgres_port/destrier_test"
    export DESTRIER_REDIS_URL="redis://localhost:$redis_port/15"
}

# A booted iPhone simulator: the one already running, or else the newest,
# shut down again at the end.
prepare_ios() {
    local found
    found=$(xcrun simctl list devices available -j | python3 -c '
import json, sys
devices = json.load(sys.stdin)["devices"]
found = [d for runtime, listed in devices.items() if "iOS" in runtime for d in listed if d["name"].startswith("iPhone")]
running = [d for d in found if d["state"] == "Booted"]
if found: print((running or found)[-1]["udid"], "running" if running else "off")')
    if [ -z "$found" ]; then
        echo "there is no iPhone simulator: add one in Xcode (Settings, Components)"
        return 1
    fi
    export DESTRIER_IOS_SIMULATOR="${found% *}"
    if [ "${found#* }" = off ]; then
        xcrun simctl boot "$DESTRIER_IOS_SIMULATOR"
        booted=$DESTRIER_IOS_SIMULATOR
    fi
    xcrun simctl bootstatus "$DESTRIER_IOS_SIMULATOR" > /dev/null
}

# The `run/` cases in the simulator, then an app installed and looked at,
# and HTTPS checked by the system's trust store.
run_ios() {
    local result=0
    DESTRIER_CASES_IOS=1 cargo test --no-fail-fast --test cases || result=1
    cargo build || return 1
    scripts/ios-simulator-app.sh || result=1
    scripts/ios-simulator-https.sh || result=1
    return $result
}

run_group() {
    if [ "$1" = ios ]; then
        run_ios
    else
        local tests
        tests=$(tests_of "$1")
        if [ -z "$tests" ]; then
            echo "ci.yml has no test group named $1"
            return 1
        fi
        # shellcheck disable=SC2086 # one word per argument
        cargo test --no-fail-fast $tests
    fi
}

if wants databases; then prepare_databases; fi
if wants runtime; then prepare_graphics; fi
if wants ios; then prepare_ios; fi

changes=
if [ -n "$(git status --porcelain)" ]; then changes=", with changes not committed"; fi
commit="$(git rev-parse --short HEAD)$changes"
summary=
failed=0
for group in $groups; do
    echo
    echo "== $group"
    start=$SECONDS
    # A pipeline as an `if` condition: `pipefail` gives the group's result.
    if run_group "$group" 2>&1 | tee "$logs/$group.log"; then
        result=passed
    else
        result="FAILED (see $logs/$group.log)"
        failed=1
    fi
    summary="$summary$(printf '%-10s %3d min  %s' "$group" $(((SECONDS - start + 30) / 60)) "$result")
"
done
echo
echo "== macOS $(sw_vers -productVersion), commit $commit"
printf '%s' "$summary"
exit $failed
