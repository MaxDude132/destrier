# Pages in the browser

```destrier check
from browser import Page, Html, Step, div, button, h1, text, on_click
```

> Elements take their attributes by name and their children as a block (`div(classes = "card") { h2 { title } }`) instead of two lists (`div([classes("card")], [h2([], [text(title)])])`). `dst fix` rewrites old pages.

The `browser` module writes the page side of a web app in Destrier. The program is compiled to WebAssembly with `dst build --target web` and runs in the page. It is built the way Elm builds pages:

- a **state**, any value (usually a class);
- a **view**, a pure function from the state to the page's HTML;
- an **update**, a pure function from the state and a **message** (something that happened) to the next state.

Events on the page (a click, typing) send messages; the page calls `update`, then `view`, and changes only the parts of the page that differ. Nothing in the program changes the page directly, and nothing waits: work like fetching data is a **command** that `update` gives back, and its result comes back later as another message.

## A counter

```destrier fails
from browser import Page, Html, Step, div, button, h1

enum Msg {
    Increment
    Decrement
    Reset
}

class Counter {
    count: Int = 0
}

fun view(counter: Counter) -> Html<Msg> {
    div(classes = "counter") {
        h1 { "Count: {counter.count}" }
        button(on_click = Msg.Decrement) { "-" }
        button(on_click = Msg.Increment) { "+" }
        button(on_click = Msg.Reset) { "Reset" }
    }
}

fun update(counter: Counter, message: Msg) -> Step<Counter, Msg> {
    match message {
        Msg.Increment => Step(counter.with(count = counter.count + 1))
        Msg.Decrement => Step(counter.with(count = counter.count - 1))
        Msg.Reset => Step(Counter())
    }
}

Page(Counter(), view, update).start()
```

```text output
error: a page runs in a browser: build it with `dst build --target web`, or use `page.test()` to try it here
```

`dst run` refuses to start a page, as above. Build it for the browser instead:

```text
$ dst build --target web counter.dst
built counter-web
$ ls counter-web
counter.wasm  index.html  destrier.js
```

The folder is the whole app: serve it with any static file server, or put it on any static host. While writing it, `dst dev counter.dst` serves it at <http://127.0.0.1:8000/>, rebuilds it each time a file of the program is saved, and reloads the page (see [Commands](../tools/commands.md)).

## Messages

Messages are usually an enum, so that `update` must handle every kind (a `match` that misses one does not compile). A message can carry values: `Typed { text: String }`. A variant with fields written without parentheses, `Msg.Typed`, is a function that makes one, which is what events that give a value take:

```destrier
from browser import Page, Html, Step, div, input, text

enum Msg {
    Typed { text: String }
}

class Form {
    name: String = ""
}

fun view(form: Form) -> Html<Msg> {
    div {
        input(value = form.name, on_input = Msg.Typed)
        "Hello, {form.name}"
    }
}

fun update(form: Form, message: Msg) -> Step<Form, Msg> {
    match message {
        Msg.Typed { text } => Step(form.with(name = text))
    }
}

page = Page(Form(), view, update).test()
print(page.send(Msg.Typed("Ada")).html())
```

```text output
<div><input value="Ada">Hello, Ada</div>
```

## HTML

`Html<M>` is a piece of the page whose events send messages of type `M`. An element function takes its attributes by name and its children as a block after the call, one per line; a string in the block is text, always escaped. `if`, `?` and `for` in the block add children only when they apply (see [Items written out](../tutorial.md#items-written-out-conditions-and-blocks)), and lines that bind a name are not children:

```destrier
from browser import Html, div, h2, p, ul, li, a, link_to, html_text

class Post {
    title: String
    tags: List<String>
    draft: Bool = false
}

fun card(post: Post) -> Html<String> {
    div(classes = "card", id = "post-1") {
        count = post.tags.length()
        h2 { post.title }
        if post.draft { p(classes = "muted") { "Draft" } }
        ul { for tag in post.tags { li { tag } } }
        a(href = "/tags", tooltip = "{count} tags") { "All tags" }
    }
}

print(html_text(card(Post("Hello", ["news", "life"], draft = true))))
```

```text output
<div class="card" id="post-1"><h2>Hello</h2><p class="muted">Draft</p><ul><li>news</li><li>life</li></ul><a title="2 tags" href="/tags">All tags</a></div>
```

A function of your own that takes a `List<Html<M>>` last takes a block the same way, so components are plain functions: `fun panel<M>(title: String, children: List<Html<M>>) -> Html<M>` is called `panel("Settings") { ... }`. Children already in a list are given as `children = items`.

| Function | Gives |
| --- | --- |
| `div`, `span`, `p`, `a`, `button`, `ul`, `ol`, `li` | That element |
| `main`, `header`, `footer`, `nav`, `section`, `article`, `aside` | Page structure |
| `h1` to `h6`, `strong`, `em`, `small`, `code`, `pre`, `blockquote`, `figure`, `figcaption`, `dl`, `dt`, `dd` | Text |
| `picture`, `video`, `audio`, `iframe` | Media |
| `form`, `label`, `fieldset`, `legend`, `textarea`, `select`, `option`, `optgroup` | Forms |
| `table`, `caption`, `thead`, `tbody`, `tfoot`, `tr`, `th`, `td` | Tables |
| `input`, `img`, `source`, `br`, `hr` | Elements without children (no block) |
| `link_to(to)` | A link to one of the page's routes (see [routes](#pages-and-links-routes)) |
| `element(tag)` | Any other element, with `attributes = [...]` |
| `text(value)` | Text, where a value of type `Html` is needed outside a block |
| `unsafe_html(markup, tag = "div")` | An element whose content is `markup`, HTML put in as it is (see below) |

Every element takes these by name, each left out when not given:

| Named attribute | |
| --- | --- |
| `classes = "card selected"` | The `class` attribute |
| `id`, `style`, `role` | That attribute, from text |
| `tooltip = text` | The `title` attribute (`title` is the command that sets the page's title) |
| `hidden = true`, `tab_index = 0` | Those attributes |
| `aria = Map("label" -> "Close")`, `data = Map("id" -> "7")` | `aria-label`, `data-id` |
| `on_click = message` | Sends `message` on a click |
| `attributes = [...]` | Any other, as attribute values (below) |

And each element its own: `href`, `target`, `rel` and `download` on `a`; `src`, `alt`, `width`, `height`, `loading` and `srcset` on `img`; `kind` (the `type`, a keyword), `name`, `value`, `placeholder`, `checked`, `disabled`, `required`, `readonly`, `autofocus`, `min`, `max`, `step`, `max_length`, `pattern`, `accept`, `autocomplete`, `on_input`, `on_change`, `on_check` and `on_key` on `input`; `action`, `method`, `on_submit`, `on_submit_form` and `on_invalid` on `form`; `label_for` (`for`) on `label`; `rows`, `cols` and `value` on `textarea`; `value`, `multiple` and `on_change` on `select`; `colspan`, `rowspan` and `scope` on cells; `controls`, `autoplay`, `muted`, `loop` and `poster` on media; the paint attributes on SVG elements (below). `dst check` lists them, and the editor completes them.

`value` keeps an input's or textarea's text, or the option a select shows, in step with the state. The attribute functions (`classes("card")`, `href(url)`, `attribute(name, value)`, `on(name, message)` for any other DOM event, such as `"dblclick"`) give values for `attributes = [...]`, for an attribute that has no name of its own or one chosen while the program runs.

| Event | Sends |
| --- | --- |
| `on_click = message` | `message` |
| `on_submit = message` | `message` when a form is sent (Enter in one of its inputs, or a button in it); the page does not reload |
| `on_submit_form = make`, `on_invalid = ...` | `make(value)` when a form is sent, its fields read into a class (see below) |
| `on_input = make` | `make(text)` on each change of an input's or textarea's text |
| `on_change = make` | `make(text)` when a change is committed (a select, an input losing focus) |
| `on_check = make` | `make(checked)` when a checkbox changes |

`html_text(view)` gives a view as HTML text, without its events, which is handy in tests.

### Forms

A short form can keep each field in the state with `on_input`, as above. A longer one is easier read all at once when it is sent: `on_submit_form` reads the form's named fields into a class, the way a server's `Form<T>` reads a posted form. The message names the class: a variant holding one value of it, or a function taking one.

```destrier
from browser import Page, Html, Step, FormProblem, form, input, select, option, button

class Signup {
    email: String
    age: Int
    plan: String
    news: Bool
    bio: String? = none
}

enum Msg {
    Sent { signup: Signup }
    Invalid { problems: List<FormProblem> }
}

fun view(shown: String) -> Html<Msg> {
    form(on_submit_form = Msg.Sent, on_invalid = Msg.Invalid) {
        input(name = "email", kind = "email")
        input(name = "age", kind = "number")
        select(name = "plan", value = "pro") {
            option(value = "free") { "Free" }
            option(value = "pro") { "Pro" }
        }
        input(name = "news", kind = "checkbox")
        input(name = "bio")
        button { "Sign up" }
    }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    fun problem(each: FormProblem) -> String {
        "{each.field}: {each.message}"
    }
    match message {
        Msg.Sent { signup } => Step(
            "{signup.email}, {signup.age}, {signup.plan}, {signup.news}, {signup.bio ?? "no bio"}",
        )
        Msg.Invalid { problems } => Step(problems.map(problem).join("; "))
    }
}

page = Page("", view, update).test()
print(
    page.submit(
        ["email" -> "ada@example.com", "age" -> "36", "plan" -> "pro", "news" -> "on", "bio" -> ""],
    ).state,
)
print(page.submit(["email" -> "ada@example.com", "age" -> "old", "plan" -> "free"]).state)
```

```text output
ada@example.com, 36, pro, true, no bio
age: expected a whole number, found text
```

The class's fields may be texts, numbers, `Bool` (a checkbox: false when it is not ticked), dates, enums without fields (by variant name), and lists of them (a `multiple` select, checkboxes sharing a name). An empty field leaves an optional or defaulted field out. Fields the form sends that the class does not have are ignored. When a field the class needs is missing or does not fit its type, `invalid` gets the problems, each with its field's name; without `invalid`, the page stops and shows them, as for a panic. The browser's own checks (`required`, `pattern`, `min`, `max`) run first: a form that fails them is not sent.

A message or class that does not fit is found when the program is built: a variant with more than one value, a field a form cannot give (a `Map`, another class), a function that does not take a class.

`page.test().submit(fields)` sends the first such form of the view with `fields`, given as the page would send them, in tests.

### HTML you trust

`text` always escapes, so formatted content written as HTML, such as a blog post's body, would show its tags. `unsafe_html` puts markup in the page as it is:

```destrier
from browser import Html, div, h1, unsafe_html, html_text

class Post {
    title: String
    // Written by the site's author, as HTML.
    body: String
}

fun view(post: Post) -> Html<String> {
    div {
        h1 { post.title }
        unsafe_html(post.body, tag = "article", classes = "prose")
    }
}

print(html_text(view(Post("Hello <world>", "<p>My <em>first</em> post.</p>"))))
```

```text output
<div><h1>Hello &lt;world&gt;</h1><article class="prose"><p>My <em>first</em> post.</p></article></div>
```

The element (`article` here) is made like any other, with its attributes and events; its content is the markup, set with the browser's `innerHTML`. When the markup changes, the content is replaced; when it does not, the page leaves it alone.

> **Warning:** the markup is not escaped or checked. Give `unsafe_html` only HTML that you or your site's authors wrote, never text a visitor typed, a query parameter, or anything fetched from another site. Markup such as `<img src=x onerror="...">` runs script in your page, with your visitors' sessions (cross-site scripting). For everything else use `text`. `<script>` elements in the markup do not run, but that does not make other markup safe.

Events inside the markup (a link's click, say) do not send messages: links and forms in it behave as plain HTML. `html_text` includes the markup unescaped, as the page shows it.

## Drawings and icons (SVG)

`svg` draws in the page: icons, charts, shapes. The page makes the `svg` element and everything inside it as SVG elements, so the browser draws them like an `<svg>` written in an HTML file. Inside a `foreignObject`, children are HTML again.

```destrier
from browser import Html, div, html_text, svg, path, circle

fun check<M>() -> Html<M> {
    svg(
        view_box = "0 0 24 24",
        width = "24",
        height = "24",
        fill = "none",
        stroke = "currentColor",
        stroke_width = "2",
    ) {
        circle()
        path(d = "M5 12 l5 5 l9 -9")
    }
}

print(html_text(div {
    check()
    "Saved"
}))
```

```text output
<div><svg viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" stroke-width="2"><circle></circle><path d="M5 12 l5 5 l9 -9"></path></svg>Saved</div>
```

| Function | Gives |
| --- | --- |
| `svg`, `g`, `defs` | A drawing, a group, definitions |
| `path`, `circle`, `ellipse`, `rect`, `line`, `polyline`, `polygon` | That shape (no block) |
| `svg_text` | SVG's `<text>`: words drawn in the picture |
| `element(tag)` | Any other SVG element (`"linearGradient"`, `"use"`, `"foreignObject"`) |

| Named attribute | |
| --- | --- |
| `view_box = "0 0 24 24"` | The drawing's own coordinates (`viewBox`) |
| `width`, `height` | Its size on the page |
| `d = shape` | A path's shape |
| `fill`, `stroke`, `stroke_width` | Colors and outline; `"currentColor"` takes the text's color, so an icon follows the text around it |
| `attributes = [attribute(name, value)]` | Any other (`attribute("cx", "12")`, `attribute("points", "0,0 4,4")`); names keep their case |

An icon copied from an icon set is its `<path d="...">` lines written as `path(d = "...")`, in an `svg` with the same `viewBox`.

## Commands

`update` gives a `Step`: the next state, and commands for the page to run (none by default). `Page(state, view, update, run = [...])` runs commands as the page starts, typically to load data.

| Command | What it does |
| --- | --- |
| `fetch(url, done, method = "GET", body = "", headers = Map())` | An HTTP request; `done(reply)` is sent with a `Fetched { status, body, problem }`. A body is sent as JSON unless a `content-type` header says otherwise. |
| `upload(url, input, done, field = "file", headers = Map())` | Sends the file chosen in the file input whose `id` is `input` as a form (a POST with the file under `field`), for a server route reading `Form<...>` with an `Upload` or `Image` field; `done(reply)` as for `fetch`. |
| `after(milliseconds, message)` | Sends `message` later |
| `save(key, value)`, `load(key, done)`, `remove(key)` | The browser's local storage; `done(value)` gets a `String?` |
| `title(text)` | Sets the page's title |
| `set_meta(name, content)` | Sets the head's `<meta>` tag named `name` (`description`, or `og:image` and the other Open Graph properties), adding it if there is none |
| `language(code)` | Sets the `lang` of the page's `<html>` (`"fr"`, `"pt-BR"`), for a site whose URLs name the language; the HTML rendered ahead (below) gets it too. Without it the page keeps its `Head`'s `language` |
| `play(file)`, `stop(channel)`, `volume(level)` | Sounds, from the [sound](sound.md) module: played once the person has clicked or pressed a key |
| `status(code)` | The HTTP status of the page's HTML when a server or the build renders it ahead (`status(404)` for a post that does not exist); nothing in the browser. See [Status and redirects](#status-and-redirects) |

`Fetched` has `ok()` (a 2xx status) and `json()` (the body as a `Json` value); to read the body into your own classes use `parse<T>(reply.body)` from the [json](json.md) module. A request that got no answer at all (no network) has status 0 and the reason in `problem`.

```destrier
from browser import Page, Html, Step, Fetched, div, button, fetch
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

fun view(quotes: Quotes) -> Html<Msg> {
    div {
        quotes.shown
        button(on_click = Msg.More) { "Another" }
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

page = Page(Quotes(), view, update).test()
asked = page.send(Msg.More)
print(asked.run.length())
print(asked.send(Msg.Got(Fetched(200, "\{\"text\": \"Hello\"}"))).html())
```

```text output
1
<div>Hello<button>Another</button></div>
```

## The page's head

By default the page's title is the program's name and its head holds nothing else. `Page(..., head = Head(...))` gives the page its own title, language and head tags: fonts, an icon, meta tags for search engines and link previews, style sheets and scripts such as the Tailwind CDN.

```destrier
from browser import Page,
    Html,
    Step,
    Head,
    div,
    meta,
    meta_property,
    icon,
    link,
    stylesheet,
    script,
    inline_script,
    head_tag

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

fun view(count: Int) -> Html<Msg> {
    div { "Hello" }
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    Step(count)
}

print(Page(0, view, update, head = head).test().head_html())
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

The build writes the head into `index.html`, after the charset and viewport tags and before the page's script. So style sheets and scripts load before the first view (no flash of unstyled page), and crawlers and link previews, which do not run the program, still see the title and meta tags. For that, the head must be known when the page is built: write it with strings (interpolating only such values), `+`, lists, pairs and the head functions, directly in `Page(...)` or in a top-level name of the entry script. Anything else, such as a function's result, is a build error. To change the title or a meta tag as the page runs, give back the `title(text)`, `set_meta(name, content)` or `language(code)` command from `update`.

A `{` in a string starts an interpolation, so write `\{` for a literal brace in inline scripts and styles, as above. The text of an inline script or style cannot hold its own end tag (`</script`); load such code from a file with `script(src)` instead. `page.test().head_html()` gives the head as the build writes it, without the title when it is the program's name.

## Pages and links (routes)

A site with several pages gives each URL its own view, written like a server's routes: `app = Page(...)`, then a function annotated `@app.route(path)` for each URL. The view takes the state first; a `{name}` part of the path is the parameter of that name, and other parameters are read from the query (`?page=2`). Values may be `String`, `Int`, `Float` or `Bool`; query values may be optional (`String?`) or have a default.

```destrier fails
from browser import Page, Html, Step, Location, Fetched, div, h1, p, a, link_to, url_for, fetch

enum Msg {
    Opened { at: Location }
    Loaded { reply: Fetched }
}

class Blog {
    post: String = ""
}

app = Page(Blog(), not_found, update, opened = Msg.Opened)

@app.route("/")
fun home(blog: Blog) -> Html<Msg> {
    div {
        h1 { "My blog" }
        link_to(url_for(post, slug = "hello-world")) { "Hello, world" }
        link_to(url_for(archive, year = 2026, page = 2)) { "2026, page 2" }
    }
}

@app.route("/blog/{slug}")
fun post(blog: Blog, slug: String) -> Html<Msg> {
    div {
        h1 { slug }
        p { blog.post }
        a(href = "/") { "Home" }
    }
}

@app.route("/archive/{year}")
fun archive(blog: Blog, year: Int, page: Int = 1) -> Html<Msg> {
    h1 { "{year}, page {page}" }
}

// The view for URLs no route matches.
fun not_found(blog: Blog) -> Html<Msg> {
    h1 { "Not found" }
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

- **The view of a URL** is its route's. When no route matches, or a value does not fit its type (`/archive/abc` for an `Int`), the page shows the `view` given to `Page` (here `not_found`). A page without routes shows its `view` at every URL, as before.
- **Links** are plain `a` elements: a click on a link to one of the page's own URLs changes the page without loading it again, and so do the browser's Back and Forward buttons. Links to other URLs (the server's `/docs`, another site, `target="_blank"`, a click with Ctrl or ⌘) load as usual, and a link to a `#fragment` of the same page scrolls to it. After a change of page, the page scrolls to the top, or to the URL's fragment.
- **`url_for(view, name = value)`** gives a route's URL from its values: `url_for(post, slug = "hello-world")` is `/blog/hello-world`, and values other than the path's go in the query. It is checked when the program is built: a function that is no route, a name the route does not have, or a `{name}` of the path left out is an error. Values are encoded for the URL (`a b` becomes `a%20b`). `link_to(url, children)` is a shorthand for `a([href(url)], children)`.
- **`opened = Msg.Opened`** (optional) is the message `update` gets when the page starts and each time its URL changes, with a `Location`: `path` and `query` (decoded), `fragment`, the matching `route` as written in its annotation (`"/blog/\{slug}"` in Destrier text, empty when none) and its `params`. This is where a page loads what a URL needs. A page with `opened` and no routes handles every URL of its site itself.
- **Commands**: `go(url)` changes the page as a link does; `replace(url)` does too without a new entry in the history (for a URL that only records the state, like a search box's text); `back()` is the browser's Back.

A server that builds the page in (`Server(frontend = "web/app.dst")`) serves it at each of its routes, so a link to `/blog/hello-world` shared elsewhere opens on that page. The server's own routes come first, `/` included (a route there can redirect to a language's URL); then a browser's request (one that accepts `text/html`) for a path matching a page route gets the page, and any other path the page with a 404 status, which shows its view for unknown URLs. Requests that don't ask for HTML (`fetch`, API clients) get the server's usual answers. The page is rendered for each request as described under [Ready-made HTML for search engines](#ready-made-html-for-search-engines), starting from the route and its `opened` message: `/blog/hello-world` comes with the post's text, title and `<meta>` tags its fetches and commands set, so search engines and link previews see the post.

A page with routes loads its files from the site's root (`/destrier.js`, `/app.wasm`), since it is served at many paths. `dst build --target web` also writes `404.html`, the same page: static hosts such as GitHub Pages answer paths they have no file for with it, so deep links work there too (with a 404 status); `dst dev` does the same. Routes without values (`/about`) are rendered ahead into their own `index.html`; a route with values is rendered for the paths listed in `paths` (`paths = ["/blog/hello-world"]`). With `--api` or `--data` (see [Content while building](#content-while-building)) each one holds what its `opened` message loads; without, its first state.

### Status and redirects

A route with values matches URLs whose content may not exist: `/blog/no-such-post` matches `/blog/{slug}`. Rendered by a server, it would answer 200 with a "Not found" view, which search engines take for a page to index (a "soft 404"). The page says what the status is with the `status(code)` command, typically once the fetch for the content says it is missing:

```destrier check
from browser import Page, Html, Step, Fetched, Location, h1, fetch, title, status, replace

enum Msg {
    Opened { at: Location }
    Loaded { reply: Fetched }
}

class Blog {
    post: String = ""
    found: Bool = true
}

// `paths_from`: see "Content while building".
app = Page(Blog(), not_found, update, opened = Msg.Opened, paths_from = ["/api/paths"])

@app.route("/blog/{slug}")
fun post(blog: Blog, slug: String) -> Html<Msg> {
    if blog.found { h1 { blog.post } } else { not_found(blog) }
}

fun not_found(blog: Blog) -> Html<Msg> {
    h1 { "Not found" }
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

`page.test().open(url)` goes to a URL in a test, `opened` message included:

```destrier
from browser import Page, Html, Step, Location, h1

enum Msg {
    Opened { at: Location }
}

app = Page(0, missing, update, opened = Msg.Opened)

@app.route("/tags/{name}")
fun tag(visits: Int, name: String, page: Int = 1) -> Html<Msg> {
    h1 { "{name}, page {page} (visit {visits})" }
}

fun missing(visits: Int) -> Html<Msg> {
    h1 { "Not found" }
}

fun update(visits: Int, message: Msg) -> Step<Int, Msg> {
    Step(visits + 1)
}

page = app.test()
print(page.html())
print(page.open("/tags/destrier?page=2").html())
print(page.open("/tags/destrier").location.params)
```

```text output
<h1>Not found</h1>
<h1>destrier, page 2 (visit 1)</h1>
Map("name" -> "destrier")
```

## Testing a page

`page.test()` gives a `PageTest` that runs without a browser: `send(message)` gives the page after `update`, `submit(fields)` the page after its form read into a class was sent, `open(url)` the page after it went to a URL, `state` is its state, `location` where it is, `run` the commands the last update gave, `html()` its view as HTML text, and `click_drawing(x, y)` the page after a click on its first drawing (`canvas` of [graphics](graphics.md)) at a point of its scene. Commands are not run; send the message they would send instead, as above.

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
- **For each request, on a Destrier server.** A server built with `frontend = "web/app.dst"` renders the page for every request of `/` and of the page's `paths`: the program runs natively, makes its first fetches against the server itself (each fetch's message goes through `update`, whose own fetches run too, up to 20; as in the browser, a step's other commands, such as `title`, run before its fetches' messages come), and the HTML of the state they lead to is sent. Search engines see the blog post, not "Loading...". Those fetches carry the request's `Accept-Language` header and its `language` cookie (the default cookie of the `languages()` middleware), so a handler reading `lang: Language` answers in the visitor's language, and the page is sent with `vary: accept-language, cookie`; other cookies, such as a session's, are not passed on, so the render shows what a visitor who is not signed in sees. The page also holds what those fetches gave, so the program in the browser gets the same answers without asking again and starts in the same state; fetches after that go to the network.

```destrier check
from browser import Page, Html, Step, Fetched, div, h1, p, title, fetch

enum Msg {
    Loaded { reply: Fetched }
}

class Post {
    heading: String = "Loading..."
}

fun view(post: Post) -> Html<Msg> {
    div {
        h1 { post.heading }
        p { "Written in Destrier." }
    }
}

fun update(post: Post, message: Msg) -> Step<Post, Msg> {
    match message {
        Msg.Loaded { reply } => Step(post.with(heading = reply.body), [title(reply.body)])
    }
}

page = Page(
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

The paths of a route with values can come from the same source: `paths_from` lists URLs the build fetches, each answering a JSON array of paths. A blog keeps the list of its posts in `content/api/paths.json` (`["/blog/hello-world", "/blog/second-post"]`) and the posts beside it, and the page says `Page(Blog(), not_found, update, opened = Msg.Opened, paths_from = ["/api/paths"])` (as in the example under [Status and redirects](#status-and-redirects)).

Those paths are built along with `paths` and the routes without values. A server that builds the page in (`Server(frontend = ...)`) does not need them, since it renders every route per request; a static build with `paths_from` and no `--api` or `--data` is an error.

Each path is then rendered as a server would render it: its `opened` message, its fetches and the messages they lead to (up to 20), the title and `<meta>` tags they set. The page holds those answers, so in the browser it starts in the same state without asking again; later fetches go to the network as usual.

On a static host that matters: a link from the home page to a post fetches `/api/posts/...` from the host, which has only what the build wrote. With `--data`, add **`--copy-data`** to copy the data folder into the built folder, each file at its path, and each `.json` file also without its extension (`api/posts/hello.json` is also written as `api/posts/hello`), since a static host answers `/api/posts/hello` only with a file of exactly that name. An `index.json` is copied as it is, with a note: hosts do not answer its folder's path with it. Without `--copy-data`, the build notes that the pages fetched paths the built folder does not hold. With `--api`, those files must come from somewhere the pages can reach (or the pages fetch full URLs).

With a source, the build is strict: a `paths_from` URL that fails or does not answer a JSON array of strings, a fetch that gets no answer, or answers with a status of 400 or more, is a build error that names the page's path and the fetch (`while rendering /blog/hello, the page's fetch GET /api/posts/hello answered 404 (no file content/api/posts/hello or content/api/posts/hello.json in the data folder)`), and so is a path whose page sets `status(404)`.

Rendering ahead has limits worth knowing:

- The render is anonymous: it sends no cookies, so it shows what a visitor who is not signed in sees.
- Only fetches run ahead: timers (`after`) and local storage (`load`) wait for the browser. A path (`/api/posts`) goes to the server that renders; a full URL goes where it says.
- A render that fails, or takes more than 5 seconds, is replaced by the page as it was built, and the server logs why.
- The server keeps a few copies of the page's program running and gives each request to one that is free: one per thread of the server (one per core, at least two), started when pages are first asked for. They keep their connections to the server open between renders, and a request waits when all of them are busy, so memory stays the same however many visitors come at once (a few MB per copy). A copy that panics or takes too long is stopped, and another starts for the next request; a copy left without a request for a minute stops, giving its memory back.
- `dst dev` skips rendering ahead, to keep rebuilds quick.
- The program's own view replaces the ready-made HTML as it starts, before the browser paints, so nothing flickers; if the two differ (a page reading the clock or `random`), the program's view wins.

## What a page can use

A page runs in the browser's sandbox, on one thread, so:

- The modules that need the computer the program runs on are **build-time errors** in a page: `files`, `system`, `sql`, `server`, `http`, `security`, `mail`, `storage`, `hashing` and `uuid`. Ask a server instead, with `fetch`. `regex` works in pages, to check what is typed as it is typed.
- Everything else works: text, lists, maps and sets, `json`, `random` (seeded from the browser's random source), `path`, and `time` (`now()` reads the browser's clock; named time zones are not available, since they are read from the system's files).
- `print` writes to the browser's console, and a panic shows its message at the bottom of the page and in the console; the page keeps its last state and keeps answering events.
- Statements still run as soon as their inputs are ready, in the same order rules as anywhere else, but on one thread: there are no worker threads in a page.

## Building for the browser

The browser build needs, besides `dst`, clang with the WebAssembly target, `wasm-ld` and wasi-libc: on Debian or Ubuntu `apt install clang lld wasi-libc libclang-rt-18-dev-wasm32`; elsewhere the [wasi-sdk](https://github.com/WebAssembly/wasi-sdk), with `DESTRIER_WEB_CC` set to its `clang` (and `DESTRIER_WASI_SYSROOT` to its sysroot if that clang does not find it). A counter is about 110 KB of WebAssembly before compression.
