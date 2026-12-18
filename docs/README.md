# The Destrier Programming Language

Destrier is a compiled language where code reads top to bottom but runs in parallel. Every computation starts as soon as the values it needs exist, and effects on the same target (the console, one file, one URL, one database table) still happen in the order they are written. There is no `async`, no `await`, no thread to start and no lock to take.

```destrier
fun fibonacci(n: Int) -> Int {
    if n < 2 { n } else { fibonacci(n - 1) + fibonacci(n - 2) }
}

a = fibonacci(30)          // these two run on two cores at once
b = fibonacci(31)
print("computing...")      // does not wait for either
print("sum: {a + b}")      // waits for both
```

```text output
computing...
sum: 2178309
```

The rest of the language follows from making that safe and pleasant:

- **Nothing changes.** `name = value` makes a new binding, and no value, variable or field can ever be changed. Two statements running at once can never race.
- **Types are shapes.** A type is the fields and methods a value must have, checked when the program is compiled. Any value with that shape fits, whatever class made it.
- **No null, no exceptions.** A value that may be missing is a `T?`; a value that may have failed is a `T ! E`. The compiler makes you handle both, and there are no wrappers to write: a present value is just the value.
- **Functional and object-oriented.** Classes with methods, enums whose variants are classes, generics, `match` that must cover every case, functions as values.
- **Native and batteries included.** `dst` compiles through LLVM to a native program. The standard library has files, JSON, HTTP, time, SQLite, Postgres, MySQL and MariaDB with migrations, many-to-many relations and translated columns, a web server in the style of FastAPI with sign-in, uploads and websockets, pages compiled to WebAssembly with routes, an admin generated from the database, Redis, email and translations.

## Where to start

- New to Destrier: [install it](getting-started/installing.md), write [your first program](getting-started/first-program.md), then take [the tour](tutorial.md).
- Looking something up: the [standard library](library/README.md), [databases](library/sql.md), [web servers](library/server.md), [pages in the browser](library/browser.md), [the admin](library/admin.md) and [the `dst` command](tools/commands.md).
- Wondering why Destrier works the way it does: the [design rationale](rationale/README.md) explains each principle and the alternatives that were turned down, and the [decision log](decisions.md) lists every decision.
- Working on the compiler: [how the compiler works](contributing/compiler.md) and [its tests](contributing/tests.md).

Every Destrier example in this documentation is a whole program, and the repository's tests run each one and check that it prints what the page shows, so the examples stay correct as the compiler changes. See [writing these docs](contributing/docs.md).
