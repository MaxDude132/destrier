# Databases

The `sql` module was designed with Maxime one question at a time on 2026-12-14. The guiding idea: **the program knows its schema, so it knows every side effect**, and the compiler can check queries and order them like any other effect.

## Both SQLite and Postgres, built in

Both drivers are native and built into `dst`: SQLite is compiled in, and Postgres's protocol is spoken directly, with Mbed TLS bundled for encrypted connections. A program needs no client library or database service installed to run. Writing TLS from scratch, or leaving TLS out, were rejected. The driver is chosen by the URL, so one program runs on both: `connect(environment("DATABASE_URL") ?? "sqlite:app.db")`.

## The schema is declared in Destrier

```text
database Shop on sqlite("shop.db") {
    table User { name: String, email: String unique }
}
```

The compiler writes the `CREATE` statements. Rejected: a separate `.sql` schema file, and reading the live database while compiling (builds would depend on a running server). On first use, a database must match the declaration exactly, or every statement fails with a `SqlError`; creating whatever is missing, or ignoring differences, were rejected as ways to hide drift.

The location belongs to the declaration, so tables are used directly anywhere, `User.filter(...)`, rather than through a database value (`db.User.filter`).

## Queries are Destrier expressions

A Django-like API on each table (`filter`, `get`, `create`, `update`, `delete`...), with conditions written as Destrier expressions and compiled to SQL with bound values: `User.filter(User.age > 18 && User.name.starts_with("A"))`. Django's `age__gt = 18` keywords, and equality-only filters with raw `WHERE` text, were rejected.

Raw SQL is still there, `Shop.query("...")`, and the compiler reads it: `{value}` in it is always a bound parameter, never pasted text, so SQL injection cannot be written by accident, and the type of each result row is inferred from the schema. A statement the compiler cannot read must list the tables it may change.

## Effects and transactions

Each table is an effect target: reads of a table overlap, writes are ordered. `atomic { }` is a real transaction, and an `atomic` block touching two databases is a compile error, since committing one after the other would not be all or nothing. On Postgres, an atomic block runs `SERIALIZABLE` and is retried automatically on a serialization conflict.

## References without N+1

`user: User` in a table makes a `user_id` column, and `order.user` fetches the user with no `get` call. It is typed `User ! SqlError`, not a plain `User` that would panic when the row is gone. Reads of a reference inside a loop are noticed by the compiler and fetched together, so the classic N+1 query problem does not happen.

## Migrations

- **Generated, as in Django.** `dst migrations make` compares the declaration with what the existing migrations lead to and writes a Destrier file of steps, committed and editable. Comparing with the live database, or hand-written migrations only, were rejected.
- **Run when asked.** `dst migrate app.dst`, or automatically with `migrate on open`. A program that finds migrations still to apply fails with a `SqlError` naming them.
- **Data loss is marked.** A step that loses data is written `destructive drop User.age`; a step missing the word is a compile error. Rejected: a command-line flag, or no guard.
- **Data changes are Destrier code**, in a `data { }` block that sees the tables as they were at that migration (like Django's historical models), rather than SQL steps.
- **No long locks.** Changes that would lock or rewrite a table are split by the generator into expand, backfill and contract migrations, each short.
- **One schema per program.** A running program accepts exactly its own schema; a database migrated by a newer program fails with a `SqlError`.
- **Applied migrations are known by name only**, with no checksum: once applied, a file may change without complaint.

## Many-to-many relations

Designed with Maxime on 2026-12-15, for a site whose projects have technologies and whose posts have tags ([item 102](../spec-questions.md#item-102)).

- **A list field.** `technologies: List<Technology>` in a table declares the relation, and the compiler makes the link table. A declared table can carry data on each link instead: `technologies: List<Technology> through Role`. Rejected: a made link table only (no data on links), and a link table always written by hand.
- **Read as a query, as in Django.** `project.technologies` is a query of the related rows (`all`, `filter`, `count`...) that also changes the links (`add`, `remove`, `set`, `clear`), so a long list is never fetched just to count it. Rejected: a fetched list like `order.user`, with generated `add_technology` functions.
- **The other side only when named.** `back projects` gives `technology.projects`; a name made up by adding an `s` was rejected, since English plurals are not that regular.
- **Conditions follow the relation like a reference.** `Project.filter(Project.technologies.name == "Rust")` means "some technology is named Rust", and several comparisons in one `filter` are about the same related row, as in Django. Rejected: an `any(condition)` method, which was my pick.

## Translated columns

Designed with Maxime on 2026-12-15, for a site translated with Django's modeltranslation ([item 103](../spec-questions.md#item-103)).

- **A type.** `title: Translated<String>`, with the languages listed once on the database, the default first. Rejected: a `translated` word after the type like `unique` (my pick), and a list of languages on each field.
- **A translation table per table**, one row per row and language, so adding a language needs no migration. Rejected: a column per language (my pick) and a JSON column.
- **Every language on each row, or one asked for.** `post.title.in(lang)` works on any row, with every language read in one more query per list of rows; `Post.language(lang)` reads only one. Rejected: either alone.
- **A missing language falls back to the default one**, which every row must have; `exactly(lang)` gives a `T?` without the fallback.
- **Conditions and order name the language**: a bare translated column in a condition is an error, rather than quietly using some current language.
