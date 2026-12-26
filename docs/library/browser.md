# Pages in the browser

```destrier check
from ui import App, Ui, Step, Fetched, Location, Head, fetch, go, title, status, url_for
```

A program written with the [ui](ui.md) module's widgets runs in the browser when it is built with `dst build --target web`: it is compiled to WebAssembly and runs in the page, its widgets written as HTML elements with a generated stylesheet. This chapter is about what is particular to the web: building, commands such as `fetch`, the page's head, URLs and routes, status codes and redirects, and the HTML rendered ahead for search engines. The `browser` module gives these; the `ui` module passes them on, so a program imports everything from `ui`.

An app is built the way Elm builds pages:

- a **state**, any value (usually a class);
- a **view**, a pure function from the state to widgets;
- an **update**, a pure function from the state and a **message** (something that happened) to the next state.

Events on the page (a click, typing) send messages; the page calls `update`, then `view`, and changes only the parts of the page that differ. Nothing in the program changes the page directly, and nothing waits: work like fetching data is a **command** that `update` gives back, and its result comes back later as another message.

> Pages used to be written with the browser module's HTML elements (`div`, `h1`, `button`...) and `Page`. Widgets replace them, on every target, and the elements are no longer imported: `dst fix` rewrites such a page (see [From HTML elements to widgets](#from-html-elements-to-widgets)).

## A counter

```destrier
from ui import App, Ui, Step, column, row, heading, button

enum Msg {
    Increment
    Decrement
    Reset
}

class Counter {
    count: Int = 0
}

fun view(counter: Counter) -> Ui<Msg> {
    column(gap = 12, padding = 24) {
        heading("Count: {counter.count}")
        row(gap = 8) {
            button("-", on_click = Msg.Decrement)
            button("+", on_click = Msg.Increment)
            button("Reset", on_click = Msg.Reset)
        }
    }
}

fun update(counter: Counter, message: Msg) -> Step<Counter, Msg> {
    match message {
        Msg.Increment => Step(counter.with(count = counter.count + 1))
        Msg.Decrement => Step(counter.with(count = counter.count - 1))
        Msg.Reset => Step(Counter())
    }
}

print(App(Counter(), view, update).test().click("+").ui_text())
```

```text output
column
  heading 1 "Count: 1"
  row
    button [clickable]
      text "-"
    button [clickable]
      text "+"
    button [clickable]
      text "Reset"
```

Build it for the browser:

```text
$ dst build --target web counter.dst
built counter-web
$ ls counter-web
counter.wasm  index.html  destrier.js
```

The folder is the whole app: serve it with any static file server, or put it on any static host. While writing it, `dst dev --target web counter.dst` serves it at <http://127.0.0.1:8000/>, rebuilds it each time a file of the program is saved, and reloads the page (see [Commands](../tools/commands.md)). The same program run with `dst run counter.dst` opens a window instead (see [ui](ui.md#on-the-desktop)).

## Messages

Messages are usually an enum, so that `update` must handle every kind (a `match` that misses one does not compile). A message can carry values: `Typed { text: String }`. A variant with fields written without parentheses, `Msg.Typed`, is a function that makes one, which is what events that give a value take:

```destrier
from ui import App, Ui, Step, column, text, text_field

enum Msg {
    Typed { text: String }
}

class Form {
    name: String = ""
}

fun view(form: Form) -> Ui<Msg> {
    column {
        text_field(form.name, on_change = Msg.Typed, label = "Name")
        text("Hello, {form.name}")
    }
}

fun update(form: Form, message: Msg) -> Step<Form, Msg> {
    match message {
        Msg.Typed { text } => Step(form.with(name = text))
    }
}

page = App(Form(), view, update).test()
print(page.type_into("Name", "Ada").ui_text())
```

```text output
column
  text_field "Name" = "Ada"
  text "Hello, Ada"
```

## From HTML elements to widgets

The browser module's HTML elements (`div`, `h1`, `p`, `button`, `a`, `input`...), their attributes, `Html` and `Page` are the layer the `ui` module writes on the web. A program uses widgets instead, which also run in a window: importing the elements is an error. `dst fix` rewrites a page written with them, as far as each element has a widget:

| Element | Widget |
| --- | --- |
| `div`, `aside`, `figure`, `fieldset`, `li` | `column` |
| `header`, `footer`, `nav`, `main`, `section`, `article` | `page_header`, `page_footer`, `navigation`, `main_area`, `section`, `article` |
| `ul`, `ol` (of `li`) | `list` (`ordered = true`), each `li` holding one widget becoming that widget |
| `h1` ... `h6`, `p` | `heading(text, level = n)`, `paragraph(text)` |
| `span`, `small`, `label`, `strong`, `em` | `text(...)` (`bold = true` for `strong`), or a `row` when it holds several pieces |
| `button`, `a(href)`, `link_to(url)` | `button(text, on_click = ...)`, `link(text, to = url)` |
| `img(src, alt)`, `hr` | `image(source, description)`, `divider()` |
| `input`, `textarea` | `text_field`, `text_area` (`on_input` becomes `on_change`); `kind = "password"`, `"email"`, `"number"`, `"search"`, `"url"`, `"tel"` give the field's `FieldKind` |
| `input(kind = "checkbox", checked, on_check)` | `checkbox(checked, on_change = ...)` |
| `input(kind = "submit", value)` | `button(value)` (sending the form's message) |
| `label(label_for = id) { "Name" }` and the field with that `id`, or `label { field "Name" }` | the field with `label = "Name"` |
| `select(value, on_change) { option(value) { text } ... }` | `select(value, [values...], names = Map(value -> text), on_change = ...)`; options made by a `for` stay a `for` |
| `table { caption thead tbody tfoot tr th td }` | `table(headers = [...], rows = [[cells], for ... { [cells] }], label = caption)`: the first row of `th` texts gives the headers, each other `tr` a list of its cells (a cell's text as `text(...)`, several pieces as a `row`) |
| `form(on_submit = M)` | a `column` whose text fields send `M` on Enter and whose buttons sending nothing send `M` |
| `canvas(scene, ...)` of graphics | `drawing(scene, ...)` |
| `unsafe_html(markup)` | `on_target(web = web_html(markup), other = text(""))` |
| `Page`, `Html`, `PageTest`, `PageRoute` | `App`, `Ui`, `AppTest`, `Route` |

`id`, `tooltip` (`title`), `hidden` and `on_click` carry over, `disabled` becomes `enabled = !...`, and `name` and `autocomplete` (only a submitted HTML form reads them) are dropped. Each CSS class becomes a function giving a `Style` at the end of the file (`classes = "card"` becomes `style = card_style()`): classes mean nothing in a window. `dst fix` fills it from the site's stylesheets, the `.css` files in the program's folder and the folders under it: the rules whose selector is that one class (`.card`, and `.card:hover`, `:active`, `:focus`, `:disabled` as `hover`, `pressed`, `focused`, `disabled`; inside `@media (max-width: ...)` as `narrow`, `min-width` as `wide`), for the properties a style has: padding, margin, gap, sizes (`100%` as `fill_width`), `flex-grow`, `align-items`, `justify-content`, `flex-wrap`, colors and backgrounds, `border`, `border-radius`, `box-shadow`, `opacity`, fonts, `line-height`, `text-align`, text decoration. Pixels and rems (16 pixels each) are read; a comment above the function names what was not carried over (`display: grid`, selectors of several parts...). A class no stylesheet has gets an empty `Style()` to fill in. An inline `style` text is read the same way, into a `Style(...)` of its own (merged over the classes' style when there are both): an interpolated whole number of pixels becomes the field's value (`"width: {w}px"` gives `width = w`), and `dst fix` prints a note naming the properties with no field (`width: 40%`). Classes chosen by an `if` or a `match` whose branches are written out become the same choice over styles (`style = if on { a_style() } else { b_style() }`); a class made from a value (`"card-{kind}"`) has no function to stand for it, so it is left out with a note, the written-out classes beside it kept. When an element or an attribute has no widget (a cell spanning columns, `aria`, an `input` of kind `range`, `radio` or `file`, a form read into a class with `on_submit_form`), `dst fix` leaves that element as it was, rows and cells inside it too, still imported from `browser`, rewrites the rest of the file, and names each element left, to be written with widgets by hand ([table](ui.md#collections-and-overlays), [select](ui.md#inputs), [web_html](ui.md#rich-content)...). A file whose own function has a widget's name (`fun drawing(...)`) must rename it first.

## Commands

`update` gives a `Step`: the next state, and commands for the page to run (none by default). `App(state, view, update, run = [...])` runs commands as the page starts, typically to load data.

| Command | What it does |
| --- | --- |
| `fetch(url, done, method = "GET", body = "", headers = Map())` | An HTTP request; `done(reply)` is sent with a `Fetched { status, body, problem }`. A body is sent as JSON unless a `content-type` header says otherwise. |
| `upload(url, input, done, field = "file", headers = Map(), progress = P)` | Sends the file chosen in the file input whose `id` is `input` as a form (a POST with the file under `field`), for a server route reading `Form<...>` with an `Upload` or `Image` field; `done(reply)` as for `fetch`. `progress`, optional, is sent with how much has gone, in percent, as it goes. |
| `focus(id)` | Puts the keyboard's focus on the element whose `id` is `id`, once the page shows this step's state |
| `after(milliseconds, message)` | Sends `message` later |
| `quit()` | Ends a [`ui`](ui.md) app in a window. A page stays open, unless it was opened as an app of its own and the browser lets it close |
| `work(compute, done)` | Works `compute()` out beside the page and sends `done` of its value (see [Long work](#long-work)) |
| `save(key, value, done)`, `load(key, done)`, `remove(key)` | The browser's local storage; `load`'s `done` gets a `String?`, and `save`'s, optional, a `() ! String`: whether the value was kept, or why not (see [When there is no room](graphics.md#when-there-is-no-room)) |
| `persist(done)`, `persisted(done)` | Ask the browser to keep local storage for good, or read whether it does; `done` gets a `Bool` (see [Graphics](graphics.md)) |
| `fullscreen(on, done)`, `pointer_lock(on, done)`, `preferences(done)` | Fill the screen, hold the pointer in the drawing pressed last, and read whether the device is used by touch and whether the person asked for fewer movements (see [ui](ui.md#keys-the-screen-and-the-pointer)) |
| `haptic(feel)`, `share(text, title, files, done)` | A short vibration where the browser has them, and the browser's share sheet, `done` telling what it did (see [The phone's features](device.md)) |
| `can_share_files(done)`, `copy_text(text, done)` | Whether that share sheet takes files, and text put on the clipboard (see [Sharing](device.md#sharing)) |
| `position(done, precise = true)`, `take_photo(done)`, `pick_photo(done)` | The browser's geolocation, and a file input for images (for the camera with `take_photo`); see [The phone's features](device.md) |
| `save_secret(key, value)`, `load_secret(key, done)`, `remove_secret(key)` | In a page, local storage as `save` (see [The phone's features](device.md#secrets)) |
| `title(text)` | Sets the page's title |
| `set_meta(name, content)` | Sets the head's `<meta>` tag named `name` (`description`, or `og:image` and the other Open Graph properties), adding it if there is none |
| `language(code)` | Sets the `lang` of the page's `<html>` (`"fr"`, `"pt-BR"`), for a site whose URLs name the language; the HTML rendered ahead (below) gets it too. Without it the page keeps its `Head`'s `language` |
| `play(file)`, `stop(channel)`, `volume(level)` | Sounds, from the [sound](sound.md) module: played once the person has clicked or pressed a key |
| `open_socket(url, on_event, protocols = [])`, `send_socket(url, text)`, `close_socket(url, code = 1000, reason = "")` | A websocket, named by its URL (`/chat` is the page's server, `ws://` and `wss://` URLs as they are): `on_event` gets each `SocketEvent`, `Opened { protocol }`, `Received { text }`, `ReceivedBytes { bytes }` and lastly `Closed { code, reason }` (1006 when the connection failed or was lost). Texts sent before it opened go out once it has; opening the same URL again replaces the socket. See [Websockets](#websockets) |
| `status(code)` | The HTTP status of the page's HTML when a server or the build renders it ahead (`status(404)` for a post that does not exist); nothing in the browser. See [Status and redirects](#status-and-redirects) |

`Fetched` has `ok()` (a 2xx status) and `json()` (the body as a `Json` value); to read the body into your own classes use `parse<T>(reply.body)` from the [json](json.md) module. A request that got no answer at all (no network) has status 0 and the reason in `problem`.

```destrier
from ui import Step, Fetched, Ui, App, fetch, button, column
from json import parse

class Quote {
    text: String
}

enum Msg {
    More
    Got { reply: Fetched }
}

class Quotes {
    shown: String = "..."
}

fun view(quotes: Quotes) -> Ui<Msg> {
    column {
        quotes.shown
        button("Another", on_click = Msg.More)
    }
}

fun update(quotes: Quotes, message: Msg) -> Step<Quotes, Msg> {
    match message {
        Msg.More => Step(quotes, [fetch("/api/quote", Msg.Got)])
        Msg.Got { reply } => match parse<Quote>(reply.body) {
            Failure(error) => Step(quotes.with(shown = "no quote ({reply.status})"))
            quote => Step(quotes.with(shown = quote.text))
        }
    }
}

page = App(Quotes(), view, update).test()
asked = page.send(Msg.More)
print(asked.run.length())
print(asked.send(Msg.Got(Fetched(200, "\{\"text\": \"Hello\"}"))).ui_text())
```

```text output
1
column
  text "Hello"
  button [clickable]
    text "Another"
```

### Websockets

A websocket keeps a connection to the server open both ways: `open_socket` opens it and `on_event` turns what happens on it into messages, as `fetch`'s `done` does. A browser sends no headers of a program's own on a websocket, so a token goes in the URL's query. The server side is the [server](server.md)'s `@app.websocket` routes; a program outside a page uses [`http.WebSocket`](http.md#websocket-a-connection-both-ways).

```destrier
from ui import Step, SocketEvent, Ui, App, open_socket, send_socket, button, column

enum Msg {
    Join
    Heard { event: SocketEvent }
}

fun view(shown: String) -> Ui<Msg> {
    column {
        shown
        button("Join", on_click = Msg.Join)
    }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Join => Step("joining", [open_socket("/chat", Msg.Heard), send_socket("/chat", "hello")])
        Msg.Heard { event } => match event {
            SocketEvent.Opened { protocol } => Step("open")
            SocketEvent.Received { text } => Step("heard {text}")
            SocketEvent.ReceivedBytes { bytes } => Step("heard {bytes.length()} bytes")
            SocketEvent.Closed { code, reason } => Step("closed {code}")
        }
    }
}

page = App("", view, update).test()
joined = page.send(Msg.Join)
print(joined.run.length())
print(joined.send(Msg.Heard(SocketEvent.Received("hi"))).ui_text())
```

```text output
2
column
  text "heard hi"
  button [clickable]
    text "Join"
```

## Long work

A page has one thread: while `update` works, nothing is drawn and no click is answered. `work(compute, done)` hands a long computation over instead, and sends `done` of its value when it is ready:

```destrier check
from ui import App, Step, Ui, column, button, text, work

class State {
    found: Int = 0
    busy: Bool = false
}

enum Msg {
    Search
    Found {
        found: Int
    }
}

fun is_prime(number: Int) -> Bool {
    fun divides(by: Int) -> Bool {
        rest = number % by
        rest! { rest == 0 } else { false }
    }
    number > 1 && !(2..number).to_list().any(divides)
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Search => {
            fun primes() -> Int {
                (0..5000).to_list().filter(is_prime).length()
            }
            Step(state.with(busy = true), [work(primes, Msg.Found)])
        }
        Msg.Found { found } => Step(State(found))
    }
}

fun view(state: State) -> Ui<Msg> {
    column {
        text(if state.busy { "Searching..." } else { "{state.found} primes" })
        button("Search", on_click = Msg.Search)
    }
}

app = App(State(), view, update)
```

In a page, `compute` runs in a Web Worker, in a copy of the program as it is at that moment. Values never change, so what `compute` reads stays as it was, whatever the page does meanwhile. Several run at once, up to the number of cores; more wait their turn. The copy costs the program's memory, for as long as the work lasts, and some milliseconds to make: `work` is for computations longer than that. In a window, the value is worked out by a thread, and nothing is copied.

The value can be of any type without functions in it. One that holds a function cannot leave its copy of the program, so the page works it out itself, after showing the update, as does a browser without Web Workers. What `compute` prints is in the console.

In a test, `app.test().click("Search").worked()` is the app after the work it asked for is done.

## The page's head

By default the page's title is the program's name and its head holds nothing else. `App(..., head = Head(...))` gives the page its own title, language and head tags: fonts, an icon, meta tags for search engines and link previews, style sheets and scripts such as the Tailwind CDN.

```destrier
from ui import Step,
    Head,
    Ui,
    App,
    meta,
    meta_property,
    icon,
    stylesheet,
    script,
    inline_script,
    head_tag,
    column
from browser import link

enum Msg {
    Nothing
}

head = Head(
    title = "Maxime Toussaint",
    language = "fr",
    tags = [
        meta("description", "Développeur & auteur"),
        meta_property("og:title", "Maxime Toussaint"),
        icon("/static/favicon.png"),
        link("preconnect", "https://fonts.googleapis.com"),
        head_tag(
            "link",
            ["rel" -> "preconnect", "href" -> "https://fonts.gstatic.com", "crossorigin" -> ""],
        ),
        stylesheet("https://fonts.googleapis.com/css2?family=Inter&display=swap"),
        script("https://cdn.tailwindcss.com"),
        inline_script("tailwind.config = \{ darkMode: 'class' }"),
    ],
)

fun view(count: Int) -> Ui<Msg> {
    column { "Hello" }
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    Step(count)
}

print(App(0, view, update, head = head).test().head_html())
```

```text output
<title>Maxime Toussaint</title>
<meta name="description" content="Développeur &amp; auteur">
<meta property="og:title" content="Maxime Toussaint">
<link rel="icon" href="/static/favicon.png">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Inter&amp;display=swap">
<script src="https://cdn.tailwindcss.com"></script>
<script>tailwind.config = { darkMode: 'class' }</script>
```

| Head function | Tag |
| --- | --- |
| `meta(name, content)` | `<meta name="..." content="...">` |
| `meta_property(property, content)` | `<meta property="og:..." content="...">` |
| `icon(href)` | `<link rel="icon" href="...">` |
| `stylesheet(href)` | `<link rel="stylesheet" href="...">` |
| `link(rel, href)` | any `<link>` |
| `script(src)` | `<script src="..."></script>`, loaded before the page starts |
| `inline_script(code)`, `inline_style(css)` | `<script>` or `<style>` written out in the head |
| `head_tag(tag, attributes, text = "")` | any other tag; an attribute whose value is `""` is written bare (`crossorigin`) |

The build writes the head into `index.html`, after the charset and viewport tags and before the page's script. So style sheets and scripts load before the first view (no flash of unstyled page), and crawlers and link previews, which do not run the program, still see the title and meta tags. For that, the head must be known when the page is built: write it with strings (interpolating only such values), `+`, lists, pairs, the head functions and the bytes of a file (`icon("data:image/png;base64,{asset("favicon.png").to_base64()}")`, with [`asset`](graphics.md)), directly in `App(...)` or in a top-level name of the entry script. Anything else, such as a function's result, is a build error. To change the title or a meta tag as the page runs, give back the `title(text)`, `set_meta(name, content)` or `language(code)` command from `update`.

A `{` in a string starts an interpolation, so write `\{` for a literal brace in inline scripts and styles, as above. The text of an inline script or style cannot hold its own end tag (`</script`); load such code from a file with `script(src)` instead. `app.test().head_html()` gives the head as the build writes it, without the title when it is the program's name.

## Pages and links (routes)

A site with several pages gives each URL its own view, written like a server's routes: `app = App(...)`, then a function annotated `@app.route(path)` for each URL. The view takes the state first; a `{name}` part of the path is the parameter of that name, and other parameters are read from the query (`?page=2`). Values may be `String`, `Int`, `Float` or `Bool`; query values may be optional (`String?`) or have a default.

```destrier fails
from ui import Step, Location, Fetched, App, Ui, url_for, fetch, heading, link, column, paragraph

enum Msg {
    Opened { at: Location }
    Loaded { reply: Fetched }
}

class Blog {
    post: String = ""
}

app = App(Blog(), not_found, update, opened = Msg.Opened)

@app.route("/")
fun home(blog: Blog) -> Ui<Msg> {
    column {
        heading("My blog")
        link("Hello, world", to = url_for(post, slug = "hello-world"))
        link("2026, page 2", to = url_for(archive, year = 2026, page = 2))
    }
}

@app.route("/blog/{slug}")
fun post(blog: Blog, slug: String) -> Ui<Msg> {
    column {
        heading(slug)
        paragraph(blog.post)
        link("Home", to = "/")
    }
}

@app.route("/archive/{year}")
fun archive(blog: Blog, year: Int, page: Int = 1) -> Ui<Msg> {
    heading("{year}, page {page}")
}

// The view for URLs no route matches.
fun not_found(blog: Blog) -> Ui<Msg> {
    heading("Not found")
}

fun update(blog: Blog, message: Msg) -> Step<Blog, Msg> {
    match message {
        // On a post's page: fetch the post.
        Msg.Opened { at } => match at.params.get("slug") {
            none => Step(blog)
            slug => Step(blog.with(post = ""), [fetch("/api/posts/{slug}", Msg.Loaded)])
        }
        Msg.Loaded { reply } => Step(blog.with(post = reply.body))
    }
}

app.start()
```

- **Values in the path** are read with the view's parameter types: `String`, `Int`, `Float`, `Bool` or `Uuid` (`@app.route("/orders/{id}")` with `id: Uuid`). A last part taken as `List<String>` gets **the rest of the path**, one part or more, each decoded: `@app.route("/docs/{page}")` with `page: List<String>` shows `/docs/guide/install` with `page` as `["guide", "install"]`, and `url_for(docs, page = ["guide", "install"])` gives that URL back. Only the last part can take a list; the route's `Location.route` shows it as `"/docs/\{page...}"`, and its `params` hold the rest as it is in the URL.
- **The view of a URL** is its route's. When no route matches, or a value does not fit its type (`/archive/abc` for an `Int`), the page shows the `view` given to `App` (here `not_found`). A page without routes shows its `view` at every URL, as before.
- **Links** are `link` widgets: a click on a link to one of the page's own URLs changes the page without loading it again, and so do the browser's Back and Forward buttons. Links to other URLs (the server's `/docs`, another site, `target="_blank"`, a click with Ctrl or ⌘) load as usual, and a link to a `#fragment` of the same page scrolls to it. After a change of page, the page scrolls to the top, or to the URL's fragment.
- **`url_for(view, name = value)`** gives a route's URL from its values: `url_for(post, slug = "hello-world")` is `/blog/hello-world`, and values other than the path's go in the query. It is checked when the program is built: a function that is no route, a name the route does not have, or a `{name}` of the path left out is an error. Values are encoded for the URL (`a b` becomes `a%20b`).
- **`opened = Msg.Opened`** (optional) is the message `update` gets when the page starts and each time its URL changes, with a `Location`: `path` and `query` (decoded), `fragment`, the matching `route` as written in its annotation (`"/blog/\{slug}"` in Destrier text, empty when none) its `params`, and the page's own `origin` (`"https://example.com"`; `""` in a window), so that `at.origin + at.url()` is a link to send to someone. `url()` encodes what an address can't hold, line breaks and tabs included. This is where a page loads what a URL needs. A page with `opened` and no routes handles every URL of its site itself.
- **Commands**: `go(url)` changes the page as a link does; `replace(url)` does too without a new entry in the history (for a URL that only records the state, like a search box's text); `back()` is the browser's Back.

A server that builds the page in (`Server(frontend = "web/app.dst")`) serves it at each of its routes, so a link to `/blog/hello-world` shared elsewhere opens on that page. The server's own routes come first, `/` included (a route there can redirect to a language's URL); then a `GET` or `HEAD` for a path matching a page route gets the page, unless the client says it does not take HTML: a request with no `Accept` header, or with `*/*`, `text/*` or `text/html` in it (plain `curl`, link previews, monitors and browsers), gets it, and one that accepts only other types (`application/json`), or `text/html;q=0`, gets the server's usual answer. A path that matches no route gets the page with a 404 status, showing its view for unknown URLs, only when the request names `text/html` (a browser's): a `fetch` to a mistyped API path gets the server's JSON 404. Both answers carry `vary: accept`, for caches in front of the server. The page is rendered for each request as described under [Ready-made HTML for search engines](#ready-made-html-for-search-engines), starting from the route and its `opened` message: `/blog/hello-world` comes with the post's text, title and `<meta>` tags its fetches and commands set, so search engines and link previews see the post.

A page with routes loads its files from the site's root (`/destrier.js`, `/app.wasm`), since it is served at many paths. `dst build --target web` also writes `404.html`, the same page: static hosts such as GitHub Pages answer paths they have no file for with it, so deep links work there too (with a 404 status); `dst dev` does the same. Routes without values (`/about`) are rendered ahead into their own `index.html`; a route with values is rendered for the paths listed in `paths` (`paths = ["/blog/hello-world"]`). With `--api` or `--data` (see [Content while building](#content-while-building)) each one holds what its `opened` message loads; without, its first state.

### Status and redirects

A route with values matches URLs whose content may not exist: `/blog/no-such-post` matches `/blog/{slug}`. Rendered by a server, it would answer 200 with a "Not found" view, which search engines take for a page to index (a "soft 404"). The page says what the status is with the `status(code)` command, typically once the fetch for the content says it is missing:

```destrier check
from ui import Step, Fetched, Location, App, Ui, fetch, title, status, replace, heading

enum Msg {
    Opened { at: Location }
    Loaded { reply: Fetched }
}

class Blog {
    post: String = ""
    found: Bool = true
}

// `paths_from`: see "Content while building".
app = App(Blog(), not_found, update, opened = Msg.Opened, paths_from = ["/api/paths"])

@app.route("/blog/{slug}")
fun post(blog: Blog, slug: String) -> Ui<Msg> {
    if blog.found { heading(blog.post) } else { not_found(blog) }
}

fun not_found(blog: Blog) -> Ui<Msg> {
    heading("Not found")
}

fun update(blog: Blog, message: Msg) -> Step<Blog, Msg> {
    match message {
        Msg.Opened { at } => match at.params.get("slug") {
            none => Step(blog)
            slug => Step(blog.with(found = true), [fetch("/api/posts/{slug}", Msg.Loaded)])
        }
        Msg.Loaded { reply } => if reply.status == 404 {
            Step(blog.with(found = false), [status(404), title("Not found")])
        } else if reply.body.starts_with("moved:") {
            // A renamed post: a permanent redirect to its new address.
            Step(blog, [status(301), replace(reply.body.slice(6, reply.body.length()))])
        } else {
            Step(blog.with(post = reply.body), [title(reply.body)])
        }
    }
}
```

- **On a server**, the request is answered with the last status the render set: `/blog/no-such-post` gets 404 and the page's not-found view. A path no route matches is a 404 already, without the command.
- **A page that forgets `status`** is still safe from soft 404s: when one of the render's fetches answered 404 and no `status(...)` was set, the answer is a 404. A page whose content is optional (a fetch that may 404 while the page is fine) says `status(200)` to keep a 200.
- **A render that ends with `go(url)` or `replace(url)`** to another URL becomes a redirect there, with a `location` header: 302 (found) by default, or the status given with `status(...)` when it is 301, 302, 303, 307 or 308. Use `status(301)` for a post whose address changed for good.
- **In the browser**, `status` does nothing: the page is already open, and `go`/`replace` change the URL as usual.
- **When building** (`dst build --target web`), a path whose render sets a status of 400 or more is a build error naming the path: every path written to the folder must exist. Static files cannot answer with a redirect status, so a redirect is written two ways:
    - a small page at the old path that sends the browser on at once (`<meta http-equiv="refresh">`) and names the new address as canonical. Search engines follow it, but take it as a weaker signal than a real 301 and can be slower to move the old address's ranking to the new one. The canonical link is the path (`/blog/new`) unless the build is given the site's address with `--site https://example.com`, which makes it absolute, as search engines prefer;
    - a line in a `_redirects` file at the folder's root (`/blog/old /blog/new 301`), which Netlify and Cloudflare Pages read to answer a real redirect. GitHub Pages ignores it.

  A redirect to a path the build does not hold (a post left out of `paths_from`) is reported as a warning.

`app.test().open(url)` goes to a URL in a test, `opened` message included:

```destrier
from ui import Step, Location, App, Ui, heading

enum Msg {
    Opened { at: Location }
}

app = App(0, missing, update, opened = Msg.Opened)

@app.route("/tags/{name}")
fun tag(visits: Int, name: String, page: Int = 1) -> Ui<Msg> {
    heading("{name}, page {page} (visit {visits})")
}

fun missing(visits: Int) -> Ui<Msg> {
    heading("Not found")
}

fun update(visits: Int, message: Msg) -> Step<Int, Msg> {
    Step(visits + 1)
}

page = app.test()
print(page.ui_text())
print(page.open("/tags/destrier?page=2").ui_text())
print(page.open("/tags/destrier").location.params)
```

```text output
heading 1 "Not found"
heading 1 "destrier, page 2 (visit 1)"
Map("name" -> "destrier")
```

## Testing a page

`app.test()` gives an `AppTest` that runs without a browser (see [ui](ui.md#tests)): `send(message)`, `click(target)`, `type_into(target, text)` and the other inputs give the app after `update`, `open(url)` the app after it went to a URL, `state` is its state, `location` where it is, `run` the commands the last update gave, `ui_text()` its widgets as an outline, `html()` its view as the web build's HTML, `head_html()` the head the build writes, and `click_drawing(x, y)` the app after a click on its first [drawing](ui.md#rich-content) at a point of its scene. Commands are not run, so send the message they would send instead, as above. `save`, `load` and `remove` are the exception: they use the test's `storage`, which `app.test(storage = Map("notes" -> "..."))` fills (see [ui](ui.md#tests)).

## With a Destrier server

A [web server](server.md) can build a page in and serve it at `/`:

```destrier check
from server import Server

app = Server(title = "Notes", frontend = "web/app.dst")
```

`dst build` (or `dst run`) of the server then also builds `web/app.dst` for the browser and keeps its files in the program, served at `/` (and `/index.html`), `/destrier.js` and `/app.wasm`; `/` is rendered for each request (see [Ready-made HTML](#ready-made-html-for-search-engines)). The page and the API share an origin, so `fetch("/api/notes", ...)` reaches the server with no CORS setup, and the page can import the same classes the server reads and writes. `dst dev` on the server rebuilds and restarts it, and reloads the page, when any `.dst` file under its folder changes.

A page cannot import a module above the entry script's folder, so shared classes live beside the page (`web/shared.dst`) and the server imports them as `from web.shared import Note`. [`examples/notes`](../../examples/notes) is a complete example: a notes API in `notes.dst` and its page in `web/app.dst`.

A page built on its own (`dst build --target web`) can also be served as static files by any server, a Destrier one included: `Server(files = Map("/" -> "app-web"))`.

## Ready-made HTML for search engines

A page's HTML is made by its program, in the browser. Search engines and link previews (chat apps, social sites) often read only the HTML a server sends, so Destrier renders each page ahead of the browser too, with no work in the program:

- **When the page is built.** `dst build --target web` also builds the program for the computer it runs on and runs its first view for each of the page's `paths`. Unless `paths` is given, that is `/` when the page has no routes or a route matches `/` (a page whose routes all have values, such as `/{lang}`, does not build `/`), and never a path its server answers with a route of its own (`@app.get("/")` redirecting to `/en`). `index.html` holds that HTML in `#app`, and its head is the page's `head` with the title and `<meta>` tags its first commands set (`title(...)`, `set_meta(...)`), and `<html lang>` the last `language(...)` gave, so each path can have its own link preview. Another path gets a folder of its own: `paths = ["/", "/about"]` writes `about/index.html` too, which loads the same program. Unless the build is told where to fetch from (below), nothing is fetched while building, so a page that loads its content shows its first state ("Loading...").
- **For each request, on a Destrier server.** A server built with `frontend = "web/app.dst"` renders the page for every request of `/` and of the page's `paths`: the program runs natively, makes its first fetches against the server itself (each fetch's message goes through `update`, whose own fetches run too, up to 20; as in the browser, a step's other commands, such as `title`, run before its fetches' messages come), and the HTML of the state they lead to is sent. Search engines see the blog post, not "Loading...". Those fetches carry the request's `Accept-Language` header and its `language` cookie (the default cookie of the `languages()` middleware), so a handler reading `lang: Language` answers in the visitor's language, and the page is sent with `vary: accept-language, cookie`; other cookies, such as a session's, are not passed on, so the render shows what a visitor who is not signed in sees. The page also holds what those fetches gave, so the program in the browser gets the same answers without asking again and starts in the same state; fetches after that go to the network. The server keeps a few renderers running between requests (at most one per thread, 4 by default: `DESTRIER_PAGE_RENDERERS` sets another number), each on one thread (`DESTRIER_PAGE_THREADS` sets more), and stops those that rendered nothing for 60 seconds.

A page shown this way can be used before its program has loaded. What was typed, ticked or chosen in its fields goes in the program's own fields, which send their `on_change` (`on_input`...) as if it were done then; the focus and the caret stay where they were; and buttons clicked and forms sent are clicked and sent again once the program runs. A click is left out when the program shows something else in that place by then. For that, the page holds a small script of its own, before its HTML.

```destrier check
from ui import Step, Fetched, Ui, App, title, fetch, heading, paragraph, column

enum Msg {
    Loaded { reply: Fetched }
}

class Post {
    heading: String = "Loading..."
}

fun view(post: Post) -> Ui<Msg> {
    column {
        heading(post.heading)
        paragraph("Written in Destrier.")
    }
}

fun update(post: Post, message: Msg) -> Step<Post, Msg> {
    match message {
        Msg.Loaded { reply } => Step(post.with(heading = reply.body), [title(reply.body)])
    }
}

page = App(
    Post(),
    view,
    update,
    run = [title("Blog"), fetch("/api/latest", Msg.Loaded)],
    paths = ["/", "/about"],
)
```

### Content while building

A site hosted as static files (GitHub Pages) has no server to render for each request, so the build fetches the content instead. Give it one source:

- **`dst build --target web --api http://localhost:8000 blog.dst`**: the pages' fetches of a path (`/api/posts/hello`) go to that address (here your own server, running while you build); full URLs go where they say.
- **`dst build --target web --data content blog.dst`**: the fetches are answered from the files of a folder, by path: `GET /api/posts/hello` reads `content/api/posts/hello` if that file exists, else `content/api/posts/hello.json`, else `content/api/posts/hello/index.json`. The query is not part of the file's name. Only `GET` is answered; `.json` files are sent as `application/json`.

The paths of a route with values can come from the same source: `paths_from` lists URLs the build fetches, each answering a JSON array of paths. A blog keeps the list of its posts in `content/api/paths.json` (`["/blog/hello-world", "/blog/second-post"]`) and the posts beside it, and the page says `App(Blog(), not_found, update, opened = Msg.Opened, paths_from = ["/api/paths"])` (as in the example under [Status and redirects](#status-and-redirects)).

Those paths are built along with `paths` and the routes without values. A server that builds the page in (`Server(frontend = ...)`) does not need them, since it renders every route per request; a static build with `paths_from` and no `--api` or `--data` is an error.

Each path is then rendered as a server would render it: its `opened` message, its fetches and the messages they lead to (up to 20), the title and `<meta>` tags they set. The page holds those answers, so in the browser it starts in the same state without asking again; later fetches go to the network as usual.

On a static host that matters: a link from the home page to a post fetches `/api/posts/...` from the host, which has only what the build wrote. With `--data`, add **`--copy-data`** to copy the data folder into the built folder, each file at its path, and each `.json` file also without its extension (`api/posts/hello.json` is also written as `api/posts/hello`), since a static host answers `/api/posts/hello` only with a file of exactly that name. An `index.json` is copied as it is, with a note: hosts do not answer its folder's path with it. Without `--copy-data`, the build notes that the pages fetched paths the built folder does not hold. With `--api`, those files must come from somewhere the pages can reach (or the pages fetch full URLs).

With a source, the build is strict: a `paths_from` URL that fails or does not answer a JSON array of strings, a fetch that gets no answer, or answers with a status of 400 or more, is a build error that names the page's path and the fetch (`while rendering /blog/hello, the page's fetch GET /api/posts/hello answered 404 (no file content/api/posts/hello or content/api/posts/hello.json in the data folder)`), and so is a path whose page sets `status(404)`.

Rendering ahead has limits worth knowing:

- The render is anonymous: it sends no cookies but the language's, so it shows what a visitor who is not signed in sees. With `Server(frontend = ..., personal_pages = true)`, the page's fetches to its own server carry the request's cookies, so a signed-in person's page arrives with what is theirs in it. It is answered with `cache-control: private, no-store`. Cookies never go to a full URL elsewhere, nor through a redirect to one.
- Only fetches run ahead: timers (`after`) and local storage (`load`) wait for the browser. A path (`/api/posts`) goes to the server that renders; a full URL goes where it says.
- A render that fails, or takes more than 5 seconds, is replaced by the page as it was built, and the server logs why.
- The server keeps a few copies of the page's program running and gives each request to one that is free: one per thread of the server (one per core, at least two), started when pages are first asked for. They keep their connections to the server open between renders, and a request waits when all of them are busy, so memory stays the same however many visitors come at once (a few MB per copy). A copy that panics or takes too long is stopped, and another starts for the next request; a copy left without a request for a minute stops, giving its memory back.
- `dst dev` skips rendering ahead, to keep rebuilds quick.
- The program's own view replaces the ready-made HTML as it starts, before the browser paints, so nothing flickers; if the two differ (a page reading the clock or `random`), the program's view wins.

## What a page can use

A page runs in the browser's sandbox, on one thread, so:

- The modules that need the computer the program runs on are **build-time errors** in a page: `files`, `system`, `sql`, `server`, `http`, `security`, `mail`, `storage` and `hashing`. Ask a server instead, with `fetch`. `uuid` works in pages (`Uuid.random()` takes the browser's randomness). `regex` works in pages, to check what is typed as it is typed.
- Everything else works: text, lists, maps and sets, `json`, `random` (seeded from the browser's random source), `path`, and `time` (`now()` reads the browser's clock; named time zones are not available, since they are read from the system's files).
- `print` writes to the browser's console, and a panic shows its message at the bottom of the page and in the console; the page keeps its last state and keeps answering events.
- Statements still run as soon as their inputs are ready, in the same order rules as anywhere else, but on one thread: there are no worker threads in a page.

## Building for the browser

The browser build needs, besides `dst`, clang with the WebAssembly target, `wasm-ld` and wasi-libc: on Debian or Ubuntu `apt install clang-18 lld-18 wasi-libc libclang-rt-18-dev-wasm32` (another version works too, with the same number everywhere: `dst` takes the first clang that has the WebAssembly runtime library); elsewhere the [wasi-sdk](https://github.com/WebAssembly/wasi-sdk), with `DESTRIER_WEB_CC` set to its `clang` (and `DESTRIER_WASI_SYSROOT` to its sysroot if that clang does not find it). A counter is about 110 KB of WebAssembly before compression, and about 390 KB when written with the widgets of [`ui`](ui.md) (130 KB compressed). A page gets only what it uses: the engine that draws scenes comes with the first `drawing`, `model` or other widget that needs it.

## Without a network

With `offline = true` in the project's `destrier.toml`, a page still opens when there is no network, and the browser offers to install it like an app (a window of its own, an icon on the home screen):

```toml
[web]
offline = true
name = "My tasks"      # default: [bundle]'s, else the page's title
icon = "icon.png"      # a square PNG, 512 pixels or more; default: [bundle]'s
color = "#2d6cdf"      # of the window around the installed page
```

It works the same for `dst build --target web` and for a page a [server](server.md) serves. The build adds a service worker (`service-worker.js`), a script the browser keeps and runs beside the page:

- The page's own files (its program, script, fonts and icon) are kept at the first visit, and served from there. After a new build the browser fetches the new worker, and with it the new files: they show from the next visit on.
- A page of the site always comes from the network when there is one. Without it, the browser shows it as it was last seen; a page never seen starts without content, and shows its route's view once the program runs.
- What the program asks for with `fetch` is not kept: without a network its answer has the status 0, and the program says so or shows what it kept with `save`.

**Taking what other apps share.** With `share_target`, an installed page is among the apps that Android offers when someone shares a link, a text or a page from another app:

```toml
[web]
offline = true
share_target = "/new"
```

It names a [route](#pages-and-links-routes) of the page. Sharing opens it with what the other app gave as the query's `title`, `text` and `url`, any of which may be missing:

```destrier
from ui import App, Step, Ui, heading

enum Msg {
    Nothing
}

fun update(list: String, message: Msg) -> Step<String, Msg> {
    Step(list)
}

fun home(list: String) -> Ui<Msg> {
    heading(list)
}

app = App("Your list", home, update)

@app.route("/new")
fun new_gift(list: String, title: String?, text: String?, url: String?) -> Ui<Msg> {
    heading("Add {url ?? text ?? title ?? "a gift"}")
}

print(app.test().open("/new?title=Lamp&text=A+red+lamp").ui_text())
```

```text output
heading 1 "Add A red lamp"
```

Many apps put the link in `text`, not in `url`, so look for it in both. Browsers on computers and iPhones do not offer this. An installed page is offered from its next start on, after a build that adds the setting.

Browsers run service workers only on `https://` sites and on `localhost`. `dst dev` never keeps the page, so that a reload shows the newest. To stop, build again without `offline`: the new worker lets go of all that was kept.
