#!/bin/sh
# Checks a release build of `dst` before it is published: it prints its
# version, links only to libraries every Linux or macOS system has, and builds
# and runs programs (one using the sql module) that link only to those too.
#
#     scripts/check-release.sh target/release/dst [expected version line]
set -eu

dst=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
expected=${2:-}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

version=$("$dst" --version)
echo "$version"
if [ -n "$expected" ] && [ "$version" != "$expected" ]; then
    echo "error: expected \`$expected\`" >&2
    exit 1
fi

# The shared libraries a binary needs, one a line.
libraries() {
    case $(uname -s) in
        Linux) readelf -d "$1" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' ;;
        Darwin) otool -L "$1" | tail -n +2 | awk '{print $1}' ;;
    esac
}

# Fails if a binary needs a library outside the system's own.
only_system_libraries() {
    libraries "$1" | while read -r library; do
        case $(uname -s):$library in
            Linux:libc.so.* | Linux:libm.so.* | Linux:libgcc_s.so.* | Linux:ld-linux*) ;;
            Linux:libpthread.so.* | Linux:libdl.so.* | Linux:librt.so.*) ;;
            Darwin:/usr/lib/* | Darwin:/System/*) ;;
            *)
                echo "error: $1 needs $library, which is not part of every system" >&2
                exit 1
                ;;
        esac
    done
    echo "$(basename "$1") needs: $(libraries "$1" | tr '\n' ' ')"
}

only_system_libraries "$dst"
if [ "$(uname -s)" = Linux ]; then
    echo "newest glibc symbol: $(objdump -T "$dst" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)"
fi

cd "$work"
cat > hello.dst <<'MUR'
print("Hello, world")
MUR
cat > shop.dst <<'MUR'
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table User {
        name: String
        age: Int
    }
}

fun run() -> Unit ! SqlError {
    User.create("Ana", 31)!
    User.create("Ben", 17)!
    print("{User.filter(User.age >= 18).count()!} adult")
}

run()!
MUR
"$dst" build hello.dst
"$dst" build shop.dst
test "$(./hello)" = "Hello, world"
test "$(./shop)" = "1 adult"
only_system_libraries ./hello
only_system_libraries ./shop
test "$("$dst" run hello.dst)" = "Hello, world"
echo "release check passed"
