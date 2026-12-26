# Debugging and coverage

`dst debug` runs a program under the debugger, from an editor: breakpoints, stepping, the call stack and the values of bindings. `dst coverage` runs a program and reports which of its lines ran. Both rest on the same thing: the compiler can put a small **probe** before each line of code of the program's own files (not the library's).

A line of code is a line where a statement starts, or a `match` arm that is not a block. Two statements on one line share it. Blank lines, comments, declarations (`class`, `fun` headers, fields) and the closing `}` are not lines of code.

## The debugger

`dst debug` speaks the [Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/), so it works in any editor that does: VS Code with the [Destrier extension](editors.md), Neovim with nvim-dap, Helix, Zed, Emacs with dape. The editor starts `dst debug` and sends it a `launch` request naming the file:

```json
{
  "type": "destrier",
  "request": "launch",
  "name": "Debug app.dst",
  "program": "${workspaceFolder}/app.dst",
  "cwd": "${workspaceFolder}",
  "args": ["--port", "8000"],
  "env": { "DESTRIER_SQL_LOG": "1" },
  "stopOnEntry": false
}
```

| Field | Meaning |
| --- | --- |
| `program` | The entry script (required) |
| `cwd` | The folder the program runs in, and where `dst` reads it from (default: the editor's) |
| `args` | Arguments for the program (`arguments()`) |
| `env` | Environment variables for the program |
| `stopOnEntry` | Stop at the first line of code, before anything runs |

`dst debug` builds the program with the debugger's probes, then runs it. Errors in the program are shown in the editor's debug console, and the session ends. What the program prints goes to the debug console too; it reads no standard input.

What it can do:

- **Breakpoints** on lines. A breakpoint on a line that is not code (a comment, a blank line) moves to the next line of code of the file, and the editor shows it there. Breakpoints can be added and removed while the program runs.
- **Conditions and counts.** A breakpoint may have a condition (`order.total > 100 && order.note is none`), and stops only when it is true; or a hit count: `5` stops the fifth time the line is reached, `>= 5` from then on, `% 5` every fifth time. A condition that cannot be worked out stops the program and says why in the debug console.
- **Log points**: a message with `{expressions}` in it, `total is {order.total}`, written in the debug console each time the line is reached, without stopping.
- **Continue**, **step over** (the next line of the same function, or of its caller once it returns), **step into** (the next line that runs, in a function called on this line when there is one), **step out** (the next line of the caller), and **pause** (stops at the next line any part of the program reaches).
- **The call stack**: each frame is the function (`classify`, `Point.sum`, `script` for the top-level statements) and its line.
- **Bindings**: the bindings in scope in the innermost frame, each with its type and its value as `print` shows it. A class without a `to_string` method is shown field by field, `Point(x = 1, y = 2)`. An optional shows `none` or its value, a value that may fail `Failure(...)` or its value. Functions and generators show only their type.
- **Looking inside**: objects, lists, maps, sets and pairs open in the editor to show their fields and items, and those open in turn: 8 levels deep, the first 100 items of a collection, and at most 5,000 values at a stop.
- **Expressions**, in the editor's watches, in its debug console, and when hovering: a binding, its fields (`order.customer.name`), items (`names[0]`, `prices["tea"]`), `length()` and `is_empty()`, numbers and texts, `is none`, and the operators `|| && ! == != < <= > >= + - * / %`. The debugger works them out from the values it was sent. It runs none of the program's code, so looking at a value never changes what the program does, and other methods cannot be called.

### How it runs a program

Destrier runs statements as soon as what they need is ready, many at once on the thread pool. Stepping through that would jump between lines in an order that changes from one run to the next, so **under the debugger a program runs in order, one statement after the other, as written**, on one thread. The spec guarantees that a program's output is the same either way (unless something fails, see [Effects and concurrency in depth](../language/effects.md)), so what you debug is what the program does, only slower. It also keeps every value until the end of its block, to show it, so a program that hands a large list from function to function copies it at each step there: debug it on a small input.

Under the debugger, a binding also keeps its value until its block ends, instead of being freed right after its last use, so that it can be shown; and no function is inlined into another, so that each call has its frame.

When a program has several threads of its own (a web server answers requests on several), one thread stops at a time: the others stop at their next line of code until the stopped one goes on.

Not supported yet: the bindings of frames other than the innermost one, calling the program's functions from an expression, setting values, and attaching to a program already running.

### Other debuggers

The probes need no native debugger. Programs built by `dst build` keep a symbol for every function and frame pointers (see [Profiling](profiling.md)), so gdb and lldb can show where a program is and its native stack, but not Destrier's lines or values.

## Coverage

```sh
dst coverage app.dst                       # runs app.dst, then prints the summary
dst coverage --lcov app.lcov app.dst a b   # also writes an LCOV file; a b go to the program
dst coverage --html coverage app.dst       # also writes an HTML report: coverage/index.html
```

`dst coverage` compiles the program with a counter on each line of code, runs it like `dst run` (with the same arguments and input, and the program's own exit code), then prints on standard error, for each of the program's files, the share of its lines of code that ran and the lines that never did:

```text
app.dst   70.6%  12/17  not run: 3, 6, 13-14, 34
total     70.6%  12/17
```

A range such as `13-14` joins lines of code that follow each other: blank lines and comments between them do not break it. Lines of a function the program never calls are counted, as not run.

`--html <folder>` writes a report to open in a browser: `index.html` lists the files with the share of their lines that ran, and each file has a page with its text, the lines that ran in green with the number of times they ran, the lines that never did in red. The pages need nothing else (no script, no files beside them), so the folder can be kept as a CI artifact.

`--lcov <file>` writes the counts in the LCOV format, which editors read (VS Code's Coverage Gutters shows lines that ran in green and the others in red), and Codecov or Coveralls take in CI. Each line of code gets the number of times it ran.

The counters are written when the program ends, whichever way: at its end, on a failure at the top level, on a panic, or when a web server is stopped with Ctrl-C. A program that crashes on a stack overflow writes none.

Lines that run on the thread pool are all counted: coverage keeps running statements at once (only split statements, the calls of one statement run apart, are turned off, so that each line is counted once per run). The counters cost an atomic addition per line, so a program under coverage runs a little slower.
