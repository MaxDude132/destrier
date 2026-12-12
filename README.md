# MaxLang

MaxLang is a compiled language where code reads sequentially but runs in parallel. Every pure computation starts as soon as its inputs exist, and effects on the same target (the console, one file) happen in source order. Types are structural and checked at compile time, nothing can be mutated, absence is written `T?`, and failure is written `T ! E`. There is no null and there are no exceptions.

The language is defined by the MaxLang V1 spec. This repository holds the compiler, written in Rust, which will generate native code through LLVM.

```maxlang
fun parse_age(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

// top-level statements are the program: there is no main function
a = fibonacci(30)          // these two run in parallel
b = fibonacci(31)
max = User(name = "Max", age = parse_age("30")?)
print(max.greeting())
print("fibonacci sum: {a + b}")
```

## Status

| Step | Build order from the spec | State |
| --- | --- | --- |
| 1 | Lexer and parser to a syntax tree, with good error messages | Done |
| 2 | Type checker: shapes, structural checks, narrowing, exhaustive match, unhandled failures | Done |
| 3 | Sequential code generation to LLVM IR | Done |
| 4 | Effect inference and the dependency graph | Done (still run in source order) |
| 5 | Thread pool runtime running the graph in parallel | Not started |

Today the compiler reads a `.max` file, checks it, and compiles it through LLVM to a native program that runs on a single thread, in source order. It also works out which targets each function's effects act on and builds the dependency graph that says what each statement must wait for (`maxlang graph`), but nothing runs in parallel yet: running the graph on a thread pool is step 5. Questions about the spec that came up while writing the compiler, and their answers, are in [docs/spec-questions.md](docs/spec-questions.md).

## Building

You need:

- Rust 1.88 or newer ([rustup.rs](https://rustup.rs)).
- LLVM 18 with its development files. The compiler uses [inkwell](https://github.com/TheDan64/inkwell) with the `llvm18-1` feature. On Ubuntu or Debian: `sudo apt install llvm-18-dev libpolly-18-dev`. On macOS: `brew install llvm@18`, then `export LLVM_SYS_181_PREFIX=$(brew --prefix llvm@18)`.
- A C compiler (`cc`, or the one named by `CC`), which compiles the runtime and links programs.

```sh
cargo build --release
```

The binary is `target/release/maxlang`.

## Using the compiler

```sh
maxlang check program.max    # check types and print the inferred types
maxlang graph program.max    # print each function's effects and dependency graph
maxlang parse program.max    # print the syntax tree
maxlang tokens program.max   # print the tokens
maxlang run program.max      # compile and run
maxlang build program.max    # compile to a native program named `program`
maxlang llvm program.max     # print the generated LLVM IR
```

During development, run it through Cargo:

```sh
cargo run -- parse tests/cases/parse/first_script.max
```

Errors point at the exact place in the source and suggest a fix where one is clear:

```text
error: parameter `a` needs a type
 --> errors/missing_parameter_type.max:1:9
  |
1 | fun add(a, b: Int) -> Int {
  |         ^ missing type
  = help: parameter types are always required: write `a: Type`
```

Type errors explain what is missing:

```text
error: expected `Named`, found `Int`
 --> check/errors/missing_field.max:9:10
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

This runs the unit tests and the case tests. Each case is a `.max` file under `tests/cases`, with one or more expectation files next to it:

| File | Meaning |
| --- | --- |
| `name.tree` | The file parses, and `maxlang parse` prints exactly this tree |
| `name.types` | The file type checks, and `maxlang check` prints exactly this summary |
| `name.graph` | `maxlang graph` prints exactly these effects and dependency graphs (cases under `tests/cases/graph`) |
| `name.errors` | The file fails, and these are exactly the errors printed (cases under `tests/cases/check` run `maxlang check`, the others `maxlang parse`) |
| `name.output` | `maxlang run` prints exactly this (cases under `tests/cases/run`) |

Cases under `tests/cases/run` are programs: they are compiled and run with `MAXLANG_CHECK_LEAKS` set, so a value that is never freed fails the case. A `.errors` file next to one is what the program must print on standard error, and it must then exit with a failure.

To add a case, write the `.max` file, then record the compiler's current output and review it:

```sh
MAXLANG_BLESS=1 cargo test --test cases   # writes .tree, .types, .graph, .errors or .output files
git diff tests/cases                       # check they are right
```

To run only some cases, pass a filter: `cargo test --test cases -- match`.

`tests/graph_properties.rs` checks the dependency graph of every case that type checks against the ordering rule: it gives every target known only at run time random values, drops the edges the runtime would drop, and checks that any two effects on the same target are still ordered.

## How programs run

Each function is compiled once per combination of concrete classes passed to it, so a parameter typed by a shape costs nothing at run time. Optional values and failures are small structs (`{ present, value }` and `{ failed, value, error }`), never heap allocations. Strings, lists, generators, objects and function values live on the heap with an atomic reference count, as in V1 of the spec's Memory section; releasing is iterative, so freeing a list of a million nodes cannot overflow the stack. Values are released when the scope that holds them ends, not yet right after their last use. Functions use LLVM's `fastcc` with `-tailcallopt`, so tail calls never grow the stack, including between different functions.

## The dependency graph

`maxlang graph` prints, for every function, the targets its effects act on, then one entry per statement: its line, what it acts on, and which earlier statements it waits for and why. For the spec's example:

```text
fun save_all
  effects: console, file "a.txt", file "b.txt", file "settings.txt"
  8: a = fibonacci(35)
  9: b = fibonacci(36)
  10: print("computing...")
      effects: console
  11: write_file("a.txt", "{a}")?
      effects: file "a.txt"
      after: 8 (a)
      may leave early
  12: write_file("b.txt", "{b}")?
      effects: file "b.txt"
      after: 9 (b)
      may leave early
  13: settings = read_file("settings.txt")?
      effects: file "settings.txt"
      may leave early
  14: print("settings: {settings}")
      effects: console
      after: 10 (console), 13 (settings)
```

A statement waits for the statements that made the bindings it reads, and for the previous statement acting on the same target. A target known only at run time (`file <path>` for a parameter, `file <computed>`, `effects of <action>` for a function passed in, `effects of <thing>.describe` for a method of an argument) gives `maybe` edges, which the runtime drops once both targets are known and differ. So does a target that only some branches of an `if` or `match` act on (listed as `only in some branches`): the wait is dropped when the branch that ran left it alone. Statements holding a block (`if`, `match`, `for`) list the graph of each block below them. Each copy of a function knows the classes it was given, so method calls are exact, and functions stored in fields and lists keep their effects. How the compiler decides which code a call reaches, the choices it made where the spec is not explicit, and the early exit rule are items 36 to 43 of [docs/spec-questions.md](docs/spec-questions.md).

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
| `src/driver.rs` | Optimizes the IR, writes an object file and links it with the runtime |
| `runtime/runtime.c` | The runtime linked into every program: reference counting, strings, lists, generators, console and files |
| `src/diagnostic.rs` | Error messages and their rendering |
| `src/source.rs` | Source files, spans, and line and column lookup |
| `src/main.rs` | The `maxlang` command line tool |
| `tests/cases` | Example programs with their expected trees, errors, or output |
