# Installing Destrier

Destrier's compiler is a single program, `dst`. Prebuilt binaries are published for Linux (x86_64 and arm64) and macOS on Apple Silicon. Intel Macs are not supported by the prebuilt binaries; they can build `dst` from source (see the README).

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
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh -s -- --version 1.1.0 --dir /usr/local/bin
```

Until the first version is tagged, only the nightly build exists, and the script says so: use `--nightly`. A nightly `dst --version` names its commit and date.

Make sure the folder is on your `PATH` (`export PATH="$HOME/.local/bin:$PATH"` in your shell's profile).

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
- **For pages** (`dst build --target web`, see [Pages in the browser](../library/browser.md)), clang with the WebAssembly target, `wasm-ld` and wasi-libc: on Debian or Ubuntu `sudo apt install clang lld wasi-libc libclang-rt-18-dev-wasm32`; elsewhere the [wasi-sdk](https://github.com/WebAssembly/wasi-sdk), with `DESTRIER_WEB_CC` naming its `clang`.
- **The programs `dst` builds** need only the C library too, including those that use SQLite, Postgres, MySQL or MariaDB. Programs using the `http` module load libcurl when they make their first request; most systems have it, and minimal containers can add it with `apt install libcurl4`.
- **Windows** has no native build yet, because the runtime uses POSIX threads and files. Install the Linux build inside [WSL](https://learn.microsoft.com/windows/wsl/install).

## Building from source

You need Rust 1.88 or newer ([rustup.rs](https://rustup.rs)), LLVM 18 with its development files, and a C compiler.

- Ubuntu or Debian: `sudo apt install llvm-18-dev libpolly-18-dev libzstd-dev`
- macOS: `brew install llvm@18`, then `export LLVM_SYS_181_PREFIX=$(brew --prefix llvm@18)`

```sh
git clone https://github.com/MaxDude132/destrier.git
cd destrier
cargo build --release
export PATH="$PWD/target/release:$PATH"
dst --help
```

Windows reach screen readers through a small library built on its own: `cargo build --release --manifest-path access/Cargo.toml`, then copy `access/target/release/libdestrier_access.so` (`.dylib` on macOS) beside `dst` (here, into `target/release`). Without it, apps run the same but screen readers do not see them.

A `dst` built this way uses your system's LLVM and the libraries it was built with, so it is meant for the machine it was built on. Release builds use an LLVM compiled without extra dependencies; [Releasing](../releasing.md) explains how.

## Editor support

Install the VS Code extension, or point Neovim or Helix at `dst lsp`, to get errors as you type, formatting, types on hover and go to definition: see [Editors and the language server](../tools/editors.md).
