# HTTP

```destrier
from http import get, post, put, delete, send, Request, Response, HttpError
```

The `http` module makes web requests. Every request gives `Response ! HttpError`. A status of 400 or more is a failure too, and the error keeps the status and the body the server sent, so `!` stops at a 404 just as it does at a network error.

## Functions

| Function | Gives |
| --- | --- |
| `get(url)` | `Response ! HttpError` |
| `post(url, body)` | `Response ! HttpError` |
| `post_form(url, fields, files)` | `Response ! HttpError`, a form sent as a browser sends it (see [Forms and files](#forms-and-files)) |
| `put(url, body)` | `Response ! HttpError` |
| `delete(url)` | `Response ! HttpError` |
| `send(request)` | `Response ! HttpError`, for any method, headers and timeout |
| `stream(request)` | `Streamed ! HttpError`, the body read as it comes (see [Streaming](#streaming-bodies-read-as-they-come)) |
| `download(url, path)` | `Response ! HttpError`, the body written into a file |

Only `http://` and `https://` addresses are asked, redirects included: `file:///etc/passwd` is a failure. So is a method, an address or a header holding a line break or another control character, which could otherwise add a header, or a second request, from what a visitor typed.

The plain functions take optional `headers` and a `timeout` (30 seconds by default). Use `send` with a `Request` for anything else.

A `body` is text or bytes: any value with a `to_bytes()` method fits (the module's `Body` shape), so `post(url, "hello")` and `post(url, read_bytes("photo.jpg")!)` both work. What comes back is bytes: a response's `body` is [`Bytes`](text-lists-numbers.md#bytes), and its `text()` reads them as text.

```destrier network
from http import get
from json import parse

class Info {
    name: String
    summary: String
}

class Package {
    info: Info
}

page = get("https://pypi.org/pypi/requests/json")!
print(page.status)
print(page.header("Content-Type") ?? "unknown")
package = parse<Package>(page.text()!)!
print(package.info.name)
```

```text output
200
application/json
requests
```

A missing page is a failure that can be matched on:

```destrier network
from http import get

print(match get("https://pypi.org/pypi/no-such-package-for-destrier-docs/json") {
    Failure(error) => "failed with {error.status ?? 0}: {error.message}"
    page => "found it ({page.status})"
})
```

```text output
failed with 404: status 404
```

## `Request`

A `Request` describes a request for `send`. Start from one of its functions, then change what you need with `with_header` or `with`:

| Function or method | Gives | Notes |
| --- | --- | --- |
| `Request.get(url)`, `Request.head(url)`, `Request.delete(url)` | `Request` | No headers, an empty body, a 30 second timeout |
| `Request.post(url, body)`, `Request.put(url, body)`, `Request.patch(url, body)` | `Request` | The same, with a body |
| `Request.form(url, fields, files)` | `Request` | A form, sent with POST (see [Forms and files](#forms-and-files)) |
| `Request.options(url)` | `Request` | Like `get`, for the `OPTIONS` method |
| `with_header(name, value)` | `Request` | Adds or replaces one header |
| `with(timeout = ..., ...)` | `Request` | A copy with any fields changed, as for every class |

Its fields are `method: String` (sent in capitals), `url: String`, `headers: Map<String, String>`, `body: Bytes` and `timeout: Duration` (from the [`time` module](random-and-time.md#time)), 30 seconds unless given: `Request("OPTIONS", url, Map(), "".to_bytes())` is a whole request. The functions above take text or bytes for `body`; the class's own field holds bytes. On a server, `text()` gives a request's body as text (`String ! TextError`).

```destrier check
from http import send, Request
from time import Duration

request = Request.post("https://example.com/notes", "\{\"text\": \"hello\"}")
    .with_header("Content-Type", "application/json")
    .with_header("Authorization", "Bearer my-token")
    .with(timeout = Duration.of_seconds(5))
saved = send(request)!
print("{saved.status} {saved.reason}")
```

Three more fields limit what a request may do:

| Field | Default | What it does |
| --- | --- | --- |
| `public_only: Bool` | `false` | Connects to addresses of the public internet only |
| `redirects: Int` | `30` | The most redirects followed, one more being a failure; with 0 none is, and the answer is the redirect itself (302, with its `location` header) |
| `body_limit: Int?` | `none` | The largest body taken by `send`, in bytes: a larger one is a failure once that much has come, and the rest is not read. With `stream`, stop reading instead |

**Use `public_only` for every address that comes from a visitor.** A server can reach what its visitors cannot: programs on its own machine (`http://localhost:6379`), its private network (`http://10.0.0.5`), and the address where a cloud gives out its keys (`http://169.254.169.254`). Checking the address before the request is not enough, since a name can point elsewhere a moment later and a public page can redirect inside. With `public_only`, the address connected to is checked, IPv4 or IPv6, for the first request and for each redirect, and only `http` and `https` are followed. It goes straight there, not through a proxy set by the environment.

```destrier
from http import send, Request, Response, HttpError
from time import Duration

// The page at an address someone typed.
fun page_at(address: String) -> Response ! HttpError {
    request = Request.get(address).with(
        public_only = true,
        redirects = 5,
        body_limit = 2000000,
        timeout = Duration.of_seconds(5),
    )
    send(request)
}

match page_at("http://localhost:8000/admin") {
    Failure(error) => print("failed: {error.message}")
    page => print("{page.status}")
}
```

```text output
failed: the address is not a public one
```

## Forms and files

`post_form` sends what a browser sends for a form: the `fields`, a `Map<String, String>`, and the `files` chosen in it, each a `FormFile` with the name of its form field, its file name and its bytes. Both may be left out.

```destrier check
from http import post_form, FormFile
from files import read_bytes

sent = post_form(
    "https://example.com/posts",
    Map("title" -> "Holidays"),
    [
        FormFile("photo", "beach.jpg", read_bytes("beach.jpg")!),
        FormFile("notes", "notes.txt", "Sunny.".to_bytes()),
    ],
)!
print(sent.status)
```

A form without files goes out as `application/x-www-form-urlencoded`, and one with files as `multipart/form-data`, whose parts are kept in their order. Each file's media type is the one its name says, unless it has a `kind`: `FormFile("data", "export.bin", bytes, kind = "text/csv")`. `Request.form(url, fields, files)` is the same as a `Request`, for `send` or a [`Client`](#client-one-connection-for-many-requests).

## `Response`

`Response { status: Int, reason: String, headers: Map<String, String>, body: Bytes }`.

- `text()` gives the body as text: `String ! TextError`, a failure when the bytes are not UTF-8 (a picture, a zip). Use `body` itself for those: `write_file("logo.png", response.body)!`.
- `header(name)` gives a header's value (`String?`), finding it by its name in any case.
- Header names in `headers` are lowercase. A header sent twice has its values joined with `", "`.
- Bodies are bytes, both ways, kept as they are. Redirects are followed, and compressed answers are decompressed.
- `Response.of(status, reason, headers, body)` makes a response from text or bytes, for a server's handlers and middleware: `Response.of(404, "Not Found", Map(), "no such page")`. `Response(...)` itself takes `Bytes`.

```destrier check
from http import get
from files import write_file

logo = get("https://example.com/logo.png")!
write_file("logo.png", logo.body)!
print("{logo.body.length()} bytes, starting {logo.body.slice(0, 8).to_hex()}")
```

Before spec item 146, bodies were `String`: `dst fix` adds `.to_bytes()` where text is given to a `Response(...)` or `Request(...)`, and code that read `response.body` as text now reads `response.text()!`.

## `HttpError`

`HttpError { url: String, status: Int?, message: String, body: Bytes? }`, whose `to_string()` gives `url: message`.

- When the server answered with a status of 400 or more, `status` and `body` hold its answer and `message` is the status line, like `404 Not Found`, or `status 404` when the server sends no reason phrase (HTTP/2 never does).
- When no answer came (no connection, a bad URL, a timeout), `status` and `body` are `none` and `message` says what went wrong.

```destrier check
from http import post, HttpError

fun explain(error: HttpError) -> String ! TextError {
    status = error.status
    status? {
        "the server said {status}: {(error.body ?? "".to_bytes()).to_text()!}"
    } else {
        "no answer: {error.message}"
    }
}

print(match post("https://example.com/notes", "hello") {
    Failure(error) => explain(error)!
    response => "saved: {response.text()!}"
})
```

## Streaming: bodies read as they come

`get` and `send` give the response once its whole body has arrived. `stream(request)` gives it as soon as its status and headers arrive, with the body still coming: for server-sent events, APIs that send their answer bit by bit, or bodies too large to hold.

```destrier check
from http import stream, Request

answer = stream(Request.get("https://example.com/events"))!
print("{answer.status} {answer.header("content-type") ?? ""}")
for line in answer.lines() {
    print(line!)
}
```

The answer, a `Streamed`, has `url`, `status`, `reason`, `headers` and `header(name)` like a `Response`, and gives its body one of two ways, as a lazy [generator](text-lists-numbers.md#generators) to read once:

| Method | Gives | Each item |
| --- | --- | --- |
| `chunks()` | `Generator<Bytes ! HttpError>` | the bytes that arrived since the last item |
| `lines()` | `Generator<String ! HttpError>` | a line, without its `\n` or `\r\n` |

When the connection breaks before the end of the body, the last item is the failure, so `line!` in a `for` statement fails the function there; a line that is not UTF-8 is a failure too. `stream` itself fails like `send`: no answer, or a status of 400 or more, with the whole body in `HttpError.body`. The request's `timeout` is the longest wait for the connection, and then for each next piece of the body, so a stream may run for hours as long as something keeps coming. Leaving the body unread (the answer is dropped, or the loop returns early) stops the transfer. `Client` has `stream(request)` too, with its base and headers.

`download(url, path)` writes a body straight into a file as it arrives, without holding it in memory, and gives the response with an empty body. It takes `headers` and `timeout` like `get` (the timeout counted as for `stream`):

```destrier check
from http import download

saved = download("https://example.com/big.zip", "big.zip")!
print(saved.header("content-length") ?? "unknown size")
```

A page in the browser cannot stream: there `stream` and `download` fail.

## `Client`: one connection for many requests

The functions above open a connection for each request and close it after. A `Client` keeps its connections open from one request to the next, so a program talking to one server many times does not connect, nor shake hands for TLS, every time. Open it in a [`with` block](../tutorial.md#resources-with), which closes its connections when the block ends:

```destrier check
from http import Client

with api = Client.open("https://api.example.com", headers = Map("Accept" -> "application/json")) {
    users = api.get("/users")!
    api.post("/users", "\{\"name\": \"Ann\"}")!
    print(users.text()!)
}
```

`Client.open(base, headers, timeout)` takes, all optional: `base`, put before every URL that starts with `/` (a whole URL is used as it is); `headers` sent with every request (a request's own header of the same name wins); and the `timeout` of each request (30 seconds). The client has `get`, `head`, `post`, `put`, `patch`, `delete`, each with optional `headers`, and `send(request)`. Its requests are ordered like those of the functions (below); requests that run at the same time each use a connection of their own, kept for the requests after them.

## `WebSocket`: a connection both ways

A websocket stays open after it is made, and either side may send at any time: chat, live prices, a game's moves. `WebSocket.connect(url)` opens one (`ws://`, `wss://` with TLS, or `http://` and `https://`, which mean the same), and the socket sends texts and bytes and receives the server's messages one at a time. Open it in a [`with` block](../tutorial.md#resources-with), which closes it when the block ends:

```destrier check
from http import WebSocket, SocketMessage

with socket = WebSocket.connect("wss://example.com/chat", headers = Map("Authorization" -> "Bearer ada"))! {
    socket.send("hello")!
    for message in socket.messages() {
        match message {
            SocketMessage.Text { text } => print("text: {text}")
            SocketMessage.Binary { bytes } => print("{bytes.length()} bytes")
        }
    }
}
```

- `connect(url, headers, protocols, timeout)` takes, all optional: `headers` sent with the opening request (a token, cookies); `protocols`, the subprotocols the program speaks, the server's choice of them in `socket.protocol` (it must choose one of them, or none); and the `timeout` to open it (30 seconds). It fails with a `SocketError` when the server cannot be reached, answers anything but a websocket (`the server answered 403 Forbidden`), or the URL is not a websocket's.
- `send(text)` and `send_bytes(bytes)` send a message; they fail once the socket is closed.
- `receive()` waits for the next message, a `SocketMessage` (`Text { text }` or `Binary { bytes }`). It gives none once the server closed the socket normally (codes 1000, 1001 and 1005), and fails with the code and reason otherwise (1006 when the connection was lost).
- `messages()` gives the messages as they come, ending when the socket closes for any reason.
- `close(code = 1000, reason = "")` tells the server and waits for its answer, two seconds at most.

The socket answers the server's pings by itself, puts fragmented messages back together, and closes the connection (code 1009) on a message over 16 MB. `SocketError` has the `url`, the `code` and a `message`.

## Effects

Each URL, exactly as written and query included, is a target:

- Requests to the same URL keep their source order. `GET` and `HEAD` are reads, so they may overlap one another; other methods are writes, and wait for every earlier request to that URL, like writes to a file.
- Requests to different URLs run at the same time. Fetching ten pages one after the other in the source fetches them all at once.
- `get`, `post`, `put` and `delete` with a literal URL, or a name bound to one, have their target known when compiling. `send(request)` learns its URL only when it runs, so it waits for earlier requests that might share it.
- Websockets are ordered among themselves: what a program sends on its sockets goes in source order, and what it receives, from any of them, is read in source order too. Sending does not wait for receiving, so a loop over `messages()` and the sends after it run side by side; two sockets' receive loops run one after the other, not at the same time.
- Inside an [`atomic` block](../tutorial.md#atomic-blocks), requests happen right away, and a failed block does not undo them: the server has already seen them.

```destrier check
from http import get

// Both requests start at once; the prints still come out in this order.
first = get("https://example.com/a")!
second = get("https://example.com/b")!
print(first.body.length())
print(second.body.length())
```

Requests go through libcurl, which the program loads the first time it makes a request, so building a program needs neither curl's headers nor linking with it. On a machine without libcurl, requests fail with `libcurl is not installed`.
