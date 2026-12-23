# Your first program

Write this in `hello.dst`:

```destrier
print("Hello, world")
```

```text output
Hello, world
```

and run it:

```sh
dst run hello.dst      # compiles to a temporary program and runs it
dst build hello.dst    # or writes a native program named `hello` next to the file
./hello
```

A file is a script: its top-level statements are the program. There is no `main` function, and functions, classes and types can be declared anywhere in the file, before or after the code that uses them.

## Starting a project

`dst new` makes a folder to start from, with a program, a test and a `destrier.toml`:

```sh
dst new greeter                      # a command line program
dst new --template server notes-api  # a web API with a database
dst new --template app counter       # an app with widgets
cd greeter
dst run main.dst Ada
dst test
```

It never writes in a folder that is already there.

## A slightly bigger program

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

```text output
Hello, Max
This is Max
fibonacci sum: 2178309
no nickname
1 squared is 1
2 squared is 4
3 squared is 9
```

Things to know while writing a first script:

- Nothing is ever changed in place. `name = value` makes a new binding, and a name cannot be bound twice while it is in scope. Build new values instead (`older = max.with(age = 31)`), and loop with `for`, list methods such as `map` and `fold`, or recursion.
- There is no `async` or `await`. Each statement starts as soon as the bindings it reads exist, and `print`s, like reads and writes of one file, still happen in the order they are written. The output is the same as if everything ran in order.
- A failure passed up at the top level (`parse_age("x")?`) prints `error: not a number: x` on standard error and exits with code 1. A panic, which means a bug (`panic("...")`, recursion deeper than the stack), prints `panic: ...` and exits with code 101.

## When the compiler says no

Errors point at the exact place and say how to fix it. The compiler keeps going after an error, so one run reports every problem in a file:

```destrier error
fun add(a: Int, b: Int) -> Int {
    a + b
}

total = add(1, "2")
```

```text output
error: expected `Int`, found `String`
 --> example.dst:5:16
  |
5 | total = add(1, "2")
  |                ^^^ argument `b`

1 error found in example.dst
```

## Tools you will use while learning

| Command | What it does |
| --- | --- |
| `dst check file.dst` | Type checks the program and prints the type inferred for every binding |
| `dst graph file.dst` | Prints what each statement waits for, and why |
| `dst format file.dst` | Rewrites the file in the one Destrier style |
| `DESTRIER_THREADS=1 ./program` | Runs a program on one thread (by default, one thread per core) |
| `DESTRIER_STATS=1 ./program` | Prints how much ran in parallel when the program ends |

[The dst command](../tools/commands.md) lists every command.

## Programs of several files

`from geometry.shapes import Circle, area` reads `geometry/shapes.dst`, starting from the folder of the script given to `dst`. Only the entry script runs statements; imported files declare functions, classes, enums and types. The [tour](../tutorial.md#modules) explains modules, and [examples/](../../examples) holds complete sample programs: a word counter, a JSON tool, a CSV report, a time zone planner, a URL checker, a lending library on SQLite and a web API.

Next: [A tour of Destrier](../tutorial.md).
