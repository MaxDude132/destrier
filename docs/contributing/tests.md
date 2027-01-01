# Tests

```sh
cargo test
```

runs everything below. CI also runs `cargo fmt --check` and `cargo clippy -- -D warnings`. Building needs LLVM 18's development files (`sudo apt install llvm-18-dev libpolly-18-dev libzstd-dev` on Ubuntu) and a C compiler. The browser tests also need `clang-18 lld-18 wasi-libc libclang-rt-18-dev-wasm32` and `DESTRIER_WEB_CC=clang-18` when the default `clang` is another version, and the SQL tests run on Postgres too when `DESTRIER_POSTGRES_URL` is set, as in CI. The Redis tests run when `DESTRIER_REDIS_URL` names a Redis server whose database they may empty (`redis://localhost:6379/15`, as in CI).

The cases run on one worker per core (`DESTRIER_CASES_JOBS=1` runs them one at a time); those whose source names `/tmp` run one after another, since two of them may write the same file.

On a pull request CI runs the Linux jobs, which include Windows programs under Wine and Android programs on Android's C library. The Windows and Android emulator jobs run on every push to main, every night, by hand (Actions, CI, Run workflow), and on a pull request with the `all platforms` label. CI does not test macOS or iOS: that is done on a Mac, as follows.

## macOS and iOS

On a Mac with Apple silicon, from the root of the repository:

```sh
scripts/test-mac.sh                 # everything
scripts/test-mac.sh language ios    # only these groups
```

| Group | What it runs |
| --- | --- |
| `databases`, `language`, `tools`, `runtime` | The test files of the Linux job of that name (the script reads them from `.github/workflows/ci.yml`), on macOS |
| `ios` | The `run/` cases built for iOS and run in the simulator, then an app installed, started and looked at (`scripts/ios-simulator-app.sh`), and HTTPS (`scripts/ios-simulator-https.sh`) |

It tests the files as they are in your checkout, goes on when a group fails, and ends with the result of each group; their output is in `target/test-mac/<group>.log`. Run it before merging a change to the runtime, the linking, or anything else that depends on the system, and before a release.

It needs [Homebrew](https://brew.sh), Rust, and Xcode with an iPhone simulator for `ios`. The first run installs the Homebrew packages that are missing (LLVM 18, zstd, Postgres 17, Redis, and Node and ffmpeg if you have none), adds pgvector to that Postgres, and keeps the wasi-sdk, wgpu-native and the build cache in `~/Library/Caches/destrier-tests`. Postgres and Redis are started empty for the run, on ports 54329 and 63799 (`DESTRIER_TEST_POSTGRES_PORT` and `DESTRIER_TEST_REDIS_PORT` name others), and stopped at the end, so servers of your own are left alone. A simulator already running is used; otherwise one is started, and shut down at the end.

## Case files

Each case is a `.dst` file under `tests/cases`, with one or more expectation files next to it:

| File | Meaning |
| --- | --- |
| `name.tree` | The file parses, and `dst parse` prints exactly this tree |
| `name.types` | The file type checks, and `dst check` prints exactly this summary |
| `name.graph` | `dst graph` prints exactly these effects and graphs (cases under `tests/cases/graph`) |
| `name.errors` | The file fails, and these are exactly the errors printed |
| `name.output` | `dst run` prints exactly this (cases under `tests/cases/run`) |

Programs under `tests/cases/run` run with `DESTRIER_CHECK_LEAKS` set, so a value that is never freed fails the case. To add a case, write the `.dst` file, record the compiler's current output, and review it:

```sh
DESTRIER_BLESS=1 cargo test --test cases   # writes the expectation files
git diff tests/cases                       # check they are right
cargo test --test cases -- match           # run only the cases whose path contains "match"
```

## Other suites

| Test | What it checks |
| --- | --- |
| `tests/docs.rs` | Every Destrier example in `docs/` runs and prints what the page shows (see [Writing these docs](docs.md)) |
| `tests/examples.rs` | Every program in `examples/` prints `tests/examples/<name>.output`, with its input and arguments |
| `tests/parallel.rs` | Every run case, many times with 1, 2, 4 and 8 threads (`DESTRIER_STRESS_RUNS`, 25 by default), prints the same and frees everything; programs under `tests/parallel` really overlap |
| `tests/graph_properties.rs` | For every case, with random run-time targets and branches, any two effects on the same target stay ordered |
| `tests/format.rs` | Formatting keeps the syntax tree and comments of every case, and formatting twice changes nothing |
| `tests/lsp.rs` | The language server, driven as an editor would |
| `tests/redis.rs` | Redis keys, channels and stores kept in Redis against a real server (two server processes sharing keys); skipped without `DESTRIER_REDIS_URL` |
| `tests/sql.rs`, `tests/migrations.rs` | Databases and migrations; with `DESTRIER_POSTGRES_URL` or `DESTRIER_REDIS_URL` set, the SQL cases run on that server too |
| `tests/server.rs`, `tests/server_auth.rs`, `tests/uploads.rs`, `tests/http.rs` | The web server (upload validation included) and the HTTP client, against local servers |
| `tests/browser.rs` | Pages built for the browser, run in Node with a small DOM (`tests/browser/page.mjs`): events, commands, routes, forms, the head, pages rendered ahead, and servers carrying a page. Needs `node`, a clang that targets WebAssembly and wasi-libc |
| `tests/admin.rs` | The admin: its API, mistakes in its settings, accounts added with `dst admin user add`, and its page served at `/admin` |
| `tests/mail.rs` | The `mail` module against a small SMTP server the test starts (`tests/mail/fake_smtp.py`); needs `python3` and `openssl` |
| `tests/fix.rs` | `dst fix` rewriting `?` and `??` on failures with the types in hand |

Benchmarks live in `benchmarks/`, with their own README.

## Warnings, sanitizers and fuzzing

The runtime reads what strangers send, in C. Three scripts look for mistakes there:

| Script | What it does |
| --- | --- |
| `scripts/check-runtime.sh` | Compiles the runtime with the C compilers' warnings as errors (`dst` shows none when it compiles a program) |
| `scripts/sanitize.sh` | Runs the cases and the tests of servers, HTTP, mail and sound with the runtime under AddressSanitizer |
| `fuzz/run.sh [seconds] [target...]` | Gives random bytes to what reads requests, websocket frames, forms, JSON, HTML, pictures, archives and regular expressions; `fuzz/fuzz.c` has the targets and `fuzz/seeds` what each starts from |

The first is part of CI. The last two run every Saturday (`.github/workflows/sanitize.yml`), and a pull request that changes `runtime/` or `fuzz/` gets 20 seconds of each fuzzing target. An input that breaks a target is kept as `fuzz/work/<target>-crash-...`: add it to `fuzz/seeds` with the fix.

Two variables change how `dst` compiles the runtime: `DESTRIER_SANITIZE=address` builds programs with that sanitizer, and `DESTRIER_RUNTIME_FLAGS` adds flags to the C compiler's. `DESTRIER_DENY_WARNINGS=1` makes warnings in the runtime parts `build.rs` compiles errors.

## Benchmark guard on main

After every push to `main`, the Benchmarks workflow (`.github/workflows/benchmarks.yml`) builds `dst` from the commit before the push and from the new one, and times every benchmark in `benchmarks/` and `benchmarks/versus_python/` with both, in turn on the same runner. The job fails when a benchmark got more than 15% slower (and more than 5 ms slower), on 1 thread or on all of the runner's cores, and still is when it is timed again with twice the runs. It does not run on pull requests or other branches.

When it fails, the job summary has a table of every benchmark with its time before and after, and each benchmark that got slower is an error annotation on the commit. To see whether a change of yours would trip it before you merge, run the same comparison locally:

```sh
cargo build --release && cp target/release/dst /tmp/dst-mine
git stash   # or check out main, then:
cargo build --release
python3 benchmarks/regression.py --before target/release/dst --after /tmp/dst-mine
```

A slowdown that is the price of something wanted (a check that must happen, say) is fine: the failing run stays on that commit, and the next push compares against it, so nothing needs updating. Say why in the pull request. A benchmark added in the push has no "before" yet and is listed but not compared. To compare two commits by hand, run the workflow from the Actions tab and give the older commit.
