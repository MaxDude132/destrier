# Effects and their order

**Decision:** every effect acts on a target: the console, one file, one URL, one database table, the clock. Effects on the same target happen in source order. Effects on different targets may happen at the same time. The compiler infers all of it; no function is marked.

## Why per target

If every effect waited for the one before it, a program that writes two files and fetches three URLs would do them one at a time, and most of the benefit of running in parallel would be lost for real programs, which are mostly input and output. If effects were not ordered at all, two `print`s could swap and a file could be read before it was written.

Ordering per target is the middle ground that keeps what a reader can observe deterministic: the console output is always the same, each file's contents are always the same, and each server sees its requests in the same order. What is not fixed is the order *between* targets, which no single observer sees.

## Why inferred

Languages that track effects usually make the programmer write them (`throws`, `IO`, `async`, effect rows). Destrier's requirement was that concurrency needs no annotation, and the targets needed for ordering are visible to the compiler anyway: a function is effectful because it calls something effectful. Inference is done per compiled copy of a function, so `describe(quiet)` is pure when `Quiet.to_string` is, even if another class's `to_string` prints (decided 2026-12-12). Functions passed as values, stored in fields or in lists are followed too.

## Choices made for each kind of target

- **Files** (decided 2026-12-12). A literal path is normalized as text (`./out/../a.txt` is `a.txt`). A relative and an absolute path may be the same file, so they are compared when the program runs. Symbolic links are not followed: two paths reaching one file through a link count as different targets, as the spec allows. A folder is the same target as every file inside it, so `list_folder` sees earlier writes inside it.
- **Reads overlap** (decided 2026-12-12). Reads of one file may run at the same time; a write waits for every earlier read and write. The same holds for database tables and URLs.
- **URLs** (decided 2026-12-13). Requests to the same exact URL, query included, are one target. Grouping by path without the query, or by host, were rejected: they would order requests that have nothing to do with each other.
- **Database tables** (decided 2026-12-14). Each table is a target. A statement's tables include what the schema adds: the tables a view reads, trigger statements and cascades.
- **Branches: only the branch that runs** (decided 2026-12-12). A target that only some branches of an `if` or `match` act on holds later statements back only when the branch that runs acts on it. Waiting whenever any branch might act would make every `if verbose { print(...) }` slow down the next print.
- **Implicit calls count** (decided 2026-12-12). `print`, `"{...}"`, `==` and `if` call `to_string`, `equals` and `to_bool` for you, and those methods may have effects. They count like any call, rather than being required to be pure.

## All or nothing: `atomic`

Ordering per target means a failure halfway through can leave some targets changed and others not. The spec accepted that for V1, then added atomic effect groups (decided 2026-12-12): `atomic { ... }` makes the effects inside happen together or not at all. File writes inside are staged in temporary files and moved into place when the block succeeds, prints are held, and database statements run in one transaction.

Two other designs were rejected:

- **Checking everything first, then acting.** Checks and actions can disagree (a disk fills up between the two), and it needs a check for every kind of effect.
- **Undo steps written by the user.** Error-prone, and the undo can fail too.

What `atomic` cannot cover is said plainly: a web request has already been seen by the server, and reading the console cannot be taken back. A handler of the web server is an atomic block by default, so a failed request leaves no half-written data (decided 2026-12-14).

## What is not guaranteed

- The relative timing of effects on different targets.
- Undoing an effect already running on another target when a later line fails (outside `atomic`).
- Two paths reaching one file through a symbolic link are treated as different files.

These limits are deliberate: removing them would mean making every effect wait for every other one.
