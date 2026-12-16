# System

`from system import arguments, environment, exit, run, run_all, Command, Output, RunError`

| Function | Gives | Notes |
| --- | --- | --- |
| `arguments()` | `List<String>` | The command-line arguments given after the program's name; empty when there are none |
| `environment(name)` | `String?` | The value of an environment variable; `none` when it is not set (an empty value is `""`) |
| `exit(code)` | never returns | Stops the program with an exit code from 0 to 255 |
| `run(program, arguments, ...)` | `Output ! RunError` | Runs another program and waits for it |
| `run_all(commands)` | `List<Output> ! RunError` | Runs several programs at the same time and waits for all of them |

`eprint(value)`, the error output's `print`, needs no import.

`dst run file.dst a b` passes `a` and `b` to the program, and a program built with `dst build` gets its arguments as usual: `./program a b`.

Neither changes while the program runs, so reading them acts on no target: they are like pure values and never wait for anything.

```destrier
from system import arguments, environment

names = arguments()
print(if names.is_empty() { "Hello, world" } else { "Hello, {names.join(" and ")}" })
print(environment("DESTRIER_DOCS_SURELY_UNSET") ?? "not set")
```

```text output
Hello, world
not set
```

A typical start of a command-line tool, falling back to standard input:

```destrier
from system import arguments

path = arguments().first() ?? read_line() ?? "notes.txt"
print("reading {path}")
```

```text output
reading notes.txt
```

## Error output: `eprint`

`eprint` writes a line to the error output (stderr), where diagnostics go so that they stay out of what a program's output is piped into. It takes the same values as `print`, and shares its target: prints and eprints keep their written order, so a terminal shows them as written. Inside an `atomic` block its lines are held like `print`'s, and dropped if the block fails.

```destrier
eprint("reading the settings")
print("ready")
```

```text output
ready
```

## Stopping: `exit`

`exit(code)` stops the program with an exit code: 0 for success, anything up to 255 for a failure the calling shell or script can test. A code outside 0 to 255 is a panic.

```destrier
from system import arguments, exit

if arguments().is_empty() {
    print("nothing to do")
    exit(0)
}
print("working")
```

```text output
nothing to do
```

`exit` follows the [early-exit rules](../language/effects.md#leaving-early) of `panic`, with one difference: it is a barrier, like `sleep`. So:

- Effects written before it always happen, wherever they are in the program.
- Nothing written after it starts early, so nothing written after an `exit` that runs ever happens.
- An `atomic` block it leaves is dropped, like a failed one: its prints, file changes and email never happen.
- In a server handler, it stops the whole server.

A top-level failure (`!` on a failure at the top of the script) already stops with code 1, and a panic with code 101; use `exit` for the other codes, or to stop with success early.

## Running programs: `run`

```destrier
from system import run

listing = run("echo", ["hello", "world"])!
print(listing.output.trim_end())
```

```text output
hello world
```

`run(program, arguments)` runs a program and waits for it to end. A name with no `/` is looked up in the folders of `PATH`. No shell runs in between: each argument reaches the program exactly as written, so spaces, quotes, `*` and `$HOME` mean nothing special, and text from users cannot inject commands. To use a shell, run it: `run("sh", ["-c", "ls | wc -l"])`.

| Parameter | Default | |
| --- | --- | --- |
| `program` | | The program's name or path |
| `arguments` | `[]` | Its arguments |
| `input` | `""` | Given to it on its standard input |
| `folder` | none | The folder it runs in; this program's folder when none |
| `environment` | `Map()` | Variables set for it, on top of this program's environment |
| `timeout` | none | A `Duration`: a program still running after it is stopped and `run` fails |

It gives `Output ! RunError`. A program that ends with code 0 gives an `Output`, holding everything it wrote on its standard output (`output`) and its error output (`errors`). Anything else is a failure, as with [`http`](http.md), where a status of 400 or more fails: `!` stops at a failed command just as at one that could not start.

| `RunError` field | |
| --- | --- |
| `program` | The program's name, as given |
| `message` | What happened: `grep exited with code 1`, `tool: program not found`, `sleep took longer than 200 ms` |
| `code` | `Int?`: the exit code when the program ended with one other than 0; none when it could not start, was stopped by a signal, or timed out |
| `output`, `errors` | What it wrote before it stopped |

```destrier
from system import run
from time import Duration

counted = run("wc", ["-l"], input = "one\ntwo\nthree\n")!
print(counted.output.trim())
match run("sh", ["-c", "echo checking; exit 3"]) {
    Failure(error) => print("{error.message}, after {error.output.trim_end()}")
    _ => print("passed")
}
match run("sleep", ["5"], timeout = Duration.of_milliseconds(100)) {
    Failure(error) => print(error.code ?? -1)
    _ => print("finished")
}
```

```text output
3
sh exited with code 3, after checking
-1
```

Output is text: bytes that are not UTF-8 become U+FFFD. The program's whole output is kept in memory until it ends.

### Order

A program can read and write any file, URL or database, so the compiler cannot know what it acts on. `run` is a barrier, like `sleep`: everything written before it finishes first, and everything written after it waits for it. Its output is therefore that of a one-thread run, and two `run`s never overlap. To run programs at the same time, say so with `run_all`.

## Several programs at once: `run_all`

`run_all(commands)` starts every program of the list at once and waits until all have ended. A `Command` holds what `run` takes, with the same defaults: `Command("make", ["test"], folder = "api")`. It gives the outputs in the order of the list or, when any program failed, the first failure in that order (once all have ended, so none is left running). As a whole, `run_all` is one barrier, like `run`.

```destrier
from system import run_all, Command

outputs = run_all([
    Command("sh", ["-c", "sleep 0.2; echo first"]),
    Command("sh", ["-c", "echo second"]),
])!
print(outputs.map(text))

fun text(output: system.Output) -> String {
    output.output.trim_end()
}
```

```text output
["first", "second"]
```

Inside an `atomic` block a program runs at once, like a web request: the block cannot take back what it did.
