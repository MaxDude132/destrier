# System

`from system import arguments, environment, current_folder, program_path, system_name, processor_name, read_input, write_output, exit, run, run_all, start, Command, Output, Process, RunError`

| Function | Gives | Notes |
| --- | --- | --- |
| `arguments()` | `List<String>` | The command-line arguments given after the program's name; empty when there are none |
| `environment(name)` | `String?` | The value of an environment variable; `none` when it is not set (an empty value is `""`) |
| `current_folder()` | `String` | The folder the program was started from, which relative paths start at |
| `program_path()` | `String` | The file of the running program itself |
| `system_name()`, `processor_name()` | `String` | `linux`, `macos`, `windows`, `android`, `ios`, or `browser` in a page; `x86_64`, `aarch64`... |
| `read_input(count)` | `Bytes` | `count` bytes of the input, waiting for them; fewer at its end |
| `write_output(contents)` | `Unit` | Writes text or bytes to the output as they are, with no line break |
| `exit(code)` | never returns | Stops the program with an exit code from 0 to 255 |
| `run(program, arguments, ...)` | `Output ! RunError` | Runs another program and waits for it |
| `run_all(commands)` | `List<Output> ! RunError` | Runs several programs at the same time and waits for all of them |
| `start(program, arguments, ...)` | `Process ! RunError` | Starts a program and gives it still running, to read its output as it comes |

`eprint(value)`, the error output's `print`, needs no import.

`dst run file.dst a b` passes `a` and `b` to the program, and a program built with `dst build` gets its arguments as usual: `./program a b`. To read options (`--name value`) into a class, use [`cli`](cli.md).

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

## Exact input and output

`print` ends its line, and `read_line` reads one. A program that talks to another one often needs neither: a prompt stays on its line, and a protocol says how many bytes come next. `write_output(contents)` writes text or bytes as they are, in order with `print`'s lines, at once. `read_input(count)` waits for that many bytes and gives them, fewer when the input ends first. It goes on from where `read_line` stopped, so a header can be read by line and its body by size, as language servers do:

```destrier
from system import read_input, write_output

fun answer(body: String) {
    write_output("Content-Length: {body.to_bytes().length()}\n\n{body}")
}

header = read_line() ?? "Content-Length: 0"
size = (header.split(": ").last() ?? "").to_int() ?? 0
read_line() ?? ""
body = read_input(size)
answer("got {body.length()} bytes")
```

```text output
Content-Length: 11

got 0 bytes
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

## Programs running alongside: `start`

`run` waits for a program to end and gives its whole output then. `start` gives the program at once, still running, as a `Process`: read its output line by line as it writes it, write to its input while it runs, stop it, and `wait` for its end when you choose. It takes `run`'s `program`, `arguments`, `folder` and `environment`, and fails only when the program cannot start.

```destrier
from system import start

counting = start("sh", ["-c", "echo one; sleep 0.2; echo two"])!
for line in counting.lines() {
    print("got {line}")
}
counting.wait()!
```

```text output
got one
got two
```

| `Process` | |
| --- | --- |
| `program`, `id` | Its name as given, and the system's process id |
| `lines()` | `Generator<String>`: its standard output, a line at a time as it writes them, without line breaks; ends when the program does |
| `error_lines()` | `Generator<String>`: its error output, the same way |
| `write(text)` | `Unit ! RunError`: gives text to its standard input; fails once the input is closed or the program stopped reading |
| `close_input()` | Closes its standard input, which a program reading it to the end takes as the end |
| `wait()` | `Output ! RunError`, as `run` gives: waits for its end, with what `lines()` and `error_lines()` did not read; fails when it ended with a code other than 0 or was stopped by a signal |
| `stop()`, `kill()` | Asks it to stop (SIGTERM) or ends it at once (SIGKILL); on Windows both end it at once |
| `close()` | Stops it if it still runs and waits for its end, so a [`with` block](../tutorial.md#resources-with) ends it with the block |

Threads of the runtime read both outputs as they come, so a program never blocks on a full pipe while the other one is read; what no loop reads waits in memory for `wait`. As with `run`, bytes that are not UTF-8 become U+FFFD. A program left running is not stopped when this one ends: `wait` for it, or open it in a `with` block.

```destrier
from system import start

with sorter = start("sort")! {
    sorter.write("pear\napple\n")!
    sorter.close_input()
    print(sorter.wait()!.output.lines())
}
```

```text output
["apple", "pear"]
```

`start`, each `Process` call, and starting to read `lines()` are barriers, like `run`: the program may act on any file or URL. Reading the lines themselves waits only for the program.

## For benchmarks: `measure`

`measure(work)` calls a function and drops what it gives. It is what [`dst bench`](../tools/benchmarks.md) calls for each `@benchmark` function: run by it, the function is called again and again and timed. In any other program it is called once, so there is no reason to use it by hand.
