# Destrier

Destrier is a compiled language where code reads sequentially but runs in parallel. Every pure computation starts as soon as its inputs exist, and effects on the same target (the console, one file) happen in source order. Types are structural and checked at compile time, nothing can be mutated, absence is written `T?`, and failure is written `T ! E`. There is no null and there are no exceptions.

**Documentation: <https://maxdude132.github.io/destrier/>** (built from [docs/](docs) with mdBook): installing, a tour of the language, the standard library, databases, web servers, tooling, and the reasons behind each design decision.

The language is defined by the Destrier V1 spec. This repository holds the compiler, written in Rust, which will generate native code through LLVM.

```destrier
fun parse_age(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

// top-level statements are the program: there is no main function
a = fibonacci(30)          // these two run in parallel
b = fibonacci(31)
max = User(name = "Max", age = parse_age("30")!)
print(max.greeting())
print("fibonacci sum: {a + b}")
```

## Status

| Step | Build order from the spec | State |
| --- | --- | --- |
| 1 | Lexer and parser to a syntax tree, with good error messages | Done |
| 2 | Type checker: shapes, structural checks, narrowing, exhaustive match, unhandled failures | Done |
| 3 | Sequential code generation to LLVM IR | Done |
| 4 | Effect inference and the dependency graph | Done |
| 5 | Thread pool runtime running the graph in parallel | Done |

The compiler reads a `.dst` file and the files it imports, checks them, and compiles it through LLVM to a native program. It works out which targets each function's effects act on and builds the dependency graph that says what each statement must wait for (`dst graph`), and the program runs that graph on a thread pool: independent work runs at the same time, and effects on the same target keep their source order. Questions about the spec that came up while writing the compiler, and their answers, are in [docs/spec-questions.md](docs/spec-questions.md).

## Installing

Prebuilt `dst` binaries are published for Linux (x86_64 and arm64), macOS on Apple Silicon and Windows (x86_64) on the [releases page](https://github.com/MaxDude132/destrier/releases). The install script picks the right one, checks its SHA-256 sum and puts `dst` in `~/.local/bin`:

```sh
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh
dst --version
```

Options go after `sh -s --`:

```sh
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh -s -- --version 1.6.4
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh -s -- --nightly
curl -fsSL https://raw.githubusercontent.com/MaxDude132/destrier/main/install.sh | sh -s -- --dir /usr/local/bin
```

`--nightly` installs the build of the latest commit on `main`, which is rebuilt on every push; `dst --version` then names its commit and date. To install by hand, download `dst-<version>-<platform>.tar.gz` and `SHA256SUMS` from a release, check the sum (`sha256sum -c SHA256SUMS --ignore-missing`, or `shasum -a 256 -c` on macOS), unpack it with `tar -xzf`, and move `dst` to a folder on your `PATH`. On macOS, a file downloaded with a browser is quarantined: run `xattr -d com.apple.quarantine dst` once (the install script and `curl` do not need this).

What a release needs on your machine:

- **`dst` itself** needs nothing but the system's C library: LLVM, SQLite, Mbed TLS and mimalloc are built into it. Linux builds need glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10 or later); macOS builds need macOS 11 or newer on Apple Silicon; there is no prebuilt `dst` for Intel Macs, which can build it from source.
- **A C compiler**, which `dst` uses to compile the runtime and link each program: on macOS, the Xcode Command Line Tools (`xcode-select --install`); on Linux, `gcc` or `clang` (`sudo apt install gcc` on Ubuntu or Debian). `CC` names another one.
- **The programs `dst` builds** need only the C library too, including those using `sql` (SQLite and Postgres are linked in). Programs using `http` load libcurl when they make their first request; macOS and most Linux desktops and servers have it, and minimal containers can add it with `apt install libcurl4` or the like.
- **Programs calling C libraries** ([`foreign` blocks](docs/language/foreign.md)) also need the shared libraries they name, where they run; libraries given as a C file or a `.a` file are built into the program.
- **Windows**: install `dst` from PowerShell with `irm https://raw.githubusercontent.com/MaxDude132/destrier/main/install.ps1 | iex` (`-Nightly`, `-Version 1.1.0` and `-Dir <folder>` work as above; it puts `dst.exe` in `%LOCALAPPDATA%\destrier\bin` and on your `PATH`). Programs are compiled and linked by MinGW-w64's GCC: `winget install -e --id BrechtSanders.WinLibs.POSIX.UCRT`, or MSYS2's `mingw-w64-ucrt-x86_64-gcc`. The programs `dst` builds there are `.exe` files that need nothing else (windowed apps load SDL3 and wgpu-native as elsewhere). Every part of Destrier works there, databases, servers, `security`, `mail`, Redis, `dst debug` and `dst coverage` included; pages and the admin need the [wasi-sdk](https://github.com/WebAssembly/wasi-sdk/releases) (set `DESTRIER_WEB_CC` to its `bin\clang.exe`).
- **Windows programs built elsewhere**: on Linux or macOS with MinGW-w64 installed (`sudo apt install gcc-mingw-w64-x86-64-posix`, `brew install mingw-w64`), `dst build --target windows app.dst` writes `app.exe`, and `dst bundle --target windows app.dst` a folder to hand out (see [graphics](docs/library/graphics.md#shipping-apps)).

### With Homebrew

On macOS (Apple Silicon) or Linux:

```sh
brew install maxdude132/tap/destrier
dst --version
```

`brew upgrade destrier` moves to each new release.

### With Docker

The `maxdude132/destrier` image on Docker Hub holds `dst` and the C compiler it links with, for `linux/amd64` and `linux/arm64`. Tags name a release (`1.0.0`, `1.0`, `1`) or the newest one (`latest`):

```sh
docker run --rm -v "$PWD:/src" maxdude132/destrier run hello.dst
```

It also works as the build stage of an app's own image (`FROM maxdude132/destrier:1 AS build`); see [docs/deployment.md](docs/deployment.md) for a complete Dockerfile.

To build from source instead, see [Building](#building).

## Getting started

Install `dst` (see [Installing](#installing)), or build it from source (see [Building](#building)):

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"
```

Write `hello.dst`:

```destrier
print("Hello, world")
```

and run it:

```sh
dst run hello.dst      # compiles to a temporary program and runs it
dst build hello.dst    # or write a native program named `hello`
./hello
```

A file is a script: its top-level statements are the program, and there is no `main`. Functions and classes can be declared anywhere in it. A slightly bigger program, which is the spec's first script with a few extras:

```destrier
// Types are shapes: anything with a `name` field fits `Named`.
type Named = {
    name: String
}

class User {
    name: String
    age: Int

    fun greeting() -> String {
        "Hello, {self.name}"
    }
}

fun describe(thing: Named) -> String {
    "This is {thing.name}"
}

fun fibonacci(n: Int) -> Int {
    if n < 2 { n } else { fibonacci(n - 1) + fibonacci(n - 2) }
}

// `Int ! String` is an Int, or a failure carrying a String.
fun parse_age(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

a = fibonacci(30)          // these two run at the same time
b = fibonacci(31)
max = User(name = "Max", age = parse_age("30")!)   // `!` passes a failure up
print(max.greeting())
print(describe(max))
print("fibonacci sum: {a + b}")

nickname: String? = none   // `T?` is a T or nothing
print(nickname ?? "no nickname")
for n in 1..=3 {
    print("{n} squared is {n * n}")
}
```

It prints:

```text
Hello, Max
This is Max
fibonacci sum: 2178309
no nickname
1 squared is 1
2 squared is 4
3 squared is 9
```

Things to know while writing a first script:

- Nothing is ever changed in place: `name = value` makes a new binding, and a name cannot be bound twice in the same scope. Build new values instead (`older = max.with(age = 31)`), and loop with `for`, `fold` or recursion.
- There is no `async` or `await`. Each statement starts as soon as the bindings it reads exist; `print`s, and reads and writes of the same file, still happen in the order they are written, so the output is the same as if everything ran in order.
- A failure passed up at the top level (`parse_age("x")?`) prints `error: not a number: x` and exits with code 1. A panic (`panic("...")`, an index out of bounds, an `Int` overflow) prints `panic: ...` and exits with code 101.
- Parameters and class fields can have default values, written after the type: `fun greet(name: String, greeting: String = "Hello")`, `retries: Int = 3`. A call or a constructor may leave them out, or give only some by name (`greet("Max", greeting = "Hi")`). A default can use the parameters or fields before it and is worked out at each call. Defaults come after everything without one.
- `dst check file.dst` shows the type the compiler inferred for every binding, and `dst graph file.dst` shows what each statement waits for.
- `DESTRIER_THREADS=1 ./program` runs on one thread; by default the pool has one thread per core. `DESTRIER_STATS=1` prints how much ran in parallel when the program ends.

For a step-by-step introduction, read [A tour of Destrier](docs/tutorial.md); the [standard library reference](docs/library/README.md) describes every built-in method and library module. The full language is described in the Destrier V1 spec. [examples/](examples) holds complete sample programs (a JSON tool, a CSV report, a time zone planner, a URL checker and more), and the files under [tests/cases/run](tests/cases/run) are small programs with their expected output.

## Programs of several files

A file imports declarations from another file by name:

```destrier
// main.dst
from geometry.shapes import Circle, area

print(area(Circle(radius = 2.0)))
```

```destrier
// geometry/shapes.dst
from .numbers import double    // a dot: next to this file

class Circle { radius: Float }

fun area(circle: Circle) -> Float { double(half_area(circle.radius)) }

private fun half_area(radius: Float) -> Float { 1.5 * radius * radius }
```

- `from a.b import x, y` reads `a/b.dst`, found from the folder of the script given to `dst`, and brings in `x` and `y`. Only named imports exist: there is no `import a.b` and no `b.x`.
- `from .numbers import double` looks next to the importing file instead, and each further dot goes up one folder (`from ..common import ...`), as in Python. Going above the entry script's folder is an error.
- Functions, classes, enums and types can all be imported, unless they are declared `private`.
- Imported files only declare things; only the entry script has statements that run. Files may import each other in a cycle.
- An imported name must not clash with a declaration or another import in the same file. Local bindings may reuse it.
- Messages name imported declarations by their full name, such as `geometry.shapes.Circle`.

## Editor support

`dst lsp` is a language server: errors as you type (in the file and in the files it imports, using unsaved text of open files), formatting, the type of a binding or expression on hover, go to definition (declarations in any file, local bindings and parameters, fields and methods, tables and their columns), completion (members after `.`, tables and columns, names in scope, keywords, imports), find references and rename across the workspace, and an outline of each file. It knows `database` blocks and migration files: a migration file is checked with the file that declares its database, and so is a file of tables that database lists. Module paths are found from the workspace folder the editor opens.

- **VS Code:** the extension in [editors/vscode](editors/vscode) adds syntax colors and starts `dst lsp`; its README says how to build and install it.
- **Neovim** (0.11 or later), in `init.lua`:

  ```lua
  vim.filetype.add({ extension = { dst = "destrier" } })
  vim.lsp.config("destrier", { cmd = { "dst", "lsp" }, filetypes = { "destrier" }, root_markers = { ".git" } })
  vim.lsp.enable("destrier")
  ```

- **Helix**, in `languages.toml`:

  ```toml
  [[language]]
  name = "destrier"
  scope = "source.destrier"
  file-types = ["dst"]
  roots = [".git"]
  comment-token = "//"
  indent = { tab-width = 4, unit = "    " }
  language-servers = ["destrier"]
  auto-format = true

  [language-server.destrier]
  command = "dst"
  args = ["lsp"]
  ```

- **Zed** adds languages only through extensions, so it needs a small Zed extension that is not written yet.

## Library methods

Strings, lists and numbers have these methods built in (no import needed). Nothing changes in place: each returns a new value.

| Type | Methods |
| --- | --- |
| `String` | `length`, `is_empty`, `to_int`, `to_float`, `contains`, `starts_with`, `ends_with`, `index_of`, `split`, `lines`, `words`, `characters`, `trim`, `trim_start`, `trim_end`, `uppercase`, `lowercase`, `replace`, `repeat`, `pad_start`, `pad_end`, `slice` |
| `List<T>` | `length`, `is_empty`, `get`, `first`, `last`, `append`, `append_all`, `reversed`, `slice`, `take`, `skip`, `map`, `filter`, `fold`, `find`, `any`, `all`, `count`, `sorted_by`, `sorted_by_descending`, `with_index`; for some items: `contains`, `index_of`, `sorted`, `minimum`, `maximum`, `join`, `sum`, `to_set`, `to_map`, `present` |
| `Map<K, V>` | `length`, `is_empty`, `get`, `contains_key`, `with`, `without`, `with_all`, `keys`, `values`, `entries`; `map[key]` gives the value or a `KeyError` |
| `Set<T>` | `length`, `is_empty`, `contains`, `with`, `without`, `union`, `intersection`, `difference`, `to_list` |
| `Int` | `to_string`, `to_float`, `absolute`, `minimum`, `maximum` |
| `Float` | `to_string`, `to_string_with`, `to_int`, `absolute`, `square_root`, `floor`, `ceiling`, `round`, `power`, `minimum`, `maximum` |

```destrier
words = "  pear,apple,fig ".trim().split(",")
print(words.sorted().join(" "))          // apple fig pear
print(words.any(is_short))               // true, with fun is_short(word: String) -> Bool
```

Maps and sets are built by passing their contents to `Map(...)` and `Set(...)`, and `a -> b` makes a `Pair` (fields `first` and `second`). Keys are `Int`, `Float`, `String` or `Bool`, and come out in sorted order:

```destrier
ages = Map("Zoé" -> 30, "Ada" -> 36)
print(ages.get("Ada") ?? 0)               // 36
print(ages.with("Max", 12).keys().join(", "))   // Ada, Max, Zoé
colors = Set("red", "green", "red")
print(colors.length())                    // 2
```

Lists, maps, sets and pairs print the way they are written when their items can be printed (`print([1, 2])` shows `[1, 2]`, `print(Map("a" -> 1))` shows `Map("a" -> 1)`), and every method above, like `print` and the library functions, can be passed as a value: `[1, 2].map(print)`, `words.filter("destrier".contains)`.

The details (positions count characters, `slice` clamps, which items `sorted` accepts, how items are shown) are in items 64, 65, 73 and 80 of [docs/spec-questions.md](docs/spec-questions.md).

## Library modules

Topic libraries are modules imported by name, without a prefix, like the files of a project: `from path import join`. A project file with the same name as a library module (`path.dst`) makes the import an error until one of them is renamed.

| Module | Functions |
| --- | --- |
| `files` | `read_file`, `write_file`, `append_file`, `delete_file`, `file_exists`, `list_folder`, `create_folder` |
| `system` | `arguments`, `environment` |
| `path` | `join`, `parts`, `name`, `parent`, `extension`, `stem`, `is_absolute`, `normalize` |
| `json` | `parse`, `parse<T>`, `to_json`, `Json`, `JsonError` |
| `http` | `get`, `post`, `put`, `delete`, `send`, `Request`, `Response`, `HttpError` |
| `time` | `now`, `sleep`, `Instant`, `Duration`, `Date`, `Time`, `DateTime`, `Zone`, `ZonedDateTime`, `Weekday`, `TimeError` |
| `random` | `Random` (`seeded`, `from_system`, `int_between`, `float`, `bool`, `pick`, `shuffled`), `Draw` |
| `sql` | `sqlite`, `postgres`, `SqlError`, with `database` declarations |
| `server` | `Server`, `Router`, `Header`, `Cookie`, `Query`, `depends`, `Invalid`, `Reply`, `Tls`, `publish`, `Upload`, `Image`, `megabytes`, `languages`, `ServerError`: web APIs from annotated functions (`@app.get("/users/{id}")`), see [docs/library/server.md](docs/library/server.md), and [docs/deployment.md](docs/deployment.md) to deploy one (Dockerfile in [deploy/](deploy)) |
| `browser` | `Page`, `Html`, `Step`, `Attribute`, the HTML and SVG element helpers (`div`, `img`, `form`, `svg`...), `on_click`, `on_submit_form`, `fetch`, `upload`, `go`, `url_for`, `Head`, `unsafe_html`, `PageTest`: pages compiled to WebAssembly |
| `admin` | `Admin`, `admin.table`, `Administrator`: pages at `/admin` that edit every table of a database |
| `security` | `hash_password`, `verify_password`, `random_token`, `seal`, `unseal`, `sign`, `encode_jwt`, `decode_jwt`, `same_text`, `TokenError` |
| `mail` | `Mailer`, `Message`, `Security`, `MailError`: email over SMTP, written with the widgets of `ui` |
| `redis` | `redis`, `RedisError`, `Reply`, with `redis` blocks (values, counters, lists, sets, hashes, channels) and `store ... on redis(url)`, see [docs/library/redis.md](docs/library/redis.md) |
| `i18n` | `read_translations`, `parse_po`, `Catalog`, `Translations`, `fill`, `date_names`, `DateNames`: `.po` translations, plurals, dates in English, French and Norwegian |

```destrier
from files import append_file, list_folder, create_folder
from path import join, extension

create_folder("logs")!                            // makes missing parents too
append_file(join("logs", "today.txt"), "started\n")!
for name in list_folder("logs")! {                // names, sorted
    print("{name}: {extension(name) ?? "folder"}")
}
```

Every file function that can fail gives `T ! FileError`; `file_exists` gives a `Bool`. Their effects are ordered by path, and a folder counts as the same target as the files inside it, so `list_folder("logs")` waits for an earlier `append_file("logs/today.txt", ...)`. Inside `atomic { }`, appends and deletions are staged like writes and the group sees its own changes; folders a failed group created are removed again when empty. `path` is written in Destrier ([library/path.dst](library/path.dst)) and only works on text: `normalize("a/../b")` is `b` without looking at the disk. The details are in item 66 of [docs/spec-questions.md](docs/spec-questions.md).

JSON comes two ways: `parse(text)` gives a `Json` value for any JSON, and `parse<User>(text)` and `to_json(user)` read and write your own classes field by field, with names matched exactly. See item 69.

```destrier
from json import parse, to_json

class User {
    name: String
    tags: List<String>
    email: String?
}

user = parse<User>("\{\"name\": \"Ada\", \"tags\": [\"admin\"]}")!
print(user.email ?? "no email")                       // no email
print(to_json(user))                                  // {"name":"Ada","tags":["admin"],"email":null}
print(parse("[1, 2]")!.at(1).as_int() ?? 0)            // 2
```

HTTP requests give `Response ! HttpError`. A status of 400 or more is a failure too, which keeps the status and the body. `get`, `post`, `put` and `delete` cover the common cases and take optional `headers` and `timeout` (`get(url, headers = Map("Accept" -> "text/plain"), timeout = Duration.of_seconds(5))`), and `send(request)` takes a `Request` with any method, headers and timeout. Requests to the same URL, query included, keep their order, though GETs and HEADs may overlap. Requests to different URLs run concurrently. Requests go through libcurl, which the program loads when it makes its first request. See item 70.

```destrier
from http import get, send, Request
from json import parse

class Repository {
    name: String
    stargazers_count: Int
}

found = get("https://api.github.com/repos/rust-lang/rust")!
print(parse<Repository>(found.body)!.stargazers_count)
request = Request.get("https://example.com/").with_header("Accept", "text/html")
print(send(request)!.header("content-type") ?? "unknown")
```

Times are values as well. `now()` reads the clock once every statement above it in its block is done, and `sleep(duration)` pauses its block: everything written above it happens first and everything below waits for it. Zones come from the system's zone database. See items 68 and 78.

```destrier
from time import now, Instant, Date, Zone

paris = Zone.named("Europe/Paris")!
print(now().in_zone(paris))                          // 2026-12-13T16:04:01.25+01:00
print(Date.of(2024, 2, 29)!.plus_years(1))           // 2025-02-28
print(Instant.parse("2026-07-01T12:00:00Z")!.in_zone(paris).time())   // 14:00:00
```

Random numbers are values too: a generator never changes, and each draw gives a `Draw` holding the `value` and the generator to draw from `next`. The same seed gives the same numbers on every run, whatever the number of threads; `Random.from_system()` seeds from the operating system. The generator is not meant for secrets. See item 67.

```destrier
from random import Random

roll = Random.seeded(42).int_between(1, 6)
again = roll.next.int_between(1, 6)
print("{roll.value} then {again.value}")
```

Databases are declared with their schema. Each table becomes a class of rows with Django-like functions, conditions are Destrier expressions compiled to SQL with bound values, and raw SQL is read by the compiler, which binds each `{value}` and types the rows from the schema. Each table is an effect target (reads overlap, writes wait), `atomic { }` is a transaction, and reading a reference in a `for` loop fetches every row the loop needs in one query. SQLite and Postgres (with TLS) are compiled into `dst`, so programs need nothing installed. See [docs/library/sql.md](docs/library/sql.md) and item 81.

```destrier
from sql import sqlite, SqlError

database Shop on sqlite("shop.db") {
    table User {
        name: String
        email: String unique
    }
    table Order {
        user: User on delete cascade
        total: Float
    }
}

ana = User.create("Ana", "ana@example.com")!
Order.create(ana.id, 40.0)!
for order in Order.filter(Order.total > 10.0 && Order.user.name.starts_with("A")).all()! {
    print("{order.total} for {order.user!.name}")         // the users come in one query
}
print(Shop.query("SELECT count(*) AS orders FROM \"order\" WHERE total > {10.0}")!.length())
```

## Building

You need:

- Rust 1.89 or newer ([rustup.rs](https://rustup.rs)).
- LLVM 18 with its development files. The compiler uses [inkwell](https://github.com/TheDan64/inkwell) with the `llvm18-1` feature. On Ubuntu or Debian: `sudo apt install llvm-18-dev libpolly-18-dev`. On macOS: `brew install llvm@18`, then `export LLVM_SYS_181_PREFIX=$(brew --prefix llvm@18)`.
- A C compiler (`cc`, or the one named by `CC`), which compiles the runtime and links programs.

```sh
cargo build --release
```

The binary is `target/release/dst`. Built this way, it uses your system's LLVM and the libraries that LLVM was built with (such as zstd and libffi), so it is meant for the machine it was built on. Release binaries are built against an LLVM compiled by [scripts/build-llvm.sh](scripts/build-llvm.sh) instead, which leaves them with no dependency but the C library; [docs/releasing.md](docs/releasing.md) says how releases are made.

## Using the compiler

```sh
dst check program.dst    # check types and print the inferred types
dst graph program.dst    # print each function's effects and dependency graph
dst parse program.dst    # print the syntax tree
dst tokens program.dst   # print the tokens
dst run program.dst      # compile and run
dst build program.dst    # compile to a native program named `program`
dst llvm program.dst     # print the generated LLVM IR
dst --version            # print the version (nightly builds add their commit and date)
dst format program.dst   # rewrite files (or every .dst file in a folder) in the Destrier style
dst format --check src   # list the files that are not formatted; exit code 1 if any
dst fix src              # apply the compiler's fixes, such as `?` to `!` on a value that can fail
dst lsp                  # the language server, for editors (see Editor support)
dst migrations make program.dst  # write the migrations of its databases' changed schemas
dst migrate program.dst  # apply its databases' pending migrations (docs/library/sql.md)
dst openapi program.dst  # print the OpenAPI document of its web server (docs/library/server.md)
```

`dst format` has no options: every Destrier file is laid out the same way. Four spaces of indentation and lines up to 100 columns; brackets that do not fit put one item per line with a trailing comma; a long chain of method calls puts each call on its own line; a body written on one line stays on one line when it holds a single statement and fits. Blank lines (at most one in a row) and comments are kept, and comments after code on neighbouring lines are lined up. Parentheses are only kept where the meaning needs them, or around arithmetic inside a range. The formatter never changes what a program means: the tests check that the syntax tree and the comments of every case file survive formatting, and that formatting twice changes nothing.

During development, run it through Cargo:

```sh
cargo run -- parse tests/cases/parse/first_script.dst
```

Errors point at the exact place in the source and suggest a fix where one is clear:

```text
error: parameter `a` needs a type
 --> errors/missing_parameter_type.dst:1:9
  |
1 | fun add(a, b: Int) -> Int {
  |         ^ missing type
  = help: parameter types are always required: write `a: Type`
```

Type errors explain what is missing:

```text
error: expected `Named`, found `Int`
 --> check/errors/missing_field.dst:9:10
  |
9 | describe(42)
  |          ^^ argument `thing`
  = help: `Int` has no field `name`
```

The parser and the type checker both keep going after an error, so one run reports every problem in a file.

## Testing

```sh
cargo test
```

This runs the unit tests and the case tests. Each case is a `.dst` file under `tests/cases`, with one or more expectation files next to it:

| File | Meaning |
| --- | --- |
| `name.tree` | The file parses, and `dst parse` prints exactly this tree |
| `name.types` | The file type checks, and `dst check` prints exactly this summary |
| `name.graph` | `dst graph` prints exactly these effects and dependency graphs (cases under `tests/cases/graph`) |
| `name.errors` | The file fails, and these are exactly the errors printed (cases under `tests/cases/check` run `dst check`, the others `dst parse`) |
| `name.output` | `dst run` prints exactly this (cases under `tests/cases/run`) |

Cases under `tests/cases/run` are programs: they are compiled and run with `DESTRIER_CHECK_LEAKS` set, so a value that is never freed fails the case. A `.errors` file next to one is what the program must print on standard error, and it must then exit with a failure.

To add a case, write the `.dst` file, then record the compiler's current output and review it:

```sh
DESTRIER_BLESS=1 cargo test --test cases   # writes .tree, .types, .graph, .errors or .output files
git diff tests/cases                       # check they are right
```

To run only some cases, pass a filter: `cargo test --test cases -- match`.

`tests/docs.rs` runs every Destrier example in [docs](docs) with `dst run` and compares its output with the `text output` block under it. Examples that make web requests are skipped unless `DESTRIER_DOCS_NETWORK` is set.

`tests/parallel.rs` tests the thread pool. It runs every program under `tests/cases/run` many times with 1, 2, 4 and 8 threads and checks that each run prints exactly the expected output and frees every value (set `DESTRIER_STRESS_RUNS` to change the number of runs, 25 by default), and it runs the programs under `tests/parallel` with `DESTRIER_STATS` to check that independent calls, and effects on different targets, really run at the same time.

`tests/sql.rs` tests the `sql` module beyond the cases: SQLite files checked against their schema between runs, the cases on a shared pool of connections with several threads, and, when `DESTRIER_POSTGRES_URL` names a Postgres database the test may empty (`postgres://destrier:secret@localhost/destrier_test`), every `run/sql_*` case on Postgres. CI starts the runner's Postgres for it.

`tests/examples.rs` runs every program in `examples/` and compares its output with `tests/examples/<name>.output`, feeding it `tests/examples/<name>.input` when there is one (`DESTRIER_BLESS=1 cargo test --test examples` records the output).

`tests/graph_properties.rs` checks the dependency graph of every case that type checks against the ordering rule: it gives every target known only at run time random values, picks a branch for every `if`, `match` and presence block, drops the edges the runtime would drop, and checks that any two effects on the same target are still ordered.

## How programs run

Each function is compiled once per combination of concrete classes passed to it, so a parameter typed by a shape costs nothing at run time. A value that really can be of several classes (`if flag { user } else { dog }`, `[user, dog]`) is a pair of the object and a small table of functions for the fields and methods of the shape the classes share; reading a field or calling a method looks in the table, and `match` reads the class from it. Optional values and failures are small structs (`{ present, value }` and `{ failed, value, error }`), never heap allocations. Strings, lists, generators, objects and function values live on the heap with an atomic reference count, as in V1 of the spec's Memory section; releasing is iterative, so freeing a list of a million nodes cannot overflow the stack. A binding's value is released right after the last statement that reads it. Functions use LLVM's `fastcc` with `-tailcallopt`, so tail calls never grow the stack, including between different functions.

### On the thread pool

The runtime starts one thread per core (or `DESTRIER_THREADS`). In a block where a statement doing real work (a call to a function of the program or to a function value, a loop, a file operation) does not depend on every other statement, each statement of the block becomes a task: a function of its own that reads the bindings it needs from the block's frame, on the stack of the function running the block, and stores the binding it makes there. A statement is queued once every statement it waits for in the graph has finished, so a thread never waits in the middle of one; a thread waiting for a whole block to finish runs other queued statements meanwhile, and idle threads steal work from each other. The block ends once all its statements are done, and its bindings then belong to the enclosing scope as usual. Other blocks run in order, as before, and so does the value of a function's last statement, so that tail calls stay tail calls.

- **Ordering.** Effects on the same target follow the graph's edges. A `maybe` edge for a target that only some branches of an `if`, `match` or presence block act on is released as soon as the statement picks a branch that does not act on it. A `maybe` edge between two files whose paths are only known at run time (bindings or parameters) is released as soon as both paths are known and turn out to differ. Other `maybe` edges (functions passed as arguments, paths built inside an expression) are kept: the later statement waits.
- **Leaving early.** When a statement leaves the function (`!`, `?`, `return`, `fail`), the earliest such statement in source order wins: statements written before it still run, statements after it that have not started are skipped, and effects already running on other targets finish (spec item 43). A panic waits the same way for the statements before it, then stops the program.
- **Recursion.** A statement that may call a recursive function never starts before an earlier statement of its block that may leave the function, so a base case written as an early `return` stops the recursion with any number of threads.
- **Granularity.** A block whose runs take less than about 20 microseconds stops using the pool after a few runs, and a block runs in order whenever the pool already has more queued statements than threads, so deep recursion does not flood the queues.
- **Loops.** `map` and `filter` with a function that acts on no target, and `for` expressions with such a body, compute many items at once on the pool (a list in chunks, a generator a window of items ahead). A `for` statement whose first lines are pure bindings doing real work (`value = fibonacci(n)`) computes them for items ahead of the loop, and runs the rest of the body (`print(value)`) item after item, in order. `map` with a top-level function that has effects, and a `for` statement over a list whose body has effects, run their items at the same time when the items act on different files or URLs (the item itself names its file or URL), keeping the order between items that share one (spec item 79); a body that prints runs its items in order. `fold` stays in order. A panic in an item computed ahead is raised when the loop reaches that item, so the output is the same as with one thread.
- **Memory.** Reference counts are atomic while statements run on different threads, so a value can be shared by them (while only one thread runs, they change with plain loads and stores); each statement borrows what it reads from the frame. A binding's value is freed right after the last statement reading it: in a block run in order, right after that statement; on the pool, by a small task that waits for every statement reading it.

The script itself runs on a thread with a 256 MB stack, as do the pool's threads, since a thread waiting for a block may run other statements on top of its own calls.

## The dependency graph

`dst graph` prints, for every function, the targets its effects act on, then one entry per statement: its line, what it acts on, and which earlier statements it waits for and why. For the spec's example:

```text
fun save_all
  effects: console, file "a.txt", file "b.txt", file "settings.txt" (read)
  10: a = fibonacci(35)
  11: b = fibonacci(36)
  12: print("computing...")
      effects: console
  13: write_file("a.txt", "{a}")?
      effects: file "a.txt"
      after: 10 (a)
      may leave early
  14: write_file("b.txt", "{b}")?
      effects: file "b.txt"
      after: 11 (b)
      may leave early
  15: settings = read_file("settings.txt")?
      effects: file "settings.txt" (read)
      may leave early
  16: print("settings: {settings}")
      effects: console
      after: 12 (console), 15 (settings)
```

A statement waits for the statements that made the bindings it reads, and for the previous statement acting on the same target. A target known only at run time (`file <path>` for a parameter, `file <computed>`, `effects of <action>` for a function passed in, `effects of <thing>.describe` for a method of an argument) gives `maybe` edges, which the runtime drops once both targets are known and differ. Statements holding a block (`if`, `match`, `for`) list the graph of each block below them. Each copy of a function knows the classes it was given, so method calls are exact, and functions stored in fields and lists keep their effects. How the compiler decides which code a call reaches, the choices it made where the spec is not explicit, and the early exit rule are items 36 to 43 of [docs/spec-questions.md](docs/spec-questions.md).

## Layout

| Path | Contents |
| --- | --- |
| `src/lexer.rs` | Source text to tokens, including string interpolation and new line handling |
| `src/parser.rs` | Tokens to the syntax tree, with error recovery; the precedence table is at the top |
| `src/syntax.rs` | The syntax tree types |
| `src/checker.rs` | The type checker: declarations, structural checks, narrowing, `match` coverage, unhandled failures |
| `src/types.rs` | Types as the checker sees them, and the structural "fits" relation |
| `src/tree.rs` | Prints a syntax tree as indented text |
| `src/graph.rs` | Effect inference (which targets each function acts on) and the dependency graph of every block |
| `src/codegen/` | Code generation to LLVM IR: concrete types and copies per class (`types.rs`, `mod.rs`), statements and expressions (`lower.rs`), calls (`calls.rs`), `match` (`patterns.rs`) |
| `src/codegen/parallel.rs` | Blocks run on the thread pool: one function per statement, the frame, and the table of the graph's edges |
| `src/codegen/recursion.rs` | Which code may call a recursive function, so it never runs ahead of an early exit |
| `src/codegen/pipeline.rs` | `for` statements whose first lines are pure: those lines run ahead of the loop, on the pool |
| `src/codegen/dynamic.rs` | Values of several classes: the tables of fields and methods, and conversions between shapes |
| `src/driver.rs` | Optimizes the IR, writes an object file and links it with the runtime |
| `src/built_ins.rs`, `src/codegen/built_ins/` | The functions the compiler provides: a row each (types, effects, what a package needs to use it), and their code by topic |
| `src/templates.rs`, `src/web/admin/*.dst`, `src/sql/table.dst` | Destrier code the compiler fills in and adds to programs: the admin's API and a table's classes |
| `runtime/*.c` | The runtime linked into every program, put together from a file per topic: reference counting, strings, lists, maps, generators, console and files, the thread pool (`runtime_files!` in `src/driver.rs` lists them) |
| `src/sql/` | Declared databases: the expansion of `database` items into row classes and model functions (`mod.rs`), the SQL reader that finds the tables a statement touches and the types of its columns (`analyze.rs`), schemas and their CREATE statements (`schema.rs`), and fetching references ahead in loops (`fetch.rs`) |
| `runtime/sql.c`, `runtime/tls.c` | The runtime's SQL part, linked into programs that use databases: connection pools, transactions for `atomic`, the SQLite driver and the Postgres protocol; TLS and hashes over Mbed TLS |
| `runtime/sqlite`, `runtime/mbedtls`, `runtime/webp`, `build.rs` | SQLite 3.54.1, Mbed TLS 3.6.8 (Apache-2.0) and libwebp 1.6.0 (BSD), compiled once by `build.rs` into an archive that `dst` carries |
| `src/format.rs` | `dst format`: prints the syntax tree back in the one Destrier style, with the comments |
| `src/server.rs` | `dst lsp`: the language server (diagnostics, formatting, hover, go to definition, outline) |
| `editors/vscode` | The VS Code extension: syntax colors and the language client |
| `src/modules.rs` | Reads the files a program imports and merges them into one program under full names |
| `src/diagnostic.rs` | Error messages and their rendering |
| `src/source.rs` | Source files, spans, and line and column lookup; each file of a program has its own range of positions |
| `src/main.rs` | The `dst` command line tool |
| `fuzz/`, `scripts/sanitize.sh`, `scripts/check-runtime.sh` | Random bytes for the runtime's readers, its tests under AddressSanitizer, and its C warnings |
| `tests/cases` | Example programs with their expected trees, errors, or output |
| `tests/format.rs`, `tests/format` | The formatter on every case file (same tree, same comments, stable), and its own cases with their `.formatted` output |
| `examples/`, `tests/examples.rs`, `tests/examples` | Sample programs, and the test that runs them with their input and expected output |
| `tests/lsp.rs` | The language server driven as an editor would, over an in-memory connection |
| `docs`, `tests/docs.rs` | The tutorial and the standard library reference; the test runs every example in them and checks its output |
| `tests/parallel.rs`, `tests/parallel` | Stress runs of every program with several thread counts, and checks that work overlaps |
