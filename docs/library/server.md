# Web servers

`from server import Server, Router, Header, Cookie, Query, Form, Upload, Image, megabytes, kilobytes, depends, Invalid, Reply, Tls, publish, ServerError`

`from server import Every, Daily, Weekly, Monthly, FailedJob`

`from server import SignIn, SignOut, SignedIn, Bearer, Basic, sessions, memory_store, SessionStore, cors, rate_limit, security_headers, compress, client_address, Limit, LimitReached`

`from server import FormProblems, page_response, redirect`

The `server` module builds web APIs in the style of FastAPI: a handler is an ordinary function, annotated with its method and path; its parameters say what it reads from the request, and its return type says what it answers. The compiler gathers the routes, writes the code that reads and checks each request, and describes the API in an OpenAPI document. The server itself is native, built into `dst`: HTTP/1.1, HTTPS, static files, streamed answers and websockets.

```destrier
from server import Server
from validation import Invalid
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

print(app.test(Request.get("/items/1")).text()!)
print(app.test(Request.get("/items/7")).status)
print(app.test(Request.post("/items", "\{\"name\": \"desk\", \"price\": -3.0}")).text()!)
```

```text output
{"name":"lamp","price":25}
404
{"detail":[{"location":"body","field":"price","message":"a price cannot be negative"}]}
```

To serve it, end the program with `app.serve(port = 8000)!` and open `http://127.0.0.1:8000/docs`.

## Apps and routes

An app is declared once, at the top level of a file: `app = Server(...)`. Its settings, all optional:

| Setting | Type | Default | What it does |
| --- | --- | --- | --- |
| `title`, `version`, `description` | `String` | `"Destrier API"`, `"0.1.0"`, `""` | Shown in the API docs |
| `files` | `Map<String, String>` | none | Folders served as they are, by path: `Map("/assets" -> "public")` |
| `cache_control` | `Map<String, String>` | none | How long browsers and caches keep served files without asking, by path (see [Files, caches and compression](#files-caches-and-compression)) |
| `docs` | `Bool` | `true` | Whether `/openapi.json` and `/docs` are served |
| `routers` | list of routers | none | The routers whose routes the app serves (see [Routers](#routers)) |
| `middleware` | list of middleware | none | Middleware around every request, such as `[cors(), sessions(...)]` (see [Ready-made middleware](#ready-made-middleware)) |
| `body_limit` | `Int` | `33554432` (32 MB) | The largest request body taken, in bytes: a larger one gets a 413 |
| `upload_limit` | `Int` | `10485760` (10 MB) | The largest file a form takes, in bytes: a larger one is a 422 for its field (see [Limits](#limits)) |
| `image_pixels` | `Int` | `40000000` | The most pixels of an `Image` a form takes (see [Limits](#limits)) |
| `media` | `storage.Media?` | `Folder("media")` | Where `upload.store(...)` saves files, served at `/media/`: a `Folder(path)` or an S3-compatible `Bucket` (see [Storing files](#storing-files) and [Files in a bucket](#files-in-a-bucket)); `none` keeps no files |
| `translations` | `i18n.Translations?` | `none` | The catalogs `t: Translation` parameters read (see [Translations](i18n.md#on-a-server)) |
| `logger` | `log.Logger?` | `Logger(name = "server")` | Writes a line per request, and one when a handler panics (see [Logging](log.md#the-servers-lines)); `none` writes none |
| `jobs` | a database | none (memory) | The database [background jobs](#background-jobs) wait in, so that they survive restarts and processes share them (see [Jobs kept in a database](#jobs-kept-in-a-database)) |
| `job_workers` | `Int` | `4` | How many jobs run at the same time while serving |
| `trusted_proxies` | `Int` | `0` | How many proxies stand before the server, whose word on the client's address and scheme is taken (see [Behind a reverse proxy](../deployment.md#behind-a-reverse-proxy)) |
| `client_connections` | `Int` | `1000` | How many connections one public address (or IPv6 network) may have open at a time; 0 for no limit (see [What the server refuses](#what-the-server-refuses)) |
| `page_cache` | `Duration` | none | How long a `frontend`'s page rendered for one request answers the next ones for the same address and language: `Duration.of_seconds(10)` spares a server many people ask the same pages of. Personal pages are never kept |
| `personal_pages` | `Bool` | `false` | Whether the `frontend`'s pages are rendered for the person who is signed in (see [Ready-made HTML](browser.md#ready-made-html-for-search-engines)) |

The settings are read where the server starts, so they cannot use the file's other top-level bindings: write values, or call functions such as `environment("SECRET") ?? ""`.

A route is a function annotated with `@app.get(path)`, `@app.post`, `@app.put`, `@app.patch`, `@app.delete`, `@app.head` or `@app.options`. The compiler finds every route of the app, in every file of the program. After the path, a route takes these options, written as literals:

| Option | Default | What it does |
| --- | --- | --- |
| `status = 202` | 201 for `post`, 200 otherwise | The status of a successful answer |
| `media_type = "text/csv"` | from the return type | The `content-type` of a successful answer |
| `summary = "..."`, `tags = ["..."]` | none | Shown in the API docs |
| `limit = Limit(...)` | none | How often each person may call the route (see [Limits for a route](#limits-for-a-route)); any expression |
| `atomic = false` | `true` | Whether the handler is atomic (see [Handlers are atomic](#handlers-are-atomic)) |

Paths name their parameters in braces: `"/users/{id}/orders/{number}"`.

## What a handler reads

Each parameter of a handler is read from the request, by its name and its type:

| Parameter | Read from |
| --- | --- |
| named in the path (`id` in `/users/{id}`) | the path |
| `Int`, `Float`, `String`, `Bool`, a [`Uuid`](hashes-and-ids.md#uuids), or a `List` of them | the query: `?page=2`, `?tag=a&tag=b` |
| a class | the body, as JSON (decoded like `parse<T>`) |
| `Header<T>` | the header of that name, with `_` as `-`: `user_agent: Header<String>` reads `user-agent` |
| `Cookie<T>` | the cookie of that name |
| `Query<T>` | the query, to say so for a class or a list |
| `Form<T>` | the body, as an HTML form, read into a class (see [Forms and uploads](#forms-and-uploads)) |
| `SignedIn<T>` | who is signed in (see [Signing in](#signing-in)) |
| `Bearer` | the token of an `authorization: Bearer ...` header, as a `String` |
| `server.Basic` | the user name and password of HTTP basic authentication |
| `Language` | the request's language, as a `String`, picked by the `languages()` middleware (see [Translations](i18n.md#on-a-server)) |
| `Translation` | that language's `i18n.Catalog`, from the server's `translations` setting |
| `http.Request` | the whole request |
| `= depends(function)` | what `function` gives (see [Dependencies](#dependencies)) |

Inside the handler, `Header<String>` is a plain `String`. A parameter that is optional (`T?`) or has a default value may be missing; any other must be there. `Bool` reads `true`, `1`, `yes` and `on` (and their opposites), in any case.

When a parameter is missing or is not what its type says, the handler does not run and the answer is a 422 that lists every problem:

```destrier
from server import Server
from http import Request

app = Server()

@app.get("/search")
fun search(words: String, page: Int = 1, exact: Bool? = none) -> String {
    "{words} on page {page}"
}

print(app.test(Request.get("/search?words=lamp&page=2")).text()!)
print(app.test(Request.get("/search?page=two")).text()!)
```

```text output
lamp on page 2
{"detail":[{"location":"query","field":"words","message":"missing"},{"location":"query","field":"page","message":"\"two\" is not a whole number"}]}
```

Every problem of a JSON body is listed too, not only the first: `{"points": "many"}` for a class with `title: String` and `points: Int` gives one item for `title` and one for `points`.

A body class may also check itself with `fun validate() -> Self ! Invalid`, run once the body is decoded (`Invalid(message, field = "...")`). Its failure is a 422 too. `Invalid` belongs to the [`validation`](validation.md) module, which pages can import as well, so a class shared with a page checks itself the same way in the browser; `server` passes it on, so `from server import Invalid` is the same class.

A handler or a dependency may fail with `Invalid` as well, to refuse a value the types let through. It answers the same 422 list, placed where the parameter named by `field` is read from (or `location = "..."` says where; with no field, the location is `"request"`). A handler failing with a shape that `Invalid` fits, such as `type ApiError = { message: String  fun status() -> Int }`, answers an `Invalid` the same way:

```destrier
from server import Server, Invalid
from http import Request

app = Server()

@app.get("/items")
fun items(page: Int = 1) -> String ! Invalid {
    if page < 1 { fail Invalid("pages start at 1", field = "page") }
    "page {page}"
}

print(app.test(Request.get("/items?page=0")).text()!)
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
| `ui.PlainPage`, `ui.Ui<()>` | a page of widgets, as `text/html` (see [Pages of widgets](#pages-of-widgets)) |
| `http.Response` | exactly that response |
| `SignIn<T>`, `SignOut` | a sign-in or sign-out, for the session middleware (see [Signing in](#signing-in)) |

The status is 200, or 201 for `post`, or the route's `status` option.

A handler that can fail (`-> Item ! NotFound`) answers its failure as JSON too, with the status the failure's class gives with `fun status() -> Int`. A failure class without `status` is a compile error, so no failure reaches a client by accident. A handler that fails in several ways names a shape every failure class fits, `type ApiError = { message: String  fun status() -> Int }`; each failure is then sent as the fields the shape requires (`{"message": "..."}`). A failure of another type, such as a database's `SqlError`, is changed with `.map_failure(change)`, or by `!` itself when the handler's failure class has a static `fun from(error: SqlError) -> Unavailable` (see [Failures](../tutorial.md#failures-t--e)). In the API docs, a failure class whose `status` is a plain number is listed under that status, a shape stands for every class of the program that has its fields and methods, and the headers, queries and failures of a handler's dependencies are listed as the handler's own. A panic in a handler answers 500 and writes the panic through the server's `logger` (on standard error when it has none); the server goes on.

### Pages of widgets

A handler can answer a page made of [`ui`](ui.md) widgets. The server writes it as HTML, with its style sheet in it and no program, so it is whole when it arrives and works without scripts. Every text shows as text, whatever a visitor typed in it, and a link to a `javascript:` address goes nowhere:

```destrier
from server import Server
from ui import PlainPage, column, heading, text, link
from http import Request

app = Server()

@app.get("/gifts/{name}")
fun gift(name: String) -> PlainPage {
    PlainPage(
        column(gap = 12, padding = 24) {
            heading(name)
            text("Asked for by <b>Ann</b>")
            link("All gifts", to = "/gifts")
        },
        title = "{name} · Gifts",
    )
}

html = app.test(Request.get("/gifts/Teapot")).text()!
print(html.contains("<title>Teapot · Gifts</title>"))
print(html.contains("Asked for by &lt;b&gt;Ann&lt;/b&gt;"))
```

```text output
true
true
```

A `PlainPage` has the `view` and, all optional, its `title` (its first heading when left out), a `status`, the `theme` and `dark_theme` of an app, a `head` (its language, an icon, more tags) and `headers` for the answer, such as `Map("cache-control" -> "private, no-store")` for a page that is one person's. A handler returning widgets alone, `-> Ui<()>`, answers them in a page with nothing set. A handler that answers a page or something else returns a `Response`: `page_response(page, status = 200)` makes one of a page, and `redirect(to)` sends the browser elsewhere.

There is no program, so nothing in the page sends a message: a click handler, a dialog's `on_close` or a `drawing` does nothing. Links, menus and forms work. The fonts in a theme's `fonts` are not sent: serve their files and name them in a style sheet of the `head`.

`form(action)` holds the inputs sent to the server when a `button(..., submit = true)` in it is pressed, each under its `name`; `method = "get"` puts them in the address, for a search. `text_field`, `text_area`, `checkbox`, `switch`, `choice`, `select`, `slider` and `date_field` take a `name`; `file_field(name)` chooses files, and `hidden_field(name, value)` sends a value that is not shown. A handler reads them as a [form](#forms-and-uploads).

## Dependencies

What several handlers need, such as the signed-in user, is a function of its own, given as a parameter's default with `depends`. The server calls it first, reading its parameters from the request the same way, and passes what it gives. When it fails, its failure is the answer and the handler does not run:

```destrier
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

print(app.test(Request.get("/me").with_header("token", "secret")).text()!)
print(app.test(Request.get("/me").with_header("token", "guess")).status)
```

```text output
signed in as ada
401
```

## Middleware

A function annotated with `@app.middleware` runs around every request: it gets the request and the rest of the chain, `next`, and gives the response. Middleware runs in the order it is declared, the first outermost.

```destrier
from server import Server
from http import Request, Response

app = Server()

@app.middleware
fun tag(request: Request, next: (Request) -> Response) -> Response {
    response = next(request)
    response.with(headers = response.headers.with("x-served-by", "destrier"))
}

@app.get("/")
fun home() -> String {
    "home"
}

print(app.test(Request.get("/")).headers.get("x-served-by") ?? "none")
```

```text output
destrier
```

Middleware runs for files too: those of `files`, of the media folder and of the `frontend` page. `next` then gives the file's answer with its status and its headers, and an empty `body`, since a file is sent straight from the disk however large it is. A middleware may add headers, or answer something else in the file's place, such as a 403 to those who may not read it. The file follows an answer that keeps the status and the empty body; any other is sent as it is. `app.test` does not answer files.

## Forms and uploads

`Form<T>` reads the body as an HTML form into a class, the way a class parameter reads JSON. Both kinds of form work: `application/x-www-form-urlencoded`, what a plain `<form method="post">` sends, and `multipart/form-data`, which forms with files send. A field may be a `String`, an `Int`, a `Float`, a `Bool` (a checkbox: `true` when it is sent as `on`, `yes`, `1` or `true`, and `false` when it is not sent), a list of those (inputs sharing a name), an `Upload`, or optional. What does not fit is a 422, and `validate` runs as for JSON:

```destrier
from server import Server, Form
from http import Request

app = Server()

class Signup {
    email: String
    age: Int
    newsletter: Bool
    topics: List<String>
}

@app.post("/signup")
fun signup(form: Form<Signup>) -> String {
    "{form.email}, {form.age}, {form.newsletter}, {form.topics}"
}

fun post(body: String) -> String ! TextError {
    app.test(Request.post("/signup", body).with_header("content-type", "application/x-www-form-urlencoded")).text()!
}

print(post("email=ada%40example.com&age=36&newsletter=on&topics=math&topics=engines")!)
print(post("email=bo%40example.com&age=old")!)
```

```text output
ada@example.com, 36, true, ["math", "engines"]
{"detail":[{"location":"body","field":"age","message":"expected a whole number, found text"}]}
```

**A form shown again.** With `form: Form<Signup> ! FormProblems`, the handler runs whether the form fits or not, and shows it again with what is wrong and what was typed:

```destrier
from server import Server, Form, FormProblems, page_response, redirect
from http import Request, Response
from ui import PlainPage, column, form, text_field, button

app = Server()

class Signup {
    email: String
    age: Int
}

fun signup_page(problems: FormProblems = FormProblems([], Map())) -> PlainPage {
    PlainPage(
        form("/signup", gap = 12) {
            text_field(
                problems.value("email"),
                name = "email",
                label = "Email",
                error = problems.message("email"),
            )
            text_field(
                problems.value("age"),
                name = "age",
                label = "Age",
                error = problems.message("age"),
            )
            button("Sign up", submit = true)
        },
        title = "Sign up",
    )
}

@app.get("/signup")
fun ask() -> PlainPage {
    signup_page()
}

@app.post("/signup")
fun signup(given: Form<Signup> ! FormProblems) -> Response {
    match given {
        Failure(problems) => page_response(signup_page(problems), status = 422)
        fits => redirect("/welcome")
    }
}

sent = Request.post("/signup", "email=ada%40example.com&age=old")
    .with_header("content-type", "application/x-www-form-urlencoded")
again = app.test(sent)
print("{again.status} {again.text()!.contains("value=\"ada@example.com\"")}")
```

```text output
422 true
```

`FormProblems` has the `problems` in order and the `values` typed, by field (not the files). `message(field)` is what is wrong with a field and `value(field)` what was typed in it, each `""` when there is nothing. The messages are in English; `problem(field)` gives the problem itself, whose `code()` says what kind it is, for a message of your own or in another language: `"missing"`, `"whole_number"`, `"number"`, `"too_large"` (a file), `"not_an_image"`, `"too_many_pixels"`, or `"invalid"` for what `validate` said and anything else. The handler's other parameters are checked as always, and a handler that passes the failure on (`given!`) answers the usual 422.

An input for a number left empty counts as not sent: a missing field, or `none` for an optional one.

A file of a multipart form is an `Upload`: its `file_name` on the client, its `size` in bytes, the `path` of a temporary file that holds it, and what it is. What it is comes from its bytes, never from the file name or the media type the client sent, which anyone can fake: `kind` is `"png"`, `"jpeg"`, `"gif"`, `"webp"`, `"avif"`, `"heic"`, `"bmp"`, `"svg"`, `"pdf"`, `"zip"`, `"gz"`, `"mp4"`, `"mov"`, `"m4a"`, `"webm"`, `"mkv"`, `"mp3"`, `"wav"`, `"ogg"`, `"flac"` or `"txt"` (UTF-8 text), or `""` when the bytes are none of these, and `media_type` goes with it (`application/octet-stream` for `""`). The temporary file is deleted once the request is answered, so a handler that keeps the file stores it (below) or saves it with `upload.save(path)`, which copies its bytes as they are:

```destrier
from server import Server, Form, Upload
from http import Request

app = Server()

class Note {
    title: String
    file: Upload
}

@app.post("/notes")
fun add(form: Form<Note>) -> String {
    match form.file.save("note.txt") {
        Failure(_) => ()
        _ => ()
    }
    "{form.title}: {form.file.file_name}, {form.file.kind}, {form.file.media_type}, {form.file.size} bytes"
}

body = "--edge
content-disposition: form-data; name=\"title\"

Sunset
--edge
content-disposition: form-data; name=\"file\"; filename=\"sunset.png\"
content-type: image/png

not really a picture
--edge--
"
answer = app.test(Request.post("/notes", body).with_header("content-type", "multipart/form-data; boundary=edge"))
print(answer.text()!)
```

```text output
Sunset: sunset.png, txt, text/plain, 20 bytes
```

### Images

A field of the class `Image` takes only a picture: a PNG, JPEG, GIF, WebP or AVIF file, as its bytes say. Anything else, an SVG included (it can hold scripts), is a 422 for that field. An `Image` has what an `Upload` has, and its `width` and `height` in pixels, read from the file's header without decoding it:

```destrier
from server import Server, Form, Image
from http import Request

app = Server()

class Post {
    photo: Image
}

@app.post("/posts")
fun add(form: Form<Post>) -> String {
    "{form.photo.kind}, {form.photo.width} × {form.photo.height}"
}

fun post(file: String) -> String ! TextError {
    body = "--edge
content-disposition: form-data; name=\"photo\"; filename=\"photo.gif\"

{file}
--edge--
"
    app.test(Request.post("/posts", body).with_header("content-type", "multipart/form-data; boundary=edge")).text()!
}

print(post("GIF89a \t \t")!)
print(post("<svg onload=\"alert(1)\"></svg>")!)
```

```text output
gif, 2336 × 2336
{"detail":[{"location":"body","field":"photo","message":"expected an image (PNG, JPEG, GIF, WebP or AVIF), found svg"}]}
```

To keep a smaller copy, such as a thumbnail, read the upload's bytes and give them to the [`images`](images.md) module: `cover(read_bytes(form.photo.path)!, 200, 200)!` is a 200 × 200 picture of its middle, `fit(..., 1600, 1600)!` one no larger than 1600 pixels a side. PNG, JPEG, WebP and GIF uploads can be resized; `form.photo.only(["png", "jpeg", "webp", "gif"])!` refuses the others first.

### Limits

Every file of a form is checked before the handler runs, against two settings of the server:

| Setting | Default | |
|---|---|---|
| `upload_limit` | `megabytes(10)` | the largest file a form takes, in bytes |
| `image_pixels` | `40000000` | the most pixels (width × height) of an `Image`: a small file can claim a huge picture, made to fill the memory of whatever opens it |

A file over either is a 422 for its field, listed with the form's other problems: `"the file is larger than 10 MB"`, `"the image is larger than 40000000 pixels (20000 × 20000)"`. `megabytes(n)` and `kilobytes(n)` give sizes in bytes. Uploads also count toward the server's `body_limit`, which is checked first, for the whole body.

A class's `validate` can ask for less, field by field, with two methods that give the file back or an `Invalid` naming its field:

- `only(kinds)`: the file is one of these kinds, `self.file.only(["pdf", "zip"])?`
- `limit(...)`: at most `max_size` bytes, and for an `Image` also `min_width`, `max_width`, `min_height`, `max_height` in pixels, each optional

```destrier
from server import Server, Form, Upload, Image, Invalid, megabytes
from http import Request

app = Server(upload_limit = megabytes(20))

class Application {
    resume: Upload
    portrait: Image

    fun validate() -> Application ! Invalid {
        self.resume.only(["pdf"])!.limit(max_size = megabytes(5))!
        self.portrait.only(["png", "jpeg"])!.limit(max_width = 2000)!
        self
    }
}

@app.post("/apply")
fun apply(form: Form<Application>) -> String {
    "thanks"
}

body = "--edge
content-disposition: form-data; name=\"resume\"; filename=\"resume.pdf\"

%PDF-1.7 a resume
--edge
content-disposition: form-data; name=\"portrait\"; filename=\"me.gif\"

GIF89a \t \t
--edge--
"
print(app.test(Request.post("/apply", body).with_header("content-type", "multipart/form-data; boundary=edge")).text()!)
```

```text output
{"detail":[{"location":"body","field":"portrait","message":"expected a png or jpeg file, found gif"}]}
```

### Storing files

`upload.store(folder)` keeps a file in the server's media folder: in `folder` inside it, under a new random name with the extension of its kind, never the client's name (`photos/k3Zq...Xw.png`). It gives that path, to keep in the database, and the server serves the file at `/media/` and that path. The media folder is the setting `media`, `Folder("media")` by default (`Folder` comes from the [`storage` module](storage.md)), relative to the folder the server runs in; `media = none` turns it off. A `folder` that leaves the media folder (`..`, an absolute path) is a `FileError`.

```destrier
from server import Server, Form, Image
from http import Request
from storage import Folder

app = Server(media = Folder("uploads"))

class Post {
    photo: Image
}

@app.post("/posts")
fun add(form: Form<Post>) -> String {
    stored = match form.photo.store("photos") {
        Failure(_) => panic("could not store the photo")
        succeeded => succeeded
    }
    if stored.starts_with("photos/") && stored.ends_with(".gif") { "stored" } else { stored }
}

body = "--edge
content-disposition: form-data; name=\"photo\"; filename=\"../../etc/cron.d/x\"

GIF89a \t \t
--edge--
"
print(app.test(Request.post("/posts", body).with_header("content-type", "multipart/form-data; boundary=edge")).text()!)
```

```text output
stored
```

Files are stored as they were sent, metadata (a photo's GPS position, say) included. Served files have `x-content-type-options: nosniff`, so a browser takes a file for what its extension says, and an SVG file (one that `only(["svg"])` let through) is served with a content security policy that runs no script in it. `upload.safe_name()` gives the client's file name cut to letters, digits, `.`, `-` and `_`, with no folders and no leading dot, to show or to offer as a download name.

In the API docs, an `Image` field is a binary string with the media type `image/*`.

### Files in a bucket

A platform that starts each deploy on a fresh disk (Railway, Fly.io, Cloud Run, Kubernetes without a volume) loses the media folder at the next deploy, and two instances of a server cannot share one. Given a `Bucket` instead of a `Folder`, `media` keeps the files in an S3-compatible bucket (AWS S3, Cloudflare R2, Railway buckets, MinIO; see [Buckets](storage.md)):

```destrier check
from server import Server, Form, Image
from storage import Bucket, Folder

app = Server(media = Bucket.from_environment() ?? Folder("media"))

class Post {
    photo: Image
}

@app.post("/posts")
fun add(form: Form<Post>) -> String {
    match form.photo.store("photos") {
        Failure(error) => panic("could not store the photo: {error.message}")
        stored => stored
    }
}
```

With a bucket, nothing else changes:

- `upload.store(folder)` puts the file in the bucket under the same path it would have in the folder (`photos/k3Zq...Xw.png`, after the bucket's `folder` if it has one), with its media type, and gives that path. A request the bucket refuses is a `FileError` with its message.
- `/media/<path>` answers the file from the bucket, through the server: with its type, its `etag`, `x-content-type-options: nosniff`, and a 304 when the browser's `If-None-Match` is still its tag. Missing files are 404s; a bucket that cannot be read gives a 502. Buckets can stay private (Railway's always are), and links stay on the site.
- With `public_url = "https://photos.example.com"` on the bucket, `/media/<path>` sends the browser there instead, and no file goes through the server. `media_url(media, path)`, from [`storage`](storage.md#a-servers-media), gives that address, to write in a page and spare the redirect.
- With `media_links = Duration.of_minutes(10)` on a private bucket, `/media/<path>` sends the browser to a `signed_url` that lasts that long, which it keeps for half that time.
- `cache_control = Map("/media" -> "public, max-age=31536000, immutable")` on the server lets browsers keep the files without asking again. It is safe: a stored file has a random name and never changes. The files are stored with it too, for the bucket to answer from its own address. Without it, browsers ask each time.
- The [admin](admin.md)'s file and picture columns store through `store`, so they go to the bucket too.
- The paths kept in the database are the same, so a site moves from a folder to a bucket by copying the folder's files into the bucket (`aws s3 sync media/ s3://<bucket>/ --endpoint-url ...`, `rclone copy`, `mc mirror`).

`Bucket.from_environment()` gives `none` where `ENDPOINT` is not set, so with `?? Folder("media")` the same program keeps files in the media folder on a laptop and in the bucket where the platform sets the bucket's variables. On Railway, add the bucket's `ENDPOINT`, `BUCKET`, `ACCESS_KEY_ID`, `SECRET_ACCESS_KEY` and `REGION` to the service's variables as references.

Files answered from a bucket go through the server's memory whole; for files of hundreds of megabytes, use `public_url` or `media_links`.

## Signing in

`sessions(secret)` in the server's middleware remembers who is signed in between requests. Three things go with it:

- A handler answers `SignIn(value)` to sign someone in. `value` is what to remember: usually a user's id. The middleware puts it in the session cookie.
- A handler answers `SignOut()` to sign out: the cookie is cleared.
- A parameter `SignedIn<T>` reads who is signed in. A request from nobody gets a 401 and the handler does not run; `SignedIn<T>?` gives `none` instead.

Handlers stay plain functions: they say what should happen, and the middleware does it. Everything else a session might hold, such as a cart, belongs in the database, keyed by the user.

```destrier
from server import Server, Form, SignIn, SignOut, SignedIn, sessions
from security import hash_password, verify_password
from http import Request

app = Server(middleware = [sessions("a secret of thirty-two characters!")])

class Login {
    email: String
    password: String
}

class Unauthorized {
    message: String

    fun status() -> Int {
        401
    }
}

@app.post("/login")
fun login(form: Form<Login>) -> SignIn<Int> ! Unauthorized {
    // A real app finds the user and its stored hash in its database.
    stored = hash_password("open sesame")
    if verify_password(form.password, stored) && form.email == "ada@example.com" {
        SignIn(7)
    } else {
        fail Unauthorized("wrong email or password")
    }
}

@app.get("/me")
fun me(user_id: SignedIn<Int>) -> String {
    "signed in as user {user_id}"
}

@app.post("/logout")
fun logout() -> SignOut {
    SignOut()
}

form = "email=ada%40example.com&password=open+sesame"
signed = app.test(Request.post("/login", form).with_header("content-type", "application/x-www-form-urlencoded"))
print(signed.status)
set_cookie = signed.headers.get("set-cookie") ?? ""
session = set_cookie.slice(0, set_cookie.index_of(";") ?? 0)
print(app.test(Request.get("/me").with_header("cookie", session)).text()!)
print(app.test(Request.get("/me")).status)
```

```text output
204
signed in as user 7
401
```

`SignIn` takes `redirect = "/home"` to send the browser on with a 303 (a sign-in form wants that), and `token = true` to also answer a bearer token for API clients, as `{"access_token": "...", "token_type": "bearer", "expires_in": 1209600}`. `SignedIn<T>` accepts that token in an `authorization: Bearer ...` header as well as the cookie, so one handler serves browsers and API clients. `SignOut(redirect = "/")` redirects too. `SignIn(id, end_others = true)`, for when a password has changed, ends the person's other sessions, and `SignOut(everywhere = true)` ends them all; both need a `store` (below).

`sessions` takes:

| Setting | Default | What it does |
| --- | --- | --- |
| `secret` | (required) | Seals the sessions; at least 32 characters. Keep it out of the code: `environment("SESSION_SECRET") ?? ""` |
| `max_age` | 14 days | How long a sign-in lasts |
| `cookie` | `"session"` | The cookie's name |
| `store` | none | Where sessions live, when not in the cookie (see below) |
| `secure` | over HTTPS | Whether the cookie is sent over HTTPS only |

By default the signed-in value is sealed into the cookie itself, encrypted and signed with the secret (see [sealed tokens](security.md#sealed-tokens)): the server keeps nothing, and several server processes share sessions as long as they share the secret. A sealed cookie stays valid until it expires, even after `SignOut` (the browser forgets it, but a copy would still work). With a `store`, the cookie holds only a random id, the value stays on the server, and signing out forgets it at once. `memory_store()` keeps sessions in the server's memory: lost when it stops, and not shared between processes. A `SessionStore` is made of a few functions, so one over a database table is short. The last, `forget_all`, forgets the sessions of one value (a person's); it may be left out by a server that never ends them all:

```destrier check
from server import Server, SessionStore, sessions
from sql import sqlite
from system import environment
from time import now

database Sessions on sqlite("sessions.db") {
    table Session {
        token: String unique
        value: String
        expires: Int
    }
}

fun load(token: String) -> String? {
    found = match Session.filter(Session.token == token && Session.expires > now().unix_seconds()).first() {
        Failure(_) => none
        succeeded => succeeded
    }
    found? { found.value } else { none }
}

fun save(token: String, value: String, expires: Int) {
    match Session.create(token, value, expires) {
        Failure(_) => panic("cannot save the session")
        succeeded => succeeded
    }
}

fun forget(token: String) {
    match Session.filter(Session.token == token).delete() {
        Failure(_) => panic("cannot forget the session")
        succeeded => succeeded
    }
}

fun forget_all(value: String) {
    match Session.filter(Session.value == value).delete() {
        Failure(_) => panic("cannot forget the sessions")
        succeeded => succeeded
    }
}

fun kept() -> SessionStore {
    SessionStore(load, save, forget, forget_all)
}

app = Server(middleware = [sessions(environment("SESSION_SECRET") ?? "", store = kept())])
```

The session cookie is `HttpOnly` (the page's scripts cannot read it) and `SameSite=Lax`. A request that changes something (any method but GET, HEAD and OPTIONS), signed in by its cookie, must come from the server's own site: when the browser's `origin` header names another site, the answer is a 403. Together they stop cross-site request forgery without tokens in forms. Requests signed in with a bearer token are not checked, since browsers never add one by themselves.

### Bearer tokens and basic authentication

Without sessions, a handler can read credentials itself. `token: Bearer` is the token of an `authorization: Bearer ...` header, and `credentials: Basic` the user name and password of HTTP basic authentication. A request without them gets a 401 that says what is expected (`www-authenticate`), which makes browsers ask for a user name and password for `Basic`. `Bearer?` and `Basic?` give `none` instead. They work in dependencies too, which is where checking them usually goes:

```destrier
from server import Server, Basic, depends
from security import same_text
from http import Request

app = Server()

class Forbidden {
    message: String

    fun status() -> Int {
        403
    }
}

fun admin(credentials: Basic) -> String ! Forbidden {
    if credentials.username == "admin" && same_text(credentials.password, "open sesame") {
        credentials.username
    } else {
        fail Forbidden("wrong user name or password")
    }
}

@app.get("/stats")
fun stats(user: String = depends(admin)) -> String {
    "stats for {user}"
}

print(app.test(Request.get("/stats").with_header("authorization", "Basic YWRtaW46b3BlbiBzZXNhbWU=")).text()!)
answer = app.test(Request.get("/stats"))
print("{answer.status} {answer.headers.get("www-authenticate") ?? ""}")
```

```text output
stats for admin
401 Basic realm="api", charset="UTF-8"
```

The [authentication](authentication.md) module has what comes next: a new password by mail, confirming an address, and signing in with a second step. The [security](security.md) module hashes passwords, makes random tokens (for API keys) and reads JSON Web Tokens. The [oauth](oauth.md) module signs people in with Google, GitHub or any OpenID Connect provider.

## Cookies

A handler that sets other cookies answers a `Response` with `with_cookie(name, value)`, which takes `max_age`, `path`, `http_only` (true), `secure` (false) and `same_site` (`"Lax"`). A response may set several; in `app.test`, their `set-cookie` lines are joined by newlines. `Cookie<T>` parameters read them back.

## Ready-made middleware

The server's `middleware` setting takes a list of middleware, which runs around every request in order, the first outermost, before the functions annotated with `@app.middleware`. The module has five: the four below, and `languages()`, which picks each request's language (see [Translations](i18n.md#on-a-server)).

```destrier check
from server import Server, sessions, cors, rate_limit, security_headers
from system import environment
from time import Duration

app = Server(
    middleware = [
        cors(origins = ["https://shop.example"], credentials = true),
        security_headers(),
        rate_limit(100, per = Duration.of_minutes(1)),
        sessions(environment("SESSION_SECRET") ?? ""),
    ],
)
```

**`cors(...)`** lets pages of other sites call the API from a browser (cross-origin resource sharing). It answers browsers' preflight `OPTIONS` requests itself, and adds `access-control-allow-origin` to the answers of the sites it allows. With `credentials = true`, `origins` has to name the sites: with `"*"` any site could act for the people signed in, so the program panics as it starts.

| Setting | Default |
| --- | --- |
| `origins` | `["*"]`: every site |
| `methods` | `["GET", "POST", "PUT", "PATCH", "DELETE"]` |
| `headers` | `["content-type", "authorization"]`: the request headers pages may send |
| `credentials` | `false`: whether pages may send cookies; then `origins` names the sites |
| `expose` | `[]`: the answer headers pages may read |
| `max_age` | 10 minutes: how long browsers keep a preflight's answer |

**`rate_limit(requests, per = duration)`** lets each client make at most `requests` requests per `duration`; the allowance comes back gradually over that time. A request over it gets a 429 with `retry-after`, in seconds, and every answer says what is left in `ratelimit-limit`, `ratelimit-remaining` and `ratelimit-reset`. Clients are told apart by their address, or for IPv6 by their network (the first 64 bits), since each client has the other half to itself and could come from another address each time; `client_network(request)` gives it. `key = function`, a `(Request) -> String`, counts by something else, such as an API key. Counts are kept in the server's memory. Files count as requests, so opening a page counts once for each of its files. Several `rate_limit`s may be listed, such as a burst limit and an hourly one.

```destrier
from server import Server, rate_limit
from http import Request
from time import Duration

app = Server(middleware = [rate_limit(2, per = Duration.of_minutes(1))])

@app.get("/")
fun home() -> String {
    "home"
}

for _ in 1..=3 {
    answer = app.test(Request.get("/"))
    print("{answer.status} {answer.headers.get("ratelimit-remaining") ?? ""}")
}
```

```text output
200 1
200 0
429 0
```

The client's address is that of the connection: behind a proxy, set [`trusted_proxies`](../deployment.md#behind-a-reverse-proxy), or everyone shares one count.

### Limits for a route

`limit = Limit(requests, per = duration)` on a route counts each person's requests to that route alone, before its handler runs: who is signed in (with `sessions`), else the client's address. One over it gets a 429 with `retry-after`.

```destrier
from server import Server, Limit, LimitReached
from http import Request
from time import Duration

app = Server()

fun invitations() -> Limit {
    Limit(20, per = Duration.of_hours(24), name = "invitations")
}

@app.post("/sign-in", limit = Limit(5, per = Duration.of_minutes(1)))
fun sign_in() -> String {
    "welcome"
}

class Guests {
    addresses: List<String>
}

// Each address invited counts, not each request.
@app.post("/invite")
fun invite(request: Request, guests: Guests) -> String ! LimitReached {
    left = invitations().take(request, amount = guests.addresses.length())!
    "{left} left today"
}

for _ in 1..=6 {
    print("{app.test(Request.post("/sign-in", "")).status}")
}
print(app.test(Request.post("/invite", "\{\"addresses\": [\"ann@example.com\", \"bo@example.com\"]}")).text()!)
```

```text output
201
201
201
201
201
429
18 left today
```

| Setting | Default |
| --- | --- |
| `name` | The route's method and path: limits of the same `name` share their counts, on several routes or in a handler |
| `key` | `who_asks` (who is signed in, else the client's network): a `(Request) -> String` counts by something else |
| `refused` | none: a `(Request) -> Response` answers a request over the limit in place of the JSON one, with a page or a `redirect` |
| `count` | none: a `(String, Int, Duration) -> Int` that keeps the counts elsewhere |

In a handler, `limit.take(request, amount = 1)` counts and gives how many are left, or fails with `LimitReached`, counting nothing; `limit.left(request)` looks without counting.

**Several servers.** Counts are in the server's memory, so each server counts alone. `count`, which `rate_limit` takes too, keeps them where all can see them: it adds the number to a key's count and gives the new count, and the key may be forgotten after the duration. The allowance then comes back all at once as each period ends. With [Redis](redis.md):

```destrier check
from server import Server, rate_limit
from redis import redis
from system import environment
from time import Duration

database Shared on redis(environment("REDIS_URL") ?? "redis://localhost:6379") {
    counter Asked(key: String)
}

fun counted(key: String, amount: Int, per: Duration) -> Int {
    // (Without Redis, nobody is refused.)
    count = match Asked(key).add(step = amount) {
        Failure(_) => 0
        added => added
    }
    // The first of a period: nothing of it is needed once it is over.
    if count == amount {
        match Shared.run(["PEXPIRE", "Asked:{key}", "{per.nanoseconds / 1000000}"]) {
            _ => ()
        }
    }
    count
}

app = Server(middleware = [rate_limit(100, per = Duration.of_minutes(1), count = counted)])
```

**`compress(minimum = 1024)`** compresses answers with gzip for the clients that take it, as every browser does. Only text, JSON and the like, of at least `minimum` bytes; pictures and archives already are compressed, streamed answers are left as they are, and files the server serves itself have their own compression. Put it first in the list, so that it sees what the others answered. Leave it out where an answer holds a secret beside text a stranger can choose: the compressed size could tell the secret.

**`security_headers(...)`** adds the headers that make browsers safer with the app's pages, unless the answer already has them: `x-content-type-options: nosniff`, `x-frame-options` (`frame = "DENY"`, or `"SAMEORIGIN"`), `referrer-policy` (`referrer = "strict-origin-when-cross-origin"`), `cross-origin-opener-policy: same-origin`, `content-security-policy` (`content_security_policy = "default-src 'self'"`, or `""` for none; never on `/docs`, which loads Swagger UI from a CDN; the default one is left out of files, because it would keep a page's WebAssembly program from starting: give one with `script-src 'self' 'wasm-unsafe-eval'` to have it there), and over HTTPS, `strict-transport-security` for `strict_transport` (365 days).

That last header makes browsers refuse plain HTTP for the app's name that long, and by default for every name under it: an app on `example.com` promises it for `other.example.com` too, whoever runs that. With `include_subdomains = false` it speaks for its own name alone. (A site is also held to what its parent domain promised.)

A page of the server holds small scripts that Destrier writes, to start its program and to keep the clicks made before. `security_headers` adds their hashes to the `script-src` of that page's policy, and those of the page's own `inline_script`s, the admin's too, so the policy needs no `'unsafe-inline'` for scripts and nothing to change when Destrier does. Widgets carry their styles in the page, which `style-src` has to allow:

```destrier
from server import Server, security_headers

app = Server(
    middleware = [
        security_headers(
            content_security_policy = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'",
            include_subdomains = false,
        ),
    ],
)
```

A policy whose `script-src` has `'unsafe-inline'` or `'none'` stays as written.

**`sessions(secret)`** is described in [Signing in](#signing-in), and **`oauth(providers, secret)`** in [Signing in with Google, GitHub and others](oauth.md).

A request's `client` is the address it came from, and its `attributes` hold what the server attaches to it: `"scheme"` (`"http"` or `"https"`) and, behind `sessions`, `"signed_in"`. A middleware reads the request's query values with `query_values(request)` (a `Map<String, List<String>>`) and its cookies with `request_cookies(request)` (a `Map<String, String>`), both from `server`. Its `url` is the path alone (`/users/3`), in `app.test` as over the network.

Middleware runs for a websocket's upgrade request too, before `on_open`: a middleware's own answer refuses the connection.

## Routers

Routes in other files attach to a router, which a server then includes. A router takes `prefix` and `tags`, added to each of its routes:

```destrier file=users.dst
from server import Router

users = Router(prefix = "/users", tags = ["users"])

@users.get("/{id}")
fun show(id: Int) -> String {
    "user {id}"
}
```

```destrier
from server import Server
from http import Request
from users import users

app = Server(routers = [users])

print(app.test(Request.get("/users/3")).text()!)
```

```text output
user 3
```

A router that no server includes is a compile error.

## Streaming

A handler that gives a `Generator<String>` sends each text as soon as the generator makes it (HTTP chunked encoding), so a long answer starts at once:

```destrier
from server import Server
from http import Request

app = Server()

@app.get("/count", media_type = "text/plain")
fun count(to: Int = 3) -> Generator<String> {
    for number in 1..=to { "{number}\n" }
}

print(app.test(Request.get("/count")).text()!)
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

`Reply(state, send = [...], join = [...], leave = [...], publish = [...], close = false)` sends texts to this client, joins or leaves topics, publishes `Pair(topic, text)` messages to every connection that joined the topic, and closes the connection. Methods stay pure: the server does what the reply says. Topics are joined and left before the texts are sent, so a client that has read a reply's texts (a welcome) gets every message published after that.

```destrier check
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

app.serve(port = 8000)!
```

`on_open` takes parameters the way a route's handler does, read from the upgrade request: the path's `{name}` parts, query values, `Header<T>`, `Cookie<T>`, `Bearer`, `Basic`, `SignedIn<T>` and `depends(function)` (it has no body or form). The upgrade request goes through the server's middleware first, like any request, so `SignedIn<T>` reads the session cookie or bearer token the way a route does, and a middleware may refuse the connection (`rate_limit` with a 429, for example). Another site's page cannot open a websocket with the user's session cookie: like a cross-site form post, it gets a 403. When a value is missing or wrong, when a dependency fails, or when `on_open` itself fails (`-> Reply<C> ! E`, with `E` having `status`), the connection is refused with that answer, a 401 or a 422 for example, and never opens:

```destrier check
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

app.serve(port = 8000)!
```

An HTTP handler publishes to a topic with `app.publish(topic, text)` (or `publish(topic, text)`); since handlers are atomic, the message goes out only once the handler succeeded.

## Background jobs

A handler answers as soon as it can; work that may take a while, or that should happen even when it fails at first (sending a mail, resizing a picture, calling another service), goes in a job. A job is a function annotated with `@app.job`. A handler queues it with `job.later(...)`, giving the function's arguments, and the job runs after the handler, on the server's job runners:

```destrier
from server import Server
from http import Request
from time import Duration

app = Server()

class Bounced {
    message: String

    fun to_string() -> String {
        self.message
    }
}

@app.job(retries = 2)
fun welcome(who: String, greeting: String = "Hello") -> () ! Bounced {
    if who.is_empty() { fail Bounced("no address") }
    print("{greeting}, {who}")
}

@app.post("/members")
fun join(who: String) -> String {
    welcome.later(who)
    welcome.after(Duration.of_days(7), who, greeting = "Still with us")
    "joined"
}

print(app.test(Request.post("/members?who=Ana", "")).text()!)
print(app.run_jobs())
```

```text output
joined
Hello, Ana
1
```

- **Queuing.** `job.later(arguments)` queues the job to run as soon as a runner is free; `job.after(delay, arguments)` once a `time.Duration` has passed. The arguments are those of the function, named or not, with its defaults. They are kept as JSON until the job runs, so each must be a type `json.to_json` writes: basic types, lists, maps, classes and enums of those, `Date` and `Instant`.
- **Only when the handler succeeds.** Handlers are atomic, so a job queued by a handler that then fails is never queued, like its database changes and its publishes. A job queued outside any atomic block is queued at once.
- **Each run is atomic.** A job runs in an atomic block, like a handler: when it fails or panics, its database changes, files and prints are undone. `@app.job(atomic = false)` turns this off.
- **Failures.** A job failing with `T ! E` runs again later: 10 seconds after its first run, then a minute, then 10 minutes, then every hour, `retries` times (3 unless the annotation says otherwise; `retries = 0` never runs it again). Each failure is printed on standard error with the failure's `to_string()` (or its class's name). After its last run, a job is **kept as failed**: `app.failed_jobs()` lists them, with their arguments and last failure.
- **Order.** Jobs due at the same time start in the order they were queued, but several run at the same time (`job_workers`, 4 unless `Server(job_workers = ...)` says otherwise). The server starts with one job runner and starts another when a runner takes a job and none is left waiting, up to `job_workers`, so a site that seldom has a job keeps one runner. Like requests, jobs that write the same file take turns.

`app.run_jobs()` runs the jobs that are due now, one after the other, until none is, and gives how many ran: for tests, and for programs that do not serve. `app.serve(...)` runs them by itself, from when it starts until it stops; when it stops, it lets the jobs that are running finish, for a while.

### Jobs kept in a database

Unless the server says otherwise, jobs wait in its memory: a job not yet run when the server stops (a restart, a new version deployed) is lost, and each process runs only the jobs it queued. `Server(jobs = Shop)` keeps them in a database of the program instead, in two tables the server adds to it, `ServerJob` and `ServerSchedule` (`dst migrations make` writes them like the program's own):

```destrier
from server import Server
from http import Request
from sql import sqlite, SqlError

database Shop on sqlite(":memory:") {
    table Member {
        name: String
    }
}

app = Server(jobs = Shop)

class Broken {
    message: String

    fun status() -> Int {
        500
    }
}

fun broken(error: SqlError) -> Broken {
    Broken(error.to_string())
}

@app.job
fun welcome(who: String) {
    print("welcome {who}")
}

@app.post("/members")
fun join(who: String) -> String ! Broken {
    Member.create(who).map_failure(broken)!
    welcome.later(who).map_failure(broken)!
    "joined"
}

print(app.test(Request.post("/members?who=Ana", "")).text()!)
print(app.run_jobs())
```

```text output
joined
welcome Ana
1
```

- A job is queued in the same transaction as the handler's own changes to the database: it is there exactly when they are. Queuing can fail like any statement, so `later` and `after` give `() ! SqlError` with a jobs database.
- Jobs survive restarts, and every process using the database shares them: each job is taken by one process, which runs it. A process that stops while running a job (a crash, a machine lost) leaves it taken; after 10 minutes another process takes it and runs it again. So a job may run more than once, but never zero times: write jobs whose second run does no harm.
- A failed job is a row of `ServerJob` with `failed` true and its last failure in `error`; set `failed` back to false (in the admin, or with an `update`) to give it another run.
- Since an atomic block may use only one database, a handler that queues jobs may change no other database.

## Schedules

A function annotated with `@app.schedule(when)` runs again and again while the server serves. It takes no parameters. `when` says when it runs, as a value:

| Schedule | Runs |
| --- | --- |
| `Every(days = 0, hours = 0, minutes = 0, seconds = 0)` | At each multiple of the period counted from 1970-01-01 00:00 UTC: `Every(minutes = 15)` at :00, :15, :30 and :45, whenever the server started |
| `Daily(hour = 0, minute = 0, zone = "UTC")` | Each day at that time |
| `Weekly(day, hour = 0, minute = 0, zone = "UTC")` | Each week on a `time.Weekday` |
| `Monthly(day = 1, hour = 0, minute = 0, zone = "UTC")` | Each month on that day; on its last day for months too short (`day = 31` in April) |

```destrier check
from server import Server, Every, Daily, Weekly
from time import Weekday

app = Server()

@app.schedule(Every(minutes = 5))
fun sweep() {
    print("removing expired sessions")
}

@app.schedule(Daily(hour = 3, zone = "Europe/Paris"))
fun backup() {
    print("backing up")
}

@app.schedule(Weekly(Weekday.Monday, hour = 9))
fun digest() {
    print("sending the weekly digest")
}

app.serve(port = 8000)!
```

- Zones are names of the system's zone database (`Europe/Paris`), read when a schedule works out its next run; a time skipped when the clocks go forward runs an hour later, and a time that happens twice runs once. An unknown zone, or an hour that does not exist, stops `app.serve` at once with a `ServerError`.
- Any class with `fun next(after: Instant) -> Instant ! TimeError` is a schedule too: it gives the first time after `after` it runs.
- Each run is atomic, like a job's (`@app.schedule(Every(hours = 1), atomic = false)` turns it off). A run that fails is printed on standard error and is not run again: the next one comes at the next time.
- A run missed while the server was stopped is not made up for: the next one is at the next time after it starts.
- With `Server(jobs = Shop)`, the processes that share the database share the schedules: each run happens in one of them only.

## Serving

`app.serve(port = 8000, host = "127.0.0.1", tls = none)` answers requests until the program gets Ctrl-C (SIGINT) or SIGTERM, then waits up to 10 seconds for the requests already started, closes websockets, and returns. It fails at once with `ServerError` when it cannot listen (the port is taken) or read the TLS files. `port = 0` picks a free port. It prints where it listens on standard error, and its `logger` writes one line per request (on standard output, unless the logger says otherwise; see [Logging](log.md#the-servers-lines)):

```text
server: listening on http://127.0.0.1:8000 (Ctrl-C to stop)
2026-12-16T18:15:00.123Z INFO    server: GET /items/1 status=200 milliseconds=0.2 client=127.0.0.1
```

`host = "0.0.0.0"` listens on every network interface. [Deploying a web app](../deployment.md) shows how to read these settings from the environment, run the app in a container and behind a proxy, and stop it cleanly. For HTTPS, give the certificate chain and the private key as PEM files: `tls = Tls("cert.pem", "key.pem")`.

Connections wait in an event loop (epoll on Linux, kqueue on macOS), so an open connection that sends nothing, or sends a request slowly, holds no thread; a request is answered on one of the server's threads once all of it has come. There is a thread per core, and when a handler waits (on a database, another service, a `sleep`) another thread stands in for it, so waiting handlers do not hold up the others. HTTP/1.1 connections are kept alive between requests, and requests may be pipelined. Request bodies may be up to `body_limit` bytes (32 MB unless the server says otherwise), and websocket messages up to 16 MB.

The folders given in `files` are served as they are: `Server(files = Map("/assets" -> "public"))` answers `/assets/app.css` with `public/app.css` (a folder's `index.html` for the folder itself), with a content type from the file's extension. A path that would leave the folder (`..`) is never served, and neither are hidden files (`.env`, `.git`), but for those of `.well-known`. Paths that are not files go to the routes.

### Files, caches and compression

The files of `files` and of the `frontend` page are answered the same way:

- **Unchanged files are not sent again.** Each answer has an `etag`, and a browser that asks with it (`If-None-Match`) gets a 304 with no body while the file is the same.
- **`cache-control`** is `no-cache` unless the server says otherwise: browsers keep the file, and ask each time whether it changed. `cache_control` gives another value by path, the longest path that fits being the one used: `Map("/assets" -> "public, max-age=31536000, immutable")` is for files whose names change with what they hold.
- **A part of a file may be asked for** (`Range: bytes=1000-1999`), which is how browsers seek in a video and go on with a download that stopped: the answer is a 206 with that part, or a 416 when the file is shorter. With `If-Range`, the whole file comes when it has changed since. A request for several parts gets the whole file.
- **Compressed files are sent to those who take them.** When `app.css.gz` is beside `app.css`, and is not older, a request with `Accept-Encoding: gzip` gets it, as `text/css` with `content-encoding: gzip`. The server compresses nothing itself, so a file without a `.gz` goes as it is. `dst build --target web` writes the `.gz` files of a page's program, script and HTML, and a server that builds its page in (`frontend`) holds them; `dst dev` does without them.

[Middleware](#middleware) runs for these files. A server without any sends them without running the program at all, which is faster.

### What the server refuses

A request that a proxy before the server and the server itself could read differently is answered with a 400 and its connection closed, never guessed at: a request hidden in another's body could otherwise pass the proxy unseen. That is a `content-length` given twice or beside `transfer-encoding`, a space before a header's colon, a header folded over two lines, a control character or a bare line break. Answers are held to the same: a line break inside a header's value never makes a second header.

| Limit | Value | Past it |
| --- | --- | --- |
| A request's line and headers | 64 KB, 200 headers | 431 |
| A body | `body_limit` | 413 |
| The parts of a form | 1000 | 413 |
| Connections of one public address | `client_connections` (1000) | closed at once |

Connections from addresses that are not public have no limit, since a proxy beside the server brings everyone's, and with `trusted_proxies` none has.

A form's files are written to disk when a handler first reads the form, so a request that no route takes, or that a middleware refuses, writes nothing.

## API docs

`/openapi.json` is the API's OpenAPI 3.1 document, written by the compiler from the routes: paths, parameters, bodies and answers, with each class as a schema. `/docs` shows it with Swagger UI, which the browser loads from a CDN: one exact version, whose files it checks against the hashes in the page. `Server(docs = false)` turns both off.

`dst openapi app.dst` prints the document without running anything, for client generators or to check it into a repository.

## Handlers are atomic

Each handler runs as an [atomic block](../tutorial.md#atomic-blocks): when it fails or panics, its database changes are rolled back, the files it wrote are left as they were, its writes to [stores](stores.md) are dropped, what it printed is dropped and its publishes are not sent. When it succeeds, all of them happen. `atomic = false` on the route turns this off, for a handler that should keep what it did before failing, or that uses two databases (an atomic group may touch only one).

Requests run at the same time, on the server's threads; inside one request, the handler's statements run in order. Two requests that write the same file take turns, in the order they arrived: the later one waits for the earlier one to finish, so an `append_file` from each is never lost. When the earlier request comes second to a file the later one already wrote, the later one gives way: it is undone and runs again. Databases order the requests' writes to a table with their own transactions.

State that requests share without a database (a cache, a counter) goes in a [store](stores.md): `store Visits: Int` at the top level, then `Visits.change(page, bump)` in a handler. A handler that read a key another request changed before it finished runs again, so no update is lost.

## Testing

`app.test(request)` answers one `http.Request` without a network: the middleware, the routes and the 422 checks all run, and it gives the `http.Response`. The request's `url` is the path with its query: `Request.get("/items?page=2")`. Every example above uses it.
