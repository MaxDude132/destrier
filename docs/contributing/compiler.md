# How the compiler works

`dst` is a Rust program (edition 2024, Rust 1.89 or newer) that compiles Destrier to native code through LLVM 18, using the [inkwell](https://github.com/TheDan64/inkwell) bindings. This page follows a program through it.

## The pipeline

1. **Loading** (`src/modules.rs`). Reads the entry script and every file it imports, and merges them into one program, renaming each imported declaration to its full name (`geometry.shapes.Circle`). Library modules (`library/*.dst`) are embedded in `dst` and loaded the same way. `src/source.rs` gives each file its own range of positions, so errors point into the right file.
2. **Lexing and parsing** (`src/lexer.rs`, `src/parser.rs`, `src/syntax.rs`). Text to tokens (string interpolation and line continuation are handled here), then tokens to the syntax tree, with error recovery so one run reports every problem. The precedence table is at the top of the parser.
3. **Expansions written as Destrier.** Several features are implemented by writing ordinary Destrier code before type checking, with names containing `#` that source files cannot write:
   - `src/sql/` turns each `database` block into row classes and model functions, and rewrites conditions and raw SQL into calls taking SQL text and bound values; statements are built as database-neutral values (`src/sql/query.rs`) that each backend (`src/sql/backend/`: SQLite, Postgres and Redis) writes as its own SQL, as it does for schemas and migrations; `src/sql/migrate.rs` replays migrations.
   - `src/web/` expands annotations into chains of wrapper functions, collects routes, and writes one function per route that decodes the request, calls the handler inside `atomic` and encodes the answer, plus the OpenAPI document (`openapi.rs`).
   - `src/web/pages.rs` turns a page's `@app.route` views into functions reading a `Location`, and checks `url_for`; `src/web/forms.rs` writes the reader of each `on_submit_form`'s class; `src/web/admin.rs` writes the admin's API from the database and its `@admin.table` classes, and `src/admin_page.rs` the admin's page program.
   - `src/failures.rs` writes `map_failure` and `!` converting a failure through `from`; `src/values.rs` wraps built-in functions and methods used as values (`items.map(print)`).
   - `src/defaults.rs` writes a helper for each call that leaves default arguments out; `src/json.rs` writes JSON readers and writers for classes; `src/lift.rs` moves local functions to the top level with what they capture as extra parameters.
4. **Type checking** (`src/checker.rs`, `src/types.rs`). Declarations, the structural "fits" relation between shapes, narrowing, `match` coverage, unhandled failures, generics. It records the type of every expression for the later steps.
5. **Effects and the dependency graph** (`src/graph.rs`). Infers which targets each copy of each function acts on, and builds, for every block, what each statement waits for: data edges, target edges, `maybe` edges for targets known only at run time. `dst graph` prints it, and `tests/graph_properties.rs` checks it against the ordering rule.
6. **Code generation** (`src/codegen/`). One copy of each function per set of concrete classes (`types.rs`, `mod.rs`), statements and expressions (`lower.rs`), calls (`calls.rs`), `match` (`patterns.rs`), values of several classes through tables (`dynamic.rs`), big integers (`integers.rs`), in-place reuse (`reuse.rs`). Blocks that run on the thread pool become one function per statement with a shared frame (`parallel.rs`); `split.rs` first gives the pure calls of a statement such as `f(a) + f(b)` statements of their own, behind a check that runs them apart only while a pool thread is idle; `recursion.rs` keeps recursive calls from running ahead of an early exit, and `pipeline.rs` runs the pure start of loop bodies ahead. Once LLVM has optimized the module, `src/escape.rs` moves objects that cannot outlive their function to its stack frame.
7. **Linking** (`src/driver.rs`). Optimizes the IR (`src/sides.rs`: the code of the library's big modules, such as `ui` and `server`, apart from the program's own, on several threads, each side kept in the cache), writes the object files (`src/objects.rs`: a big program in parts, on several threads, each part kept in the cache), and links them with the C runtime using the system's C compiler.

## The runtime

A program's runtime is one C file put together from those of `runtime/` in a fixed order (`runtime_files!` in `src/driver.rs`), so a file sees what the ones before it define. `runtime/runtime.c` starts it with what the others need, then come reference counting and memory, texts, lists, generators, maps, the console and files, atomic blocks, the work-stealing thread pool, HTTP requests, processes and the regex engine, a file each. Programs that need them also get `runtime/sql.c` (connection pools, transactions, the SQLite driver and the Postgres protocol) with `runtime/statements.c` (the reading of a schema's description and of SQL, for tables kept in Redis) and `runtime/vectors.c` (vector indexes), `runtime/server.c` (the HTTP/1.1 and websocket server), `runtime/tls.c` (TLS, hashes and AES-GCM over Mbed TLS) `runtime/security.c` with `runtime/argon2.c` (also hashes and UUIDs), and `runtime/mail.c` (the SMTP client). Library modules written in Destrier hand several texts to these files in one (`pack_fields` and `unpack_fields`), which `runtime/fields.c` reads and writes: each field is its length in bytes, a colon and its bytes. For the browser, the same runtime is compiled to `wasm32-wasi` with `runtime/web.h` standing in for threads and signals, and `runtime/destrier.js` is the page's script that runs it and changes the page. SQLite and Mbed TLS are compiled once by `build.rs` into an archive that `dst` carries; mimalloc (`runtime/mimalloc`), which allocates the objects of every native program, into another.

## Tools

`src/format.rs` is the formatter (`dst format`), printing the syntax tree back with its comments. `src/server.rs` is the language server (`dst lsp`). `src/fix.rs` is `dst fix`, which applies the fixes the compiler's diagnostics carry, such as `?` to `!` on a value that can fail. `src/frontend.rs` builds pages for the browser (`dst build --target web`, a server's `frontend`), reading their head at build time with `src/head.rs`, and `src/dev.rs` is `dst dev`. `editors/vscode` is the VS Code extension. `src/main.rs` is the command line.

## Built-in functions

`src/built_ins.rs` has one row for each function the compiler provides: its module, its name, the types it takes and gives, its effects and what a package needs to use it. The checker, the graph and the package rules read that table; `src/codegen/built_ins/` has the code of each, by topic.

## Code written from templates

The admin's API (`src/web/admin/*.dst`) and the classes of a table (`src/sql/table.dst`) are Destrier files with gaps: `//// name` starts a section, `$name` is filled in, and a gap alone on its line takes a whole block or goes away. `src/templates.rs` reads them. They hold names with `#`, which source files cannot write, so `dst check` does not take them as they are.

## When the compiler crashes

A panic in `dst`, or an `internal error` in a diagnostic, is a mistake of the compiler's: `src/diagnostic.rs` says so, with where it happened and where to report it, in place of Rust's own message.

## Where decisions are recorded

When building a feature raises a question the spec does not answer, it goes into [every decision in detail](../spec-questions.md): decided by Maxime where the choice changes the language, or marked "how the compiler reads it" where it only follows from the spec. Add new items at the end, and a line to the [decision log](../decisions.md).
