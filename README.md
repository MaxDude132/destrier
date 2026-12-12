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
| 3 | Sequential code generation to LLVM IR | Not started |
| 4 | Effect inference and the dependency graph | Not started |
| 5 | Thread pool runtime running the graph in parallel | Not started |

Today the compiler reads a `.max` file, parses it and checks its types, then prints what it inferred or reports the errors it found. It does not produce a program yet. Questions about the spec that came up while writing the compiler, and their answers, are in [docs/spec-questions.md](docs/spec-questions.md).

## Building

You need Rust 1.88 or newer ([rustup.rs](https://rustup.rs)).

```sh
cargo build --release
```

The binary is `target/release/maxlang`. LLVM is not needed yet. Code generation (step 3) will add [inkwell](https://github.com/TheDan64/inkwell), which supports LLVM 12 to 23 through one Cargo feature per version (for example `llvm18-1` for LLVM 18.1); at that point you will need a matching LLVM installed.

## Using the compiler

```sh
maxlang check program.max    # check types and print the inferred types
maxlang parse program.max    # print the syntax tree
maxlang tokens program.max   # print the tokens
maxlang run program.max      # compile and run (not implemented yet)
maxlang build program.max    # compile to a native program (not implemented yet)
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
| `name.errors` | The file fails, and these are exactly the errors printed (cases under `tests/cases/check` run `maxlang check`, the others `maxlang parse`) |
| `name.output` | `maxlang run` prints exactly this (for when code generation exists) |

To add a case, write the `.max` file, then record the compiler's current output and review it:

```sh
MAXLANG_BLESS=1 cargo test --test cases   # writes .tree, .types or .errors files
git diff tests/cases                       # check they are right
```

To run only some cases, pass a filter: `cargo test --test cases -- match`.

## Layout

| Path | Contents |
| --- | --- |
| `src/lexer.rs` | Source text to tokens, including string interpolation and new line handling |
| `src/parser.rs` | Tokens to the syntax tree, with error recovery; the precedence table is at the top |
| `src/syntax.rs` | The syntax tree types |
| `src/checker.rs` | The type checker: declarations, structural checks, narrowing, `match` coverage, unhandled failures |
| `src/types.rs` | Types as the checker sees them, and the structural "fits" relation |
| `src/tree.rs` | Prints a syntax tree as indented text |
| `src/diagnostic.rs` | Error messages and their rendering |
| `src/source.rs` | Source files, spans, and line and column lookup |
| `src/main.rs` | The `maxlang` command line tool |
| `tests/cases` | Example programs with their expected trees, errors, or output |
