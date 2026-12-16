# Tooling

## One compiler, written in Rust, through LLVM

The compiler is written in Rust and generates native code through LLVM 18 with the `inkwell` bindings (confirmed 2026-12-11). Native code is what makes running pure work on every core worth it. The compiler was built in the order the spec set: parser, type checker, sequential code generation, effect inference and the dependency graph, then the parallel runtime, so each step could be tested on its own.

## One formatter style, no options

`dst format` has one fixed style, like `gofmt` (decided 2026-12-12). A few options in a `destrier.toml` were rejected: with options, every project argues about them, and code looks different from one project to the next.

## A language server, and one editor extension

`dst lsp` plus a small VS Code extension in the repository, with setup notes for Neovim and Helix (decided 2026-12-12). Packaging extensions for several editors was rejected as too much to maintain early on; the server alone was rejected as too bare for newcomers.

## Errors that say how to fix them

Every error points at the exact place, shows the line, and adds a `help:` when a fix is clear. The parser and the checker keep going after an error, so one run reports every problem in a file.

## Releases

- Three platforms: Linux x86_64 and arm64, macOS on Apple Silicon. Intel Macs were dropped before 1.0.0 (their builds were too slow on GitHub's runners); they can build from source. No native Windows build, since the runtime uses POSIX threads and files; WSL runs the Linux build.
- Tagged releases (`vX.Y.Z`) plus a rolling `nightly` rebuilt on every push to `main`.
- An install script that checks SHA-256 sums; a Homebrew tap may come later.
- `dst` carries everything it needs: release builds use an LLVM compiled without extra dependencies, and SQLite, Mbed TLS and mimalloc are built in, so it runs anywhere with the C library.

## Documentation that is tested

Every Destrier example in this documentation is a whole program that the repository's tests run, comparing its output with the page. The documentation cannot drift from the compiler without a test failing.
