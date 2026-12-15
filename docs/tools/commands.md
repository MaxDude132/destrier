# The mur command

`mur` is the whole toolchain: compiler, formatter, language server, migration tool and OpenAPI writer. Every command that takes a file loads the files it imports too.

## Running and building

| Command | What it does |
| --- | --- |
| `mur run file.mur [arguments]` | Compiles the program to a temporary native executable and runs it. Arguments after the file go to the program (`arguments()` in the [`system`](../library/system.md) module) |
| `mur build file.mur` | Writes the native executable next to the file, named after it (`./file`) |
| `mur build --target web page.mur` | Compiles a [page](../library/browser.md) to WebAssembly: writes the folder `page-web/` next to the file, with `index.html`, `page.wasm` and `murmur.js`, ready to serve as static files. Needs clang with the WebAssembly target and wasi-libc (see [Building for the browser](../library/browser.md#building-for-the-browser)) |
| `mur dev [--port 8000] page.mur` | Builds a page, serves it at `http://127.0.0.1:8000/`, and rebuilds it and reloads the browser each time one of its files is saved. Given a server with `Server(frontend = ...)`, builds and runs the server instead, restarting it on each save; the server serves the page. Reloads are sent from the next port (8001) |
| `mur --version` | The version; nightly builds add their commit and date |

`mur` needs a C compiler (`cc`, or the one `CC` names) to compile its runtime and link programs. The programs it builds need only the C library.

## Checking

| Command | What it does |
| --- | --- |
| `mur check file.mur` | Type checks the program and prints the type inferred for every binding and the signature of every declaration. Exits with code 1 on errors |
| `mur graph file.mur` | Prints each function's effects and the dependency graph of every block: what each statement acts on and what it waits for (see [Effects and concurrency in depth](../language/effects.md#seeing-the-graph)) |
| `mur fix files or folders` | Applies the fixes the compiler suggests, such as `?` to `!` on a value that can fail (spec item 100); a folder means every `.mur` and `.md` file in it, and in Markdown the code of each `murmur` block is fixed |
| `mur format [--check] files or folders` | Rewrites files in the one Murmur style; with `--check`, lists the files that would change and exits with code 1 if any (see [Formatting](format.md)) |
| `mur lsp` | The language server, for editors (see [Editors](editors.md)) |

`mur check` is the quickest way to see what the compiler thinks of a program:

```murmur check
fun greet(name: String) -> String {
    "Hello, {name}"
}

greeting = greet("Ada")
print(greeting)
```

```text
$ mur check hello.mur
fun greet(name: String) -> String
script
  greeting: String
```

## Databases and servers

| Command | What it does |
| --- | --- |
| `mur migrations make [--name label] app.mur` | Compares each database declared in the program with what its migrations lead to, and writes the next migration file under `migrations/<Database>/`. Asks about renames on the terminal |
| `mur migrate app.mur` | Applies the pending migrations of the program's databases, each file in one transaction |
| `mur admin user add app.mur name` | Adds an account to the program's [admin](../library/admin.md#accounts): asks for its password twice, or reads it from `MURMUR_ADMIN_PASSWORD` |
| `mur openapi app.mur` | Prints the OpenAPI document of the program's web server, as served at `/openapi.json` |

See [Databases and migrations](../library/sql.md#migrations) and [Web servers](../library/server.md#api-docs).

## Looking inside the compiler

| Command | What it does |
| --- | --- |
| `mur tokens file.mur` | Prints the tokens of the one file given |
| `mur parse file.mur` | Prints the syntax tree of the one file given |
| `mur llvm file.mur` | Prints the LLVM IR generated for the program |

## Environment variables

For programs built by `mur`:

| Variable | Effect |
| --- | --- |
| `MURMUR_THREADS=n` | Number of threads in the pool (default: one per core) |
| `MURMUR_STATS=1` | Prints, when the program ends, how much ran on the pool and the most objects alive at once |
| `MURMUR_SQL_LOG=1` | Prints every SQL statement on standard error |
| `MURMUR_CHECK_LEAKS=1` | Fails the program at exit if a value was never freed (used by the tests) |
| `MURMUR_FRAME_POINTERS=0` | Set when running `mur build` or `mur run`: builds the program without frame pointers, a few percent faster on code that is mostly calls to tiny functions, but no longer readable by profilers' call graphs (see [profiling](profiling.md)) |
| `MURMUR_SPLIT=0` | Set when running `mur build` or `mur run`: never runs the calls of one statement apart (see [effects](../language/effects.md#calls-inside-one-statement)), for comparing timings |
| `MURMUR_WEB_CC=path` | The clang `mur build --target web` uses (default: the first `clang`, `clang-20` ... `clang-17` that targets WebAssembly) |
| `MURMUR_WASI_SYSROOT=path` | The wasi-libc sysroot for the browser build, when clang does not find it itself (the wasi-sdk's `share/wasi-sysroot`) |

For `mur` itself:

| Variable | Effect |
| --- | --- |
| `CC` | The C compiler used to link programs |
| `MURMUR_CACHE=path` | Where `mur` keeps the compiled runtime between builds (default: `$XDG_CACHE_HOME/murmur`, `~/Library/Caches/murmur` on macOS, `~/.cache/murmur`); `off` compiles it for every build |
