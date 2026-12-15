# System

`from system import arguments, environment`

| Function | Gives | Notes |
| --- | --- | --- |
| `arguments()` | `List<String>` | The command-line arguments given after the program's name; empty when there are none |
| `environment(name)` | `String?` | The value of an environment variable; `none` when it is not set (an empty value is `""`) |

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
