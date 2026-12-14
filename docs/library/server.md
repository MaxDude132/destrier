# Web servers

`from server import Server, Router, Header, Cookie, Query, depends, Invalid, Reply, Tls, publish, ServerError`

The `server` module builds web APIs in the style of FastAPI: a handler is an ordinary function, annotated with its method and path; its parameters say what it reads from the request, and its return type says what it answers. The compiler gathers the routes, writes the code that reads and checks each request, and describes the API in an OpenAPI document. The server itself is native, built into `mur`: HTTP/1.1, HTTPS, static files, streamed answers and websockets.

```murmur
from server import Server, Invalid
from http import Request

app = Server(title = "Shop")

class Item {
    name: String
    price: Float

    fun validate() -> Item ! Invalid {
        if self.price < 0.0 { fail Invalid("a price cannot be negative", field = "price") } else { self }
    }
}

class NotFound {
    message: String

    fun status() -> Int {
        404
    }
}

@app.get("/items/{id}")
fun show(id: Int) -> Item ! NotFound {
    if id == 1 { Item("lamp", 25.0) } else { fail NotFound("no item {id}") }
}

@app.post("/items")
fun add(item: Item) -> Item {
    item
}

print(app.test(Request.get("/items/1")).body)
print(app.test(Request.get("/items/7")).status)
print(app.test(Request.post("/items", "\{\"name\": \"desk\", \"price\": -3.0}")).body)
```

```text output
{"name":"lamp","price":25}
404
{"detail":[{"location":"body","field":"price","message":"a price cannot be negative"}]}
```

To serve it, end the program with `app.serve(port = 8000)?` and open `http://127.0.0.1:8000/docs`.

## Apps and routes

An app is declared once, at the top level of a file: `app = Server(...)`. Its settings, all optional:

| Setting | Type | Default | What it does |
| --- | --- | --- | --- |
| `title`, `version`, `description` | `String` | `"Murmur API"`, `"0.1.0"`, `""` | Shown in the API docs |
| `files` | `Map<String, String>` | none | Folders served as they are, by path: `Map("/assets" -> "public")` |
| `docs` | `Bool` | `true` | Whether `/openapi.json` and `/docs` are served |
| `routers` | list of routers | none | The routers whose routes the app serves (see [Routers](#routers)) |

A route is a function annotated with `@app.get(path)`, `@app.post`, `@app.put`, `@app.patch`, `@app.delete`, `@app.head` or `@app.options`. The compiler finds every route of the app, in every file of the program. After the path, a route takes these options, written as literals:

| Option | Default | What it does |
| --- | --- | --- |
| `status = 202` | 201 for `post`, 200 otherwise | The status of a successful answer |
| `media_type = "text/csv"` | from the return type | The `content-type` of a successful answer |
| `summary = "..."`, `tags = ["..."]` | none | Shown in the API docs |
| `atomic = false` | `true` | Whether the handler is atomic (see [Handlers are atomic](#handlers-are-atomic)) |

Paths name their parameters in braces: `"/users/{id}/orders/{number}"`.

## What a handler reads

Each parameter of a handler is read from the request, by its name and its type:

| Parameter | Read from |
| --- | --- |
| named in the path (`id` in `/users/{id}`) | the path |
| `Int`, `Float`, `String`, `Bool`, or a `List` of them | the query: `?page=2`, `?tag=a&tag=b` |
| a class | the body, as JSON (decoded like `parse<T>`) |
| `Header<T>` | the header of that name, with `_` as `-`: `user_agent: Header<String>` reads `user-agent` |
| `Cookie<T>` | the cookie of that name |
| `Query<T>` | the query, to say so for a class or a list |
| `http.Request` | the whole request |
| `= depends(function)` | what `function` gives (see [Dependencies](#dependencies)) |

Inside the handler, `Header<String>` is a plain `String`. A parameter that is optional (`T?`) or has a default value may be missing; any other must be there. `Bool` reads `true`, `1`, `yes` and `on` (and their opposites), in any case.

When a parameter is missing or is not what its type says, the handler does not run and the answer is a 422 that lists every problem:

```murmur
from server import Server
from http import Request

app = Server()

@app.get("/search")
fun search(words: String, page: Int = 1, exact: Bool? = none) -> String {
    "{words} on page {page}"
}

print(app.test(Request.get("/search?words=lamp&page=2")).body)
print(app.test(Request.get("/search?page=two")).body)
```

```text output
lamp on page 2
{"detail":[{"location":"query","field":"words","message":"missing"},{"location":"query","field":"page","message":"\"two\" is not a whole number"}]}
```

Every problem of a JSON body is listed too, not only the first: `{"points": "many"}` for a class with `title: String` and `points: Int` gives one item for `title` and one for `points`.

A body class may also check itself with `fun validate() -> Self ! Invalid`, run once the body is decoded (`Invalid(message, field = "...")`). Its failure is a 422 too.

A handler or a dependency may fail with `Invalid` as well, to refuse a value the types let through. It answers the same 422 list, placed where the parameter named by `field` is read from (or `location = "..."` says where; with no field, the location is `"request"`). A handler failing with a shape that `Invalid` fits, such as `type ApiError = { message: String  fun status() -> Int }`, answers an `Invalid` the same way:

```murmur
from server import Server, Invalid
from http import Request

app = Server()

@app.get("/items")
fun items(page: Int = 1) -> String ! Invalid {
    if page < 1 { fail Invalid("pages start at 1", field = "page") }
    "page {page}"
}

print(app.test(Request.get("/items?page=0")).body)
```

```text output
{"detail":[{"location":"query","field":"page","message":"pages start at 1"}]}
```

## What a handler answers

What the handler gives becomes the answer:

| Return type | Answer |
| --- | --- |
| `()` | 204, no body |
| `String` | the text, as `text/plain` |
| a class, a list, a map... | JSON, as `to_json` writes it |
| `Generator<String>` | each text as soon as it is made (see [Streaming](#streaming)) |
| `http.Response` | exactly that response |

The status is 200, or 201 for `post`, or the route's `status` option.

A handler that can fail (`-> Item ! NotFound`) answers its failure as JSON too, with the status the failure's class gives with `fun status() -> Int`. A failure class without `status` is a compile error, so no failure reaches a client by accident. A handler that fails in several ways names a shape every failure class fits, `type ApiError = { message: String  fun status() -> Int }`; each failure is then sent as the fields the shape requires (`{"message": "..."}`). A failure of another type, such as a database's `SqlError`, is changed with `.map_failure(change)`, or by `?` itself when the handler's failure class has a static `fun from(error: SqlError) -> Unavailable` (see [Failures](../tutorial.md#failures-t--e)). In the API docs, a failure class whose `status` is a plain number is listed under that status, a shape stands for every class of the program that has its fields and methods, and the headers, queries and failures of a handler's dependencies are listed as the handler's own. A panic in a handler answers 500 and prints the panic on standard error; the server goes on.

## Dependencies

What several handlers need, such as the signed-in user, is a function of its own, given as a parameter's default with `depends`. The server calls it first, reading its parameters from the request the same way, and passes what it gives. When it fails, its failure is the answer and the handler does not run:

```murmur
from server import Server, Header, depends
from http import Request

app = Server()

class Unauthorized {
    message: String

    fun status() -> Int {
        401
    }
}

fun current_user(token: Header<String>) -> String ! Unauthorized {
    if token == "secret" { "ada" } else { fail Unauthorized("unknown token") }
}

@app.get("/me")
fun me(user: String = depends(current_user)) -> String {
    "signed in as {user}"
}

print(app.test(Request.get("/me").with_header("token", "secret")).body)
print(app.test(Request.get("/me").with_header("token", "guess")).status)
```

```text output
signed in as ada
401
```

## Middleware

A function annotated with `@app.middleware` runs around every request: it gets the request and the rest of the chain, `next`, and gives the response. Middleware runs in the order it is declared, the first outermost.

```murmur
from server import Server
from http import Request, Response

app = Server()

@app.middleware
fun tag(request: Request, next: (Request) -> Response) -> Response {
    response = next(request)
    response.with(headers = response.headers.with("x-served-by", "murmur"))
}

@app.get("/")
fun home() -> String {
    "home"
}

print(app.test(Request.get("/")).headers.get("x-served-by") ?? "none")
```

```text output
murmur
```

## Routers

Routes in other files attach to a router, which a server then includes. A router takes `prefix` and `tags`, added to each of its routes:

```murmur file=users.mur
from server import Router

users = Router(prefix = "/users", tags = ["users"])

@users.get("/{id}")
fun show(id: Int) -> String {
    "user {id}"
}
```

```murmur
from server import Server
from http import Request
from users import users

app = Server(routers = [users])

print(app.test(Request.get("/users/3")).body)
```

```text output
user 3
```

A router that no server includes is a compile error.

## Streaming

A handler that gives a `Generator<String>` sends each text as soon as the generator makes it (HTTP chunked encoding), so a long answer starts at once:

```murmur
from server import Server
from http import Request

app = Server()

@app.get("/count", media_type = "text/plain")
fun count(to: Int = 3) -> Generator<String> {
    for number in 1..=to { "{number}\n" }
}

print(app.test(Request.get("/count")).body)
```

```text output
1
2
3

```

## Websockets

A websocket is a class annotated with `@app.websocket(path)`. Each connection has its own value of the class, its state, which starts with the fields' defaults. The server calls the class's methods as things happen, and each gives a `Reply`: the next state, and what to do.

| Method | When | If not written |
| --- | --- | --- |
| `on_open(...) -> Reply<C>` | the client asked to connect | the connection opens |
| `on_message(text: String) -> Reply<C>` | the client sent a message (required) | |
| `on_topic(topic: String, text: String) -> Reply<C>` | a message was published to a topic the connection joined | the text is sent to the client as it is |
| `on_close() -> Reply<C>` | the connection ended | nothing happens |

`Reply(state, send = [...], join = [...], leave = [...], publish = [...], close = false)` sends texts to this client, joins or leaves topics, publishes `Pair(topic, text)` messages to every connection that joined the topic, and closes the connection. Methods stay pure: the server does what the reply says.

```murmur check
from server import Server, Reply

app = Server()

@app.websocket("/chat")
class Chat {
    sent: Int = 0

    fun on_open() -> Reply<Chat> {
        Reply(self, send = ["welcome"], join = ["room"])
    }

    fun on_message(text: String) -> Reply<Chat> {
        Reply(self.with(sent = self.sent + 1), publish = [Pair("room", text)])
    }
}

app.serve(port = 8000)?
```

`on_open` takes parameters the way a route's handler does, read from the upgrade request: the path's `{name}` parts, query values, `Header<T>` and `Cookie<T>`, and `depends(function)` (it has no body). When a value is missing or wrong, when a dependency fails, or when `on_open` itself fails (`-> Reply<C> ! E`, with `E` having `status`), the connection is refused with that answer, a 401 or a 422 for example, and never opens:

```murmur check
from server import Server, Reply, Header, depends

app = Server()

class Unauthorized {
    message: String

    fun status() -> Int {
        401
    }
}

fun member(token: Header<String>) -> String ! Unauthorized {
    if token == "ada-token" { "ada" } else { fail Unauthorized("unknown token") }
}

@app.websocket("/rooms/{room}")
class Room {
    name: String = ""

    fun on_open(room: String, who: String = depends(member)) -> Reply<Room> {
        Reply(self.with(name = who), send = ["{who} joined {room}"], join = [room])
    }

    fun on_message(text: String) -> Reply<Room> {
        Reply(self, send = ["{self.name}: {text}"])
    }
}

app.serve(port = 8000)?
```

An HTTP handler publishes to a topic with `app.publish(topic, text)` (or `publish(topic, text)`); since handlers are atomic, the message goes out only once the handler succeeded.

## Serving

`app.serve(port = 8000, host = "127.0.0.1", tls = none)` answers requests until the program gets Ctrl-C (SIGINT) or SIGTERM, then waits up to 10 seconds for the requests already started, closes websockets, and returns. It fails at once with `ServerError` when it cannot listen (the port is taken) or read the TLS files. `port = 0` picks a free port. It prints where it listens and one line per request on standard error:

```text
server: listening on http://127.0.0.1:8000 (Ctrl-C to stop)
server: 127.0.0.1 GET /items/1 200 0.2 ms
```

`host = "0.0.0.0"` listens on every network interface. [Deploying a web app](../deployment.md) shows how to read these settings from the environment, run the app in a container and behind a proxy, and stop it cleanly. For HTTPS, give the certificate chain and the private key as PEM files: `tls = Tls("cert.pem", "key.pem")`.

Each connection is answered on a thread of its own; HTTP/1.1 connections are kept alive between requests, and requests may be pipelined. Request bodies may be up to 32 MB, and websocket messages up to 16 MB.

The folders given in `files` are served as they are: `Server(files = Map("/assets" -> "public"))` answers `/assets/app.css` with `public/app.css` (a folder's `index.html` for the folder itself), with a content type from the file's extension. A path that would leave the folder (`..`) is never served. Paths that are not files go to the routes.

## API docs

`/openapi.json` is the API's OpenAPI 3.1 document, written by the compiler from the routes: paths, parameters, bodies and answers, with each class as a schema. `/docs` shows it with Swagger UI, which the browser loads from a CDN. `Server(docs = false)` turns both off.

`mur openapi app.mur` prints the document without running anything, for client generators or to check it into a repository.

## Handlers are atomic

Each handler runs as an [atomic block](../tutorial.md#atomic-blocks): when it fails or panics, its database changes are rolled back, the files it wrote are left as they were, what it printed is dropped and its publishes are not sent. When it succeeds, all of them happen. `atomic = false` on the route turns this off, for a handler that should keep what it did before failing, or that uses two databases (an atomic group may touch only one).

Requests run at the same time, each on its own thread; inside one request, the handler's statements run in order. Two requests that write the same file take turns, in the order they arrived: the later one waits for the earlier one to finish, so an `append_file` from each is never lost. When the earlier request comes second to a file the later one already wrote, the later one gives way: it is undone and runs again. Databases order the requests' writes to a table with their own transactions.

## Testing

`app.test(request)` answers one `http.Request` without a network: the middleware, the routes and the 422 checks all run, and it gives the `http.Response`. The request's `url` is the path with its query: `Request.get("/items?page=2")`. Every example above uses it.
