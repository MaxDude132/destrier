# Trying things out: the REPL

`dst repl` runs what is typed as soon as it is complete, and shows each value with its type:

```text
$ dst repl
> prices = [3, 5, 8]
[3, 5, 8]: List<Int>
> prices.sum()
16: Int
> class Point {
      x: Int
      y: Int
  }
> Point(1, 2)
Point(x = 1, y = 2): Point
> from files import read_file
> read_file("missing.txt")
Failure(missing.txt: No such file or directory): String ! FileError
```

Anything a program holds can be typed: values, bindings, declarations, imports (of the library and of the modules below the current folder), and statements such as `for`. An entry that is not finished, with an open `{` or `(`, goes on with the next line. The arrow keys edit the line and go through what was typed before, also in earlier sessions.

| Command | What it does |
| --- | --- |
| `:type <value>` | Shows the type of a value, without running it |
| `:show` | Shows the declarations and bindings kept so far |
| `:save <file>` | Writes them to a file, as a program |
| `:forget <name>` | Leaves one out |
| `:clear` | Leaves all out |
| `:help`, `:quit` | The commands; leaving (Ctrl-D too) |

## What runs again

Each entry is compiled together with what was kept, and the program runs from its start. So the **bindings kept run again with every entry**, while other statements (`print(...)`, a `for`) run once and are not kept. Most values are the same each time, but a binding that sends a request or writes a file does so again: put such work in a function, and call it when it is wanted. What the kept bindings print is shown only the first time.

Naming something again replaces it, and what was made from it follows:

```text
> x = 2
2: Int
> double = x * 2
4: Int
> x = 5
5: Int
> double
10: Int
```

The language itself has no such thing: in a file, a name is bound once.

A failure that is not handled is fine here, and shown. In a file it is a compile error, so a program written by `:save` may need a `!` or a `??` added.
