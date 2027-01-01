# Installing Destrier

Destrier's compiler is a single program, `dst`. Prebuilt binaries are published for Linux (x86_64 and arm64), macOS on Apple Silicon and Windows (x86_64). Intel Macs are not supported by the prebuilt binaries; they can build `dst` from source (see the README).

## With the install script

The install script picks the build for your machine, checks its SHA-256 sum and puts `dst` in `~/.local/bin`:

```sh
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh
dst --version
```

Options go after `sh -s --`:

```sh
# the nightly build of the latest commit on main, rebuilt on every push
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh -s -- --nightly

# one release, somewhere else
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh -s -- --version 1.6.4 --dir /usr/local/bin
```

`--verify` also checks that the archive was built by this repository's release workflow, from a statement GitHub signs: the sums are published in the same place as the archives, so they only show that the download is whole. It needs the [GitHub CLI](https://cli.github.com), signed in. By hand: `gh attestation verify dst-<version>-<platform>.tar.gz --repo MaxDude132/destrier`.

Until the first version is tagged, only the nightly build exists, and the script says so: use `--nightly`. A nightly `dst --version` names its commit and date.

Make sure the folder is on your `PATH` (`export PATH="$HOME/.local/bin:$PATH"` in your shell's profile).

## On Windows

In PowerShell, `install.ps1` does the same with the Windows build: it puts `dst.exe` and `destrier_access.dll` in `%LOCALAPPDATA%\destrier\bin` and adds that folder to your `PATH`.

```text
irm https://raw.githubusercontent.com/MaxDude132/destrier/main/install.ps1 | iex
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/MaxDude132/destrier/main/install.ps1))) -Nightly
```

`-Version 1.1.0` installs one release and `-Dir <folder>` puts it elsewhere. `dst` compiles programs with MinGW-w64's GCC, which the script looks for: install it with `winget install -e --id BrechtSanders.WinLibs.POSIX.UCRT`, or from [MSYS2](https://www.msys2.org) (`pacman -S mingw-w64-ucrt-x86_64-gcc`, then add `C:\msys64\ucrt64\bin` to your `PATH`). `CC` names another GCC.

## With Homebrew

On macOS (Apple Silicon) or Linux with [Homebrew](https://brew.sh):

```sh
brew install maxdude132/tap/destrier
dst --version
```

The formula lives in the [MaxDude132/homebrew-tap](https://github.com/MaxDude132/homebrew-tap) repository and is updated with each release: `brew upgrade destrier` installs the newest one. It installs the same prebuilt `dst` as the install script, so it still needs a C compiler (see [What your machine needs](#what-your-machine-needs)).

## With Docker

The [`maxdude132/destrier`](https://hub.docker.com/r/maxdude132/destrier) image holds `dst` with `gcc`, the C library's headers and libcurl, on Debian 12, for `linux/amd64` and `linux/arm64`. The tags `1.0.0`, `1.0` and `1` name a release, and `latest` is the newest one. The image runs `dst` in `/src`, so mount your project there:

```sh
docker run --rm -v "$PWD:/src" maxdude132/destrier run hello.dst
docker run --rm -v "$PWD:/src" maxdude132/destrier build hello.dst   # writes ./hello, a Linux program
```

To build an app's image, use it as the build stage and copy the program into a small runtime image:

```dockerfile
FROM maxdude132/destrier:1 AS build
COPY . /src
RUN dst build app.dst

FROM debian:bookworm-slim
COPY --from=build /src/app /app/server
CMD ["/app/server"]
```

[Deploying a web app](../deployment.md) has a complete Dockerfile, with health checks and a non-root user. The image does not include the WebAssembly tools that `dst build --target web` needs.

## By hand

Download `dst-<version>-<platform>.tar.gz` and `SHA256SUMS` from the [releases page](https://github.com/MaxDude132/destrier/releases), then:

```sh
sha256sum -c SHA256SUMS --ignore-missing     # shasum -a 256 -c SHA256SUMS on macOS
tar -xzf dst-nightly-linux-x86_64.tar.gz
mv dst-nightly-linux-x86_64/dst dst-nightly-linux-x86_64/libdestrier_access.* ~/.local/bin/
```

On macOS, a file downloaded with a browser is quarantined: run `xattr -d com.apple.quarantine dst` once (the install script and `curl` do not need this).

## What your machine needs

- **`dst` itself** needs only the system's C library: LLVM, SQLite, Mbed TLS and mimalloc are built into it. Linux builds need glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 or later); macOS builds need macOS 11 or newer.
- **A C compiler.** `dst` uses one to compile its small runtime and link each program: on macOS, the Xcode Command Line Tools (`xcode-select --install`); on Linux, `gcc` or `clang` (`sudo apt install gcc`). `CC` names another one.
- **For pages** (`dst build --target web`, see [Pages in the browser](../library/browser.md)), clang with the WebAssembly target, `wasm-ld` and wasi-libc: on Debian or Ubuntu `sudo apt install clang-18 lld-18 wasi-libc libclang-rt-18-dev-wasm32` (another version works too, with the same number everywhere: `dst` takes the first clang that has the WebAssembly runtime library); elsewhere the [wasi-sdk](https://github.com/WebAssembly/wasi-sdk), with `DESTRIER_WEB_CC` naming its `clang`.
- **The programs `dst` builds** need only the C library too, including those that use SQLite or Postgres. Programs using the `http` module load libcurl when they make their first request; most systems have it, and minimal containers can add it with `apt install libcurl4`.
- **On Windows**, the programs `dst` builds are `.exe` files that need nothing else. Everything works there as on Linux and macOS: databases, servers, `security`, `mail`, Redis, `dst debug` and `dst coverage` (the debugger talks over a local TCP port instead of a Unix socket). Pages and the admin build WebAssembly with the [wasi-sdk](https://github.com/WebAssembly/wasi-sdk/releases): unpack it and set `DESTRIER_WEB_CC` to its `bin\clang.exe`. From Linux or macOS, `dst build --target windows` cross-builds a Windows program with MinGW-w64 (`sudo apt install gcc-mingw-w64-x86-64-posix`, `brew install mingw-w64`; `DESTRIER_WINDOWS_CC` names its GCC).

## Building from source

You need Rust 1.89 or newer ([rustup.rs](https://rustup.rs)), LLVM 18 with its development files, and a C compiler.

- Ubuntu or Debian: `sudo apt install llvm-18-dev libpolly-18-dev libzstd-dev`
- macOS: `brew install llvm@18`, then `export LLVM_SYS_181_PREFIX=$(brew --prefix llvm@18)`
- Windows: unpack `clang+llvm-18.1.8-x86_64-pc-windows-msvc.tar.xz` from [LLVM's releases](https://github.com/llvm/llvm-project/releases/tag/llvmorg-18.1.8) and set `LLVM_SYS_181_PREFIX` to its folder (it asks for `libxml2s.lib`, which `dst` does not use: an empty one does, made in its `lib` folder with `clang --target=x86_64-pc-windows-msvc -c empty.c` and `llvm-lib /out:libxml2s.lib empty.obj`); Rust's MSVC toolchain builds `dst`, and MinGW-w64's GCC (above) its programs

```sh
git clone https://github.com/MaxDude132/destrier.git
cd destrier
cargo build --release
export PATH="$PWD/target/release:$PATH"
dst --help
```

Windows reach screen readers through a small library built on its own: `cargo build --release --manifest-path access/Cargo.toml`, then copy `access/target/release/libdestrier_access.so` (`.dylib` on macOS, `destrier_access.dll` on Windows) beside `dst` (here, into `target/release`). Without it, apps run the same but screen readers do not see them.

A `dst` built this way uses your system's LLVM and the libraries it was built with, so it is meant for the machine it was built on. Release builds use an LLVM compiled without extra dependencies; [Releasing](../releasing.md) explains how.

## Editor support

Install the VS Code extension, or point Neovim or Helix at `dst lsp`, to get errors as you type, formatting, types on hover and go to definition: see [Editors and the language server](../tools/editors.md).
