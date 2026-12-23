# Formatting

```sh
dst format app.dst          # rewrite one file
dst format src              # every .dst file in a folder
dst format --check .        # list files that are not formatted; exit code 1 if any
```

`dst format` has no options: every Destrier file is laid out the same way, like `gofmt`. There is no configuration file to agree on, and a diff only ever shows real changes.

The style:

- Four spaces of indentation, lines up to 100 columns.
- Argument, parameter and list brackets that do not fit put one item per line, with a trailing comma. So do the type arguments of a parameter, a field or a binding (`Map<String, List<Int>>`); the type a function returns stays on one line.
- A long `a + b + c` breaks after each operator; a chain of two or more method calls breaks before each `.call()`.
- A block written on one line stays on one line when it holds a single statement and fits; otherwise every statement goes on its own line, as do `match` arms.
- Blank lines are kept, at most one in a row, and none are added. Declarations are never reordered.
- Comments are kept: on their own line, after code (lined up with the comments of neighbouring lines), or after an opening `{`. A list or a call with comments between its items puts one item per line, and each comment stays with its item.
- Parentheses are written only where precedence needs them, plus around arithmetic inside a range (`(n - 1)..n`) and around an `if`, `match` or `for` used as the condition of another one.
- Number literals keep their spelling.

The formatter never changes what a program means: the repository's tests format every test program and check that the syntax tree and the comments are the same, and that formatting twice changes nothing.

Run `dst format --check .` in CI to keep a project formatted. Editors format through the [language server](editors.md).
