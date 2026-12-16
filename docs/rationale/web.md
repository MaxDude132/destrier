# Web servers

The `server` module was designed with Maxime one question at a time on 2026-12-14, with FastAPI as the model: a handler is a typed function, and the framework reads the request into its parameters and turns its return value into the answer.

## Routes are annotated functions

```text
@app.get("/users/{id}")
fun show(id: Int) -> User ! NotFound { ... }
```

Annotations were added to the language for this, and made user-definable wrappers rather than markers known only to the library ([Objects without inheritance](objects.md#annotations-wrap-functions)). A `server` block like `database`, and a list of routes made of plain functions, were rejected. Routes attach to an app, `app = Server(title = "Shop")`, and the compiler gathers every route of the app from every file; routers let routes live in other files.

## Parameters are inferred

A name in the path is a path value; `Int`, `Float`, `String`, `Bool` and lists of them are query values; a class is the JSON body. `Header<T>`, `Cookie<T>` and `Query<T>` say so when needed, and `T?` or a default makes a value optional. A wrong request gets an automatic 422 listing each problem; a class can add `validate()` for checks types cannot express. Constraint annotations on fields were rejected in favour of plain code.

## Answers are return values

The return value is sent as JSON, and failures carry their status: `-> User ! NotFound`, where the failure class has `fun status() -> Int`. A handler never writes to a response object, which keeps it pure and testable: `app.test(request)` answers a request without a network.

## Shared logic

Dependencies are default values, `user: User = depends(current_user)`, like FastAPI's `Depends`, and `@app.middleware` functions run around every request. Both were kept because they solve different problems: per-route needs, and cross-cutting ones.

## Concurrency and atomicity

Requests run at the same time. Their writes to the same table, file or URL are ordered by arrival, like effects anywhere else. **Every handler is atomic** by default: a failure or panic undoes its database and file writes (`atomic = false` turns it off). Opt-in atomicity was rejected: a half-written request is almost never what anyone wants.

**Background jobs** follow the same rules. A job is a named function attached to the app, queued with `job.later(...)` only once the handler succeeds (a job queued by a failed request would act on changes that were undone), and each run is atomic, retried with backoff when it fails. Jobs are named so that they can be stored: in a database given as `Server(jobs = Shop)`, a job is written in the handler's own transaction. Schedules are typed values (`Every(minutes = 5)`, `Daily(hour = 3)`) rather than cron text, so that a mistake is a type error and the reader needs no second syntax.

## Websockets without mutation

A websocket is an annotated class whose state is passed along, never changed, Elm style: `on_message(text) -> Reply<Chat>` returns the new state and the messages to send. A socket value with a `send` effect and a loop reading messages was rejected: it would need mutable state per connection. Broadcasts go through topics, delivered to members as events.

## Signing in

Sessions hold only who is signed in, and handlers stay pure: a handler answers `SignIn(user.id)` or `SignOut()`, and a `SignedIn<T>` parameter reads who is signed in. General session data was rejected; a cart belongs in the database. The session lives in an encrypted cookie by default, with an optional server-side store so that signing out takes effect at once. Passwords are hashed with Argon2id, written natively in the runtime and checked against the RFC's test vectors. CORS, rate limits and security headers are ready-made middleware listed on the server.

## Uploads are checked by their bytes

Decided with Maxime on 2026-12-15 ([item 99](../spec-questions.md#item-99)). A form field typed `Image` takes only a picture, recognized from the file's first bytes rather than the media type the client sends, and never SVG, which can hold scripts. Any other file is an `Upload` whose `kind` also comes from its bytes, narrowed in `validate` with `only([...])`. Limits are on by default (10 MB a file, 40 million pixels an image, against images made to fill memory when decoded) and changed per field with `limit(...)`. Files are stored under random names in a media folder the server serves. Rejected: annotations on fields (new syntax), checks in `validate` only (an admin could not tell a field is an image), and removing photo metadata, which Maxime chose to keep as sent.

## The admin

Decided with Maxime on 2026-12-15 ([item 104](../spec-questions.md#item-104)), who asked for an admin that "should represent data from the database automatically, but allow customization. It should feel modern and fast by default."

- **A server setting**: `Server(admin = Admin(Blog))` serves every table at `/admin`. Rejected: an app value mounted on the server, and generated source files to edit (a scaffold that drifts from the schema).
- **An annotated class per table**, like Django's `ModelAdmin`: `@admin.table(Post) class PostAdmin { ... }` holds settings and methods. Rejected: settings inside `Admin(...)`, which was my pick, and hints in the `database` block.
- **Its own accounts**, an `AdminUser` table with Argon2id hashes and `dst admin user add`, so an app without sign-in still gets a safe admin.
- **Settings plus view code**: `view_<column>` methods run in the browser, compiled into the admin's page, so a column can be shown any way a page can draw it.
- **A list with a side panel**, a search that runs as you type and `Ctrl+K` to jump anywhere, styled with Tailwind classes like Maxime's own site. Rejected: a spreadsheet grid, a separate form page, and a built-in stylesheet (my pick).
- **Every account may do everything**, narrowed per table and row by `can_view`, `can_edit` and `can_delete` methods, rather than Django's permission tables.

## API docs and deployment

`/openapi.json` is written by the compiler from the handlers' types, and `/docs` serves Swagger UI; `dst openapi` prints the document. For deployment, the provided Dockerfile's runtime stage is `debian:bookworm-slim`: distroless was rejected because it has no shell, no `curl` for health checks and no libcurl for the `http` module.
