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

## Websockets without mutation

A websocket is an annotated class whose state is passed along, never changed, Elm style: `on_message(text) -> Reply<Chat>` returns the new state and the messages to send. A socket value with a `send` effect and a loop reading messages was rejected: it would need mutable state per connection. Broadcasts go through topics, delivered to members as events.

## Signing in

Sessions hold only who is signed in, and handlers stay pure: a handler answers `SignIn(user.id)` or `SignOut()`, and a `SignedIn<T>` parameter reads who is signed in. General session data was rejected; a cart belongs in the database. The session lives in an encrypted cookie by default, with an optional server-side store so that signing out takes effect at once. Passwords are hashed with Argon2id, written natively in the runtime and checked against the RFC's test vectors. CORS, rate limits and security headers are ready-made middleware listed on the server.

## API docs and deployment

`/openapi.json` is written by the compiler from the handlers' types, and `/docs` serves Swagger UI; `mur openapi` prints the document. For deployment, the provided Dockerfile's runtime stage is `debian:bookworm-slim`: distroless was rejected because it has no shell, no `curl` for health checks and no libcurl for the `http` module.
