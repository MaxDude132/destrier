# Releasing Destrier

Releases are built by [.github/workflows/release.yml](../.github/workflows/release.yml). It builds `dst` for three platforms, checks each build, and publishes `dst-<version>-<platform>.tar.gz` archives with a `SHA256SUMS` file:

| Platform | Runner | Runs on |
| --- | --- | --- |
| `linux-x86_64` | `ubuntu-24.04`, in an `ubuntu:22.04` container | glibc 2.35 or newer |
| `linux-arm64` | `ubuntu-24.04-arm`, in an `ubuntu:22.04` container | glibc 2.35 or newer |
| `macos-arm64` | `macos-26` | macOS 11 or newer |

Each archive holds a folder `dst-<version>-<platform>/` with `dst` and `README.md`. [install.sh](../install.sh) downloads them.

Each archive also gets an attestation, a statement signed by GitHub that this workflow built it from that commit; `install.sh --verify` checks it. Every action a workflow uses is pinned to a commit, and everything it downloads is checked against a SHA-256 written in the workflow.

## A tagged release

1. Set `version` in `Cargo.toml` to the new version (say `1.1.0`), run `cargo build` so `Cargo.lock` follows, and merge that to `main`.
2. Tag the merge commit and push the tag:

   ```sh
   git tag v1.1.0
   git push origin v1.1.0
   ```

Without a terminal, make the release on GitHub instead: on the Releases page, choose "Draft a new release", type `v0.2.0` as a new tag on `main`, and publish it. That creates the tag, which runs the workflow the same way; it then adds the archives to the release you made rather than creating one. Starting the workflow by hand on the `v0.2.0` tag (Actions tab, "Run workflow", pick the tag) does the same.

The workflow fails at once if the tag does not match `Cargo.toml`. Otherwise it publishes the release `v1.1.0`, titled "Destrier 1.1.0", with notes generated from the pull requests since the last release; edit them on GitHub afterwards if you like. `dst --version` prints `dst 1.1.0`.

## Docker Hub and Homebrew

Once the Release workflow has published a tagged release, [.github/workflows/publish.yml](../.github/workflows/publish.yml) publishes it twice more:

- **Docker Hub**: it builds [packaging/Dockerfile](../packaging/Dockerfile) for `linux/amd64` and `linux/arm64`, compiles and runs a program in each, and pushes `maxdude132/destrier` tagged `1.1.0`, `1.1`, `1` and `latest`.
- **Homebrew**: [packaging/homebrew-formula.sh](../packaging/homebrew-formula.sh) writes `Formula/destrier.rb` with the release's archive addresses and SHA-256 sums; it is installed and checked with `brew test`, `brew audit` and `brew style` on macOS and on both Linux platforms, then pushed to [MaxDude132/homebrew-tap](https://github.com/MaxDude132/homebrew-tap).

Nightly builds are published to neither. A pull request that changes `packaging/` runs the same checks against the latest release and publishes nothing. To publish a release again, or one made before this workflow existed, open the Actions tab, pick "Publish packages", choose "Run workflow" and type its version.

The workflow needs three repository secrets (Settings, Secrets and variables, Actions):

| Secret | What it holds |
| --- | --- |
| `DOCKERHUB_USERNAME` | the Docker Hub user that owns `maxdude132/destrier` |
| `DOCKERHUB_TOKEN` | a Docker Hub personal access token with Read & Write access |
| `HOMEBREW_TAP_TOKEN` | a GitHub fine-grained token with Contents read and write on `MaxDude132/homebrew-tap` only |

The Docker Hub token and the GitHub token expire: when a publish fails to sign in, make a new one and replace the secret.

## Nightly builds

Every push to `main` deletes the `nightly` prerelease and its tag, and publishes a new one at that commit. Its archives are named `dst-nightly-<platform>.tar.gz`, so their download addresses never change, and `dst --version` prints `dst 1.0.0 (nightly abc1234 2026-12-14)`: the version in `Cargo.toml`, the commit and the date. A nightly build is never cancelled: pushes that arrive while one runs wait, and only the newest of them is built next.

## Trying the workflow without publishing

A pull request that changes the workflow, the scripts below, `install.sh`, `build.rs`, `Cargo.toml` or `Cargo.lock` runs every build and check but publishes nothing; so does starting the workflow by hand from the Actions tab on any branch (on a `v*` tag, a manual run publishes that release).

Intel Macs (`macos-x86_64`) were dropped before 1.0.0: building LLVM on GitHub's Intel macOS runners took too long, and `install.sh` stops with a message on them.

## How a build stays free of dependencies

- **LLVM** comes from [scripts/build-llvm.sh](../scripts/build-llvm.sh), which builds LLVM 18.1.8 from source with only the X86 and AArch64 targets and without zlib, zstd, terminfo, libxml2 or libffi, and links it statically. A distribution's LLVM would make `dst` need those libraries, and the C++ library, at run time. Building LLVM takes 30 to 90 minutes, so the result is cached per platform as soon as it is built; the cache is rebuilt when the script changes. The first run on a new branch's cache scope (the first push to `main`, say) pays for it once.
- **SQLite and Mbed TLS** are compiled by `build.rs` into a static archive that `dst` carries and links into programs that use `sql`.
- **mimalloc** (`runtime/mimalloc`), which allocates Destrier objects, is compiled by `build.rs` into an archive of its own that `dst` carries and links into every native program.
- **glibc**: Linux builds run in an Ubuntu 22.04 container, so they use no glibc symbol newer than 2.35.
- **macOS**: `MACOSX_DEPLOYMENT_TARGET=11.0` is set for LLVM, `dst` and the bundled C libraries.

[scripts/check-release.sh](../scripts/check-release.sh) runs on every build before it is packaged. It checks that `dst --version` prints the expected line, that `dst` links only to system libraries (`libc`, `libm`, `libgcc_s` and the loader on Linux; `/usr/lib` and `/System` on macOS), and that a hello-world program and a program using `sql` build, run, and link only to system libraries too. It works on any build:

```sh
scripts/check-release.sh target/release/dst
```

## Building a release binary by hand

```sh
scripts/build-llvm.sh ~/llvm-destrier          # once; needs cmake, ninja, Python 3, a C++ compiler
LLVM_SYS_181_PREFIX=~/llvm-destrier cargo build --release
scripts/check-release.sh target/release/dst
```

If Cargo already built `llvm-sys` against another LLVM, run `cargo clean -p llvm-sys` first.

## The C libraries dst carries

[runtime/bundled.txt](../runtime/bundled.txt) lists them with their versions and what was changed in each. Every Monday, [dependencies.yml](../.github/workflows/dependencies.yml) asks their repositories for newer ones (`scripts/check-bundled.py`) and looks the Rust crates up in the RustSec database (`cargo audit`); it fails when there is something to look at. After updating a library, change its line; to leave a version alone, name it at the end of the line.

## When GitHub has no macOS runner

GitHub sometimes finds no free macOS Apple Silicon runner within 15 minutes and cancels that build, which fails the release. [release-retry.yml](../.github/workflows/release-retry.yml) then runs the cancelled builds again, up to twice; a build that failed on its own is not retried. If a release still fails this way, open the run on the Actions tab and choose "Re-run failed jobs".
