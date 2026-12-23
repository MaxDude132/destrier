# Effects and concurrency in depth

The [tour](../tutorial.md#automatic-concurrency) shows the idea: statements run as soon as the values they read exist, and effects on the same target keep their written order. This page is the full set of rules, for when you want to know exactly what may run at the same time.

## What counts as an effect

An effect is anything observable outside the computation. Every effect acts on a **target**:

| Target | Acted on by |
| --- | --- |
| the console | `print`, `eprint`, `read_line` (standard output and error output are one target, so they stay in written order) |
| one file | `read_file`, `write_file`, `append_file`, `delete_file`, `file_exists` (a folder is the same target as every file inside it, so `list_folder` and `create_folder` are ordered with them) |
| one URL | `get`, `post`, `put`, `delete`, `send` of the `http` module (the exact URL, query included) |
| one database table | every statement of the `sql` module, through the tables it reads or writes (views, triggers and cascades included) |
| the clock | `now()`, which also waits for every statement above it in its block |
| everything above and below | `sleep(duration)`, `run(program)`, `run_all(commands)` and `exit(code)` of the `system` module: barriers |

`Random.seeded(seed)` is pure: drawing numbers is computing. `Random.from_system()` reads `/dev/urandom` like a file. `arguments()` and `environment(name)` never change during a run, so they act on nothing.

`within(limit, work)` and `first_of(works)` of the `time` module act on what the functions they are given act on, and are ordered with the rest like a call of those functions.

A function is effectful when it performs an effect or calls something that does. Nothing in the source says so: the compiler infers it, per copy of the function, so `describe(quiet)` is pure when `Quiet.to_string` is, even if another class's `to_string` prints. `print`, string interpolation, `==` and `if` call `to_string`, `equals` and `to_bool` for you; their effects count like any call.

## The ordering rules

Inside each block, the compiler builds a dependency graph:

- **Data.** A statement waits for the statements that made the bindings it reads. Bindings never change, so this is exact.
- **Targets.** An effect waits for the previous effect in source order on the same target. Reads of one file, URL or table may overlap; a write waits for every earlier read and write, and a read waits for the last write before it.
- **Unknown targets.** When a target is only known at run time (a path held in a parameter, a function passed as an argument), the later statement gets a *maybe* edge. For paths held in names, the runtime compares them as soon as both are known and drops the edge when they differ. Bind a path to a name rather than building it inside the call (`path = "{folder}/a.txt"`, then `write_file(path, text)`) to get this.
- **Branches.** An `if`, `match` or presence block is one statement for the graph of its block. A target that only some branches act on holds later statements back only when the branch that runs acts on it: `if verbose { print("...") }` delays the next `print` only when it prints.
- **Guards.** A statement with effects waits for every earlier statement of its block that holds a `return` or `fail`, such as a guard clause `if found { return () }`, whatever target it acts on. `dst graph` shows these edges as `guard`.

Everything else runs as soon as it can. The result, when nothing fails:

- Everything written to or read from one target happens in source order, so the console output and each file's contents are exactly those of a one-thread run.
- There are no data races, since nothing is mutable, and no deadlocks, since the graph has no cycles.
- The relative timing of effects on *different* targets is not fixed.

## Seeing the graph

`dst graph file.dst` prints each function's effects and, for each statement, what it acts on and what it waits for:

```destrier
from files import write_file, read_file

fun fibonacci(n: Int) -> Int {
    if n < 2 { n } else { fibonacci(n - 1) + fibonacci(n - 2) }
}

a = fibonacci(25)
b = fibonacci(26)
write_file("a.txt", "{a}")!
write_file("b.txt", "{b}")!
print("a.txt holds {read_file("a.txt")!}")
print("b.txt holds {read_file("b.txt")!}")
```

```text output
a.txt holds 75025
b.txt holds 121393
```

```text
top level
  effects: console, file "a.txt" (read), file "a.txt", file "b.txt" (read), file "b.txt"
  7: a = fibonacci(25)
  8: b = fibonacci(26)
  9: write_file("a.txt", "{a}")?
     effects: file "a.txt"
     after: 7 (a)
     may leave early
  10: write_file("b.txt", "{b}")?
      effects: file "b.txt"
      after: 8 (b)
      may leave early
  11: print("a.txt holds {read_file("a.txt")?}")
      effects: console, file "a.txt" (read)
      after: 9 (file "a.txt" (read))
      may leave early
  12: print("b.txt holds {read_file("b.txt")?}")
      effects: console, file "b.txt" (read)
      after: 10 (file "b.txt" (read)), 11 (console)
      may leave early
```

## Leaving early

When a statement leaves the function (`!` on a failure, `?` on `none`, `return`, `fail`, `panic`, `exit`):

- Effects written **before** it always happen, so a `print` above a failing line always appears.
- Effects written **after** it that have not started are cancelled.
- Effects written after a `return` or `fail` never run once the function left there: a statement with effects waits for every earlier statement that holds one (see the example below).
- Effects written after a `!` or `?` on **other** targets may already have run: they did not wait for the line that failed. A failure stops later work but cannot undo what already happened elsewhere. When several effects must happen together or not at all, use an [`atomic` block](../tutorial.md#atomic-blocks).
- When several statements leave at the same time, the one written first wins.

A guard clause works as written, even when what follows it acts on another target than its condition. Here the `print` waits for the `if`, though it needs nothing from it, so a slug already added prints nothing:

```destrier
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table Item {
        slug: String unique
    }
}

fun add(slug: String) -> Unit ! SqlError {
    if Item.filter(Item.slug == slug).exists()! {
        return ()
    }
    print("adding {slug}")
    Item.create(slug)!
}

add("a")!
add("a")!
print("{Item.count()!} item")
```

```text output
adding a
1 item
```

One exception keeps recursion safe: a statement that may call a recursive function never starts before an earlier statement of its block that may leave the function, so a base case written as an early `return` always stops the recursion.

## Calls inside one statement

A statement with two calls or more that act on nothing, such as `fibonacci(n - 1) + fibonacci(n - 2)` or `Node(build(depth - 1), build(depth - 1))`, can run those calls at the same time, as if each had a statement of its own. That happens only while a thread of the pool has nothing to do and the calls are big enough to be worth it, which in a recursion means the calls near the top; everywhere else the statement runs as written. Results and effects are those of the statement as written:

- Only calls with no effects run apart. Calls that print, write or read keep their written order.
- A call after something that may leave the function (`!`, `?`, `return`, `fail`) in the same statement is never started early: in `check(a)! + check(b)!`, `check(b)` runs only once `check(a)` succeeded.
- Calls that run only sometimes stay where they are: the right side of `&&`, `||` and `??`, and the branches of `if` and `match` (whose own statements are split in turn).
- Inside `atomic`, everything runs in order.

## Loops

Iterations share no bindings, so only effects tie them together:

- `map` and `filter` with a function that has no effects (declared at the top level, inside another function, or a method), and `for` expressions with such a body, compute many items at once: a list in chunks, a generator a window of items ahead.
- `map` over a list, and a `for` statement over a list, run items with effects at the same time when the items act on different targets: `urls.map(fetch)` sends every request at once when the URLs differ. Items that share a target keep their order, so a body that prints runs its items one after the other.
- A `for` statement whose body starts with pure bindings doing real work (`value = fibonacci(n)` before `print(value)`) computes them for items ahead, on the pool, and runs the rest item after item.
- `fold` runs in order, since each step needs the previous total, except a fold that only adds up a value of each item. When the total is an `Int`, the function has no effects, and its body is `total + value` (or `value + total`, `total + a - b`, `total * value`, `value * total`), or an `if` or `match` whose branches each are such a body or `total` itself, with `total` read nowhere else, the items of a list or range are cut into parts folded on different threads, and the parts' totals are added at the end. `Int` arithmetic never rounds, so the result is the same number; a `Float` total always folds in order, since grouping changes its last digits.

```destrier
from files import append_file, read_file

paths = ["one.txt", "two.txt", "one.txt"]
for path in paths {
    match append_file(path, "{path}!") {
        Failure(_) => ()
        _ => ()
    }   // one.txt and two.txt change at the same time
}
print(read_file("one.txt")!)
print(read_file("two.txt")!)
```

```text output
one.txt!one.txt!
two.txt!
```

In every case the output is that of a one-thread run, panics included; only the speed changes.

## Web servers

Requests to a [web server](../library/server.md) run at the same time. Their writes to the same table, file or URL are ordered by arrival, and each handler is an atomic block, so a failed request leaves nothing half done.

## Tuning

| Variable | Effect |
| --- | --- |
| `DESTRIER_THREADS=n` | Size of the thread pool (one thread per core by default; `1` runs everything in order) |
| `DESTRIER_STATS=1` | Prints, when the program ends, how many statements ran on the pool and how many objects were alive at most |

A block whose runs take less than about 20 microseconds stops using the pool after a few runs, and a block runs in order when the pool is already busy, so small work is not slowed down by scheduling. None of this changes what a program prints. The reasons for these rules are in [Concurrency without async](../rationale/concurrency.md) and [Effects and their order](../rationale/effects.md).
