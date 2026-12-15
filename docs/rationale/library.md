# The standard library

## Built in, or imported by name

Methods on built-in types (`String`, `List`, `Int`, `Map`...) are part of the compiler and always available, with no import. Topic libraries are modules imported by plain name, `from json import parse`, with no `std.` prefix, and written in Destrier where possible (decided 2026-12-12). The library was built in six steps, one pull request each: methods of built-in types, maps and sets, files and paths, time and random, JSON, HTTP.

A project file named like a library module (`json.dst`) makes the import an error until one is renamed. Letting the project file win, or the library win, were rejected: either way a program could silently use code its author did not mean.

## Determinism first

Since a program's output must not depend on timing, the library avoids hidden sources of variation:

- **Maps and sets are ordered by key.** `keys()`, `values()` and `entries()` come out sorted, so output never depends on insertion order or hashing.
- **Random numbers are values** (decided 2026-12-12). `Random.seeded(42)` is a pure generator, and a draw gives a `Draw<T>` with the `value` and the `next` generator. Drawing as an effect, like `print`, was rejected: it would make random code order-dependent and untestable. A seeded generator gives the same numbers on every machine, with any number of threads. `Random.from_system()` is the one effectful way to seed.
- **`list_folder` is sorted**, so directory order never leaks into output.

## Failures are specific

Every function that can fail gives `T ! E` with its own error class: `FileError`, `JsonError`, `HttpError`, `TimeError`, `SqlError`, `ServerError`. Each has fields a program can match on and a `to_string()`, so it can still be printed when it reaches the top level.

## Choices by module

- **Files** (decided 2026-12-12). Every file function lives in the `files` module, including `read_file` and `write_file`, which stopped being global. One place for everything that touches the disk, imported explicitly, rather than a few built-ins and a module for the rest. Path helpers are a separate pure module, `path`, that never looks at the disk.
- **Time** (decided 2026-12-12). Instants, durations, calendar dates and named time zones from the system's zone database. Rejected: instants only, and dates in UTC only; programs that plan meetings need real zones. Clock reads and `sleep` follow special ordering rules, explained in [Concurrency without async](concurrency.md#decisions-along-the-way).
- **JSON** (decided 2026-12-13). Both a `Json` value for any JSON and reading and writing the program's own classes, which the compiler generates from their fields. A field matches the key spelled exactly like it; accepting camelCase too, or choosing a key style per call, were rejected. JSON with other spellings goes through `Json`.
- **HTTP** (decided 2026-12-13). A status of 400 or more is a failure, not only a request that gets no answer, since that is what most callers want to check. Both everyday functions (`get`, `post`, `put`, `delete`) and `send(request)` for full control. Requests to the same exact URL are one effect target.
- **Translations** (decided 2026-12-14). gettext `.po` files, read at run time like any other file: a server reads its folder, a page fetches its catalog, and one pure parser serves both, so translations change without a rebuild (rejected: embedding them at build time, which was my pick, or both ways). The language of a request comes from its headers through a middleware for the whole app, and handlers ask for it as a parameter, rather than a global current language, which would be shared state every translated line waits on. Dates have named styles plus ICU patterns, the pattern format Kotlin, Swift and the browser share (rejected: Django's letters, strftime, names only).
- **Mail** (decided 2026-12-14). In atomic code, `send` does everything but the very last SMTP step, the one that makes the server deliver, and that step waits for the commit. So a refused address or a failed sign-in comes back where `send` is called, and a handler that fails, or runs again after a conflict, sends nothing. Rejected: queuing the whole send until the commit (every failure would come too late to handle) and sending at once as `http` does (a failed handler would still send).
- **Dates in any language** (2026-12-14). English, French and Norwegian (Bokmål and Nynorsk) are built in, and a program brings any other language's names with `with_dates`, without changing the module.
- **System** (decided 2026-12-14). `from system import arguments, environment`, rather than global built-ins. Both are fixed for a run, so reading them acts on nothing and never waits.

## Library additions from real programs

The sample programs in `examples/` were written to find gaps, and every gap they found became a decision (2026-12-14): `Float.to_string_with(decimals)`, `pad_start`/`pad_end`, `words`, `with_index`, printing lists and maps as they are written, the `system` module, and clock reads that wait for the work above them.
