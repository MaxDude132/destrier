# The dst command

`dst` is the whole toolchain: compiler, formatter, language server, migration tool and OpenAPI writer. Every command that takes a file loads the files it imports too.

## Running and building

| Command | What it does |
| --- | --- |
| `dst new [--template program\|server\|app] folder` | Makes a folder with a first program, its tests and its `destrier.toml` (see [Starting a project](../getting-started/first-program.md#starting-a-project)) |
| `dst repl` | Runs what is typed at once, each value shown with its type (see [Trying things out](repl.md)) |
| `dst run file.dst [arguments]` | Compiles the program to a temporary native executable and runs it. Arguments after the file go to the program (`arguments()` in the [`system`](../library/system.md) module) |
| `dst build file.dst` | Writes the native executable next to the file, named after it (`./file`) |
| `dst build --output bin/tool file.dst` | Writes it at the path given instead (`-o` for short), making the folder when it is missing; with `--target web`, the path is the page's folder |
| `dst build --help` | A command's own usage and what it does, for any command (`dst help build` too); `dst --help` lists them all |
| `dst build --target web page.dst` | Compiles a [page](../library/browser.md) to WebAssembly: writes the folder `page-web/` next to the file, with `index.html`, `page.wasm` and `destrier.js`, ready to serve as static files (and a service worker, with [`[web] offline = true`](../library/browser.md#without-a-network)). Needs clang with the WebAssembly target and wasi-libc (see [Building for the browser](../library/browser.md#building-for-the-browser)) |
| `dst dev [--port 8000] page.dst` | Builds a page, serves it at `http://127.0.0.1:8000/`, and rebuilds it and reloads the browser each time one of its files is saved. Given a server with `Server(frontend = ...)`, builds and runs the server instead, restarting it on each save; the server serves the page. Reloads are sent from the next port (8001). A server is optimized less than by `dst build` (`DESTRIER_OPTIMIZE=light`), to restart sooner |
| `dst dev app.dst` | For an [app](../library/graphics.md) of the `graphics` module: builds it, opens its window, and builds it again on each save of its files (its `.dst` files and those `asset` reads), closing the window and opening the new one. `--target web` serves its page instead, as for a page |
| `dst bundle [--name N] [--icon icon.png] [--id id] [--version v] app.dst` | Builds an app ready to hand out, with the libraries it loads: on macOS `N.app`, on Linux the folder `app-linux/` with a menu entry and `install.sh` (see [Shipping apps](../library/graphics.md#shipping-apps)); with `[update]` in `destrier.toml` it can [update itself](../library/updates.md) |
| `dst build --target android tool.dst` | Builds the program for Android phones (`android-x86_64`: for the emulator), with the Android NDK (see [Phones](phones.md)) |
| `dst bundle --target android [--aab] app.dst` | Builds an Android app, `app.apk` (and with `--aab` an App Bundle for Google Play), signed with your key from `destrier.toml` or the debug key (see [Phones](phones.md)) |
| `dst build --target ios tool.dst` | Builds the program for iPhones and iPads (`ios-simulator`: for the simulator), on a Mac with Xcode (see [Phones](phones.md)) |
| `dst bundle --target ios-simulator\|ios app.dst` | Builds an iOS app, `App.app` (and for devices `App.ipa`, signed with your Apple identity and profile from `destrier.toml`) (see [Phones](phones.md)) |
| `dst coverage [--lcov file] [--html folder] file.dst [arguments]` | Runs the program like `dst run`, counting how many times each line of code runs, then prints which lines ran, per file, on standard error; `--lcov` also writes them in the LCOV format, `--html` as a report to open in a browser (see [Debugging and coverage](debugging.md#coverage)) |
| `dst debug` | The debugger, for editors: speaks the Debug Adapter Protocol on standard input and output, and builds and runs the file an editor's `launch` names (see [Debugging and coverage](debugging.md)) |
| `dst --version` | The version; nightly builds add their commit and date |

`dst` needs a C compiler (`cc`, or the one `CC` names) to compile its runtime and link programs. The programs it builds need only the C library.

## Packages

| Command | What it does |
| --- | --- |
| `dst add <git URL>[@version]` | Adds a [package](packages.md) to the project's `destrier.toml` at its newest version tag (or the version given), downloads it and records it in `destrier.lock`; `--path <folder>` adds a folder instead, `--name` imports it under another name, `--allow network,files` lets it use those effects |
| `dst remove <name>...` | Removes packages from `destrier.toml` |
| `dst update [name]...` | Moves packages (all, or those named) to their newest version with the same first number |

`dst run`, `dst build` and `dst check` download the packages a program needs that are not downloaded yet (see [Packages](packages.md)).

## Checking

| Command | What it does |
| --- | --- |
| `dst check file.dst` | Type checks the program and prints the type inferred for every binding and the signature of every declaration. Exits with code 1 on errors |
| `dst graph file.dst` | Prints each function's effects and the dependency graph of every block: what each statement acts on and what it waits for (see [Effects and concurrency in depth](../language/effects.md#seeing-the-graph)) |
| `dst fix files or folders` | Applies the fixes the compiler suggests, such as `?` to `!` on a value that can fail (spec item 100); a folder means every `.dst` and `.md` file in it, and in Markdown the code of each `destrier` block is fixed. A `.dst` file that does not parse is named with its errors and left as it is, and the exit code is 1 |
| `dst format [--check] files or folders` | Rewrites files in the one Destrier style; with `--check`, lists the files that would change and exits with code 1 if any (see [Formatting](format.md)) |
| `dst test [file or folder] [--match words] [--jobs n]` | Runs every function marked `@test` in the `.dst` files below the folder (default: the current one), each in its own process with fresh databases, several at once; exits with code 1 if any failed (see [Testing](testing.md)) |
| `dst bench [file or folder] [--match words] [--save file] [--compare file]` | Measures every function marked `@benchmark` (see [Benchmarks](benchmarks.md)) |
| `dst docs [--output folder] [file or folder]` | Writes the documentation of a project's public declarations as a folder of pages (see [Documenting a project](documenting.md)) |
| `dst lsp` | The language server, for editors (see [Editors](editors.md)) |

`dst check` is the quickest way to see what the compiler thinks of a program:

```destrier check
fun greet(name: String) -> String {
    "Hello, {name}"
}

greeting = greet("Ada")
print(greeting)
```

```text
$ dst check hello.dst
fun greet(name: String) -> String
script
  greeting: String
```

Module paths start from the folder of the file given, as when it runs. `dst check` and `dst graph` also take one module of a project (`dst check lib/tune.dst`): when some of its imports are not found from its own folder, or name a library module that has a file of the same name there, they are looked for from the project's folder (the nearest with a `destrier.toml`), the current one and the ones above.

## Databases and servers

| Command | What it does |
| --- | --- |
| `dst migrations make [--name label] app.dst` | Compares each database declared in the program with what its migrations lead to, and writes the next migration file under `migrations/<Database>/`. Asks about renames on the terminal |
| `dst migrate app.dst` | Applies the pending migrations of the program's databases, each file in one transaction |
| `dst admin user add app.dst name` | Adds an account to the program's [admin](../library/admin.md#accounts): asks for its password twice, or reads it from `DESTRIER_ADMIN_PASSWORD` |
| `dst openapi app.dst` | Prints the OpenAPI document of the program's web server, as served at `/openapi.json` |

See [Databases and migrations](../library/sql.md#migrations) and [Web servers](../library/server.md#api-docs).

## Looking inside the compiler

| Command | What it does |
| --- | --- |
| `dst tokens file.dst` | Prints the tokens of the one file given |
| `dst parse file.dst` | Prints the syntax tree of the one file given |
| `dst llvm file.dst` | Prints the LLVM IR generated for the program |

## Environment variables

For programs built by `dst`:

| Variable | Effect |
| --- | --- |
| `DESTRIER_THREADS=n` | Number of threads in the pool (default: one per core) |
| `DESTRIER_STATS=1` | Prints, when the program ends, how much ran on the pool and the most objects alive at once |
| `DESTRIER_SQL_LOG=1` | Prints every SQL statement on standard error |
| `DESTRIER_EXPECT_REPORT=path` | Where a failed `expect` is reported, appended to the file (default: standard error). Set by `dst test` |
| `DESTRIER_TEST_FOLDER=path` | Set by `dst test` for each test: its databases are fresh ones, SQLite files in this folder or Postgres databases made for the test (see [Testing](testing.md#databases)) |
| `DESTRIER_BENCHMARK_REPORT=path` | Set by `dst bench`: where `measure` writes its samples |
| `DESTRIER_CHECK_LEAKS=1` | Fails the program at exit if a value was never freed (used by the tests) |
| `DESTRIER_FRAME_POINTERS=0` | Set when running `dst build` or `dst run`: builds the program without frame pointers, a few percent faster on code that is mostly calls to tiny functions, but no longer readable by profilers' call graphs (see [profiling](profiling.md)) |
| `DESTRIER_COVERAGE_FILE=path` | Set by `dst coverage`: where a program built with coverage counters writes them when it ends |
| `ANDROID_NDK_HOME=folder`, `ANDROID_HOME=folder` | The Android NDK and SDK, for `--target android` (see [Phones](phones.md)) |
| `DESTRIER_ANDROID_LIBRARIES=folder` | SDL3 and wgpu-native for Android, for `dst bundle --target android` offline, instead of downloading them |
| `DESTRIER_ANDROID_KEYSTORE_PASSWORD`, `DESTRIER_ANDROID_KEY_PASSWORD` | The passwords of your Android signing key, for `dst bundle --target android` |
| `DESTRIER_RUN_ON_ANDROID=x86_64` | `dst run` and `dst test` build programs for Android and run them here, on a Linux given Android's system files (see [Testing on Android](phones.md#testing-on-android)) |
| `DESTRIER_IOS_LIBRARIES=folder` | SDL3 and wgpu-native for iOS, for `dst bundle --target ios` offline, instead of downloading them |
| `DESTRIER_GRAPHICS_LIBRARIES=folders` | Where apps look first for SDL3 and wgpu-native, and where `dst bundle` takes them from (folders separated by `:`) |
| `DESTRIER_GRAPHICS_CAPTURE=shot.png`, `DESTRIER_GRAPHICS_FRAMES=n` | An app draws `n` frames off screen and writes the last one to a PNG (see [graphics](../library/graphics.md#running-apps)) |
| `DESTRIER_SOUND_CAPTURE=heard.wav` | What a program plays is mixed into a WAV file instead of the speakers (see [sound](../library/sound.md#running)) |
| `DESTRIER_DEBUG=path` | Set by `dst debug`: the socket where a program built for the debugger finds it |
| `DESTRIER_OPTIMIZE=light` | Set when running `dst build` or `dst run`: optimizes the program less (LLVM's `-O1` instead of `-O2`), so it builds sooner and may run a little slower. `dst dev` sets it for the servers it builds; `DESTRIER_OPTIMIZE=full dst dev ...` builds them as `dst build` does |
| `DESTRIER_RUNTIME_WHOLE=1` | Set when running `dst build` or `dst run`: compiles the runtime in one piece, on one core, even with GCC, for comparing timings (it is only compiled when not in the cache) |
| `DESTRIER_OBJECT_PARTS=1` | Set when running `dst build` or `dst run`: writes the program's object in one piece, on one thread, rather than in parts on every core, for comparing timings |
| `DESTRIER_OPTIMIZE_WHOLE=1` | Set when running `dst build` or `dst run`: optimizes the program in one piece, on one thread, rather than the library's big modules apart from the program's own code, for comparing timings |
| `DESTRIER_SPLIT=0` | Set when running `dst build` or `dst run`: never runs the calls of one statement apart (see [effects](../language/effects.md#calls-inside-one-statement)), for comparing timings |
| `DESTRIER_WEB_CC=path` | The clang `dst build --target web` uses (default: the first of `clang`, `clang-24` ... `clang-17` that has the WebAssembly runtime library) |
| `DESTRIER_WASI_SYSROOT=path` | The wasi-libc sysroot for the browser build, when clang does not find it itself (the wasi-sdk's `share/wasi-sysroot`) |

For `dst` itself:

| Variable | Effect |
| --- | --- |
| `CC` | The C compiler that compiles the runtime and links programs. With GCC, the runtime is compiled on every core (its link-time optimization, in parts) |
| `DESTRIER_CACHE=path` | Where `dst` keeps what it reuses between builds (default: `$XDG_CACHE_HOME/destrier`, `~/Library/Caches/destrier` on macOS, `~/.cache/destrier`): the compiled runtime, the program's own object, in parts (rebuilt only when one of its files changes, so a server is not compiled again when only its page did; after an edit, only the parts whose code changed are written again), and a server's admin page and frontend (its WebAssembly and its renderer), rebuilt only when their files, the admin's tables and `@admin.table` classes, or `dst` itself change. A program's objects are also kept under the code `dst` made for it, so another build of `dst` that makes the same code takes them from the cache too. Unused for 30 days, they are deleted, and past 60 files of a kind (136 parts of programs) the least recently used go. `off` builds everything every time |
| `DESTRIER_CACHE_FILES=n` | Keeps up to `n` files of a kind in the cache (and `n` programs' worth of parts), instead of 60: for a cache many programs share, like a test suite's |
| `DESTRIER_PROBES=debug` | Set by `dst debug` when it runs `dst build`: builds the program for the debugger (see [Debugging and coverage](debugging.md)), with `DESTRIER_PROBES_LINES=path` naming where to write its table of lines of code |
| `DESTRIER_SESSION=path` | Set by `dst repl` when it runs `dst build`: the file holding what was typed, which errors name `session.dst` |
| `DESTRIER_BUILD_TIMES=1` | `dst build` and `dst run` print how long each part of the build took (the program's checks, its LLVM code and object, the runtime, the link, each page), to see where a slow build's time goes |
