#!/bin/sh
# Builds the LLVM that release builds of `dst` link statically: LLVM 18 with
# only the X86 and AArch64 targets and none of the optional libraries (zlib,
# zstd, terminfo, libxml2, libffi), so `dst` needs nothing beyond the C
# library at run time. Used by .github/workflows/release.yml, which caches the
# result; it also works on a Linux or macOS machine.
#
#     scripts/build-llvm.sh <install folder>
#
# Needs cmake, ninja, Python 3, a C++ compiler, curl and xz. Takes 30 to 90 minutes.
set -eu

version=18.1.8
prefix=${1:?usage: scripts/build-llvm.sh <install folder>}
mkdir -p "$prefix"
prefix=$(cd "$prefix" && pwd)
work=${TMPDIR:-/tmp}/destrier-llvm-$version
mkdir -p "$work"
cd "$work"

source=llvm-project-$version.src
if [ ! -d "$source" ]; then
    curl -fsSL -o "$source.tar.xz" \
        "https://github.com/llvm/llvm-project/releases/download/llvmorg-$version/$source.tar.xz"
    # The archive of the release, whatever the download gives.
    sum=0b58557a6d32ceee97c8d533a59b9212d87e0fc4d2833924eb6c611247db2f2a
    # (By hand: macOS has a `sha256sum` whose `-c` is not the same.)
    if command -v sha256sum > /dev/null; then
        found=$(sha256sum "$source.tar.xz" | cut -d ' ' -f 1)
    else
        found=$(shasum -a 256 "$source.tar.xz" | cut -d ' ' -f 1)
    fi
    if [ "$found" != "$sum" ]; then
        echo "$source.tar.xz is not the file expected: its SHA-256 is $found" >&2
        exit 1
    fi
    tar -xJf "$source.tar.xz" "$source/llvm" "$source/cmake" "$source/third-party"
fi

jobs=$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu)
cmake -G Ninja -S "$source/llvm" -B build \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$prefix" \
    -DCMAKE_OSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}" \
    -DLLVM_TARGETS_TO_BUILD="X86;AArch64;WebAssembly" \
    -DLLVM_ENABLE_PROJECTS= \
    -DLLVM_BUILD_TOOLS=OFF \
    -DLLVM_INCLUDE_TOOLS=ON \
    -DLLVM_BUILD_UTILS=OFF \
    -DLLVM_INCLUDE_UTILS=OFF \
    -DLLVM_INCLUDE_TESTS=OFF \
    -DLLVM_INCLUDE_EXAMPLES=OFF \
    -DLLVM_INCLUDE_BENCHMARKS=OFF \
    -DLLVM_INCLUDE_DOCS=OFF \
    -DLLVM_ENABLE_BINDINGS=OFF \
    -DLLVM_ENABLE_ZLIB=OFF \
    -DLLVM_ENABLE_ZSTD=OFF \
    -DLLVM_ENABLE_TERMINFO=OFF \
    -DLLVM_ENABLE_LIBXML2=OFF \
    -DLLVM_ENABLE_LIBEDIT=OFF \
    -DLLVM_ENABLE_LIBPFM=OFF \
    -DLLVM_ENABLE_FFI=OFF \
    -DLLVM_ENABLE_ASSERTIONS=OFF
cmake --build build -j "$jobs" --target install-llvm-libraries install-llvm-headers \
    install-cmake-exports llvm-config
# llvm-config is the one tool llvm-sys needs. It finds the libraries from its
# own place, so it goes in the install folder's bin.
mkdir -p "$prefix/bin"
cp build/bin/llvm-config "$prefix/bin/"
"$prefix/bin/llvm-config" --version
