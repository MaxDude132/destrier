# Pages in the browser

The `browser` module and the WebAssembly build were designed with Maxime one question at a time on 2026-12-14, after the [server](web.md): the goal was to write a whole web app, page included, in Destrier.

## The Elm architecture

```text
fun view(counter: Counter) -> Html<Msg> { ... }
fun update(counter: Counter, message: Msg) -> Step<Counter, Msg> { ... }
Page(Counter(), view, update).start()
```

A page is a state, a pure view and a pure update; events become messages. This is the one UI model that needs nothing Destrier lacks. Reactive signals and components (Solid, Svelte) were rejected: they are cells whose contents change, and [nothing changes](immutability.md) in Destrier. Plain DOM calls were rejected too: they would be effects on one huge shared target, the document, so most of a page's code would be ordered one line after another, and every framework would have to be rebuilt on top. The same shape was already chosen for websockets on the server: event functions given the state, giving back the next state and what to send.

Messages are the program's own enum, so `match` in `update` must handle each of them, and the view is typed by them: a button cannot send a message the update does not know.

## Effects are commands

`update` does not fetch; it returns `Step(state, [fetch(url, Msg.Loaded)])`, and the page sends `Msg.Loaded(reply)` when the answer comes. Calling `http.get` from `update` and pausing the program until the browser answers was rejected: a page's WebAssembly can only pause with Asyncify, which makes the program about half again bigger and slower, or with JSPI, which not every browser has. Running statements on Web Worker threads was rejected too: it needs `SharedArrayBuffer`, which a server only gets by sending special COOP/COEP headers, and a page has little parallel work to gain from.

So a page runs on one thread. The concurrency model is unchanged: statements still run as soon as their inputs are ready, effects keep their order by target, and the runtime's pool, given no worker threads, runs each block's statements in order, as it always did when busy. A command is the browser's own concurrency: many fetches can be in flight, and each answer is one more message.

## No JavaScript of your own, yet

Only what the `browser` module offers reaches JavaScript: events, fetch, timers, local storage, the title. Declaring JavaScript functions (`@js("./chart.js") fun draw(...)`) was proposed and set aside for this version; a page is written in Destrier only, and what it needs most is in the module.

## What a page cannot do is a build error

Importing `files`, `sql`, `server`, `system`, `http` or `security` in a page stops the build, at the import. Letting the calls fail at run time would compile code that can never work; mapping files to local storage and `http` to `fetch` would make familiar functions behave in surprising ways (no folders, no synchronous answers). A page asks a server instead, and shares its classes with it.

## Tools: a folder, and a dev loop

`dst build --target web` writes a folder of three files that any static host serves. `dst dev` rebuilds on save and reloads the page, since that loop is most of frontend work. A single HTML file with the WebAssembly inlined was rejected: a third bigger, and the program could not be cached apart from the page.

## The head is written at build time

A page's head (`Page(..., head = Head(...))`) is Destrier, type checked like the rest, but the build reads it and writes it into index.html instead of the program adding the tags once it runs. Style sheets and scripts such as Tailwind then load before the first view, so the page does not flash unstyled, and crawlers and link previews, which never run the WebAssembly, see the title and meta tags. The price is that the head must be written out, not computed; what changes while the page runs (its title, a meta tag) goes through commands like any other effect. An HTML file copied into the head was rejected: it would work, but it is a second language beside the program, with no checking.

## A server can carry its page

`Server(frontend = "web/app.dst")` builds the page with the server and keeps it in the program, served at `/`. One command builds and runs the whole app, the page and the API share an origin (no CORS), and the page imports the classes the server reads and writes, so both sides agree on the JSON. Serving a page built on its own as static files works too; both ways were kept.

## Rendered ahead, at build time and for each request

A page made only in the browser is an empty `<div>` to search engines and link previews. Destrier renders it ahead in both places it is served: `dst build --target web` writes each listed path's first view into its HTML, and a server carrying its page renders it for each request, after the page's first fetches to that same server. Both use one renderer, the page program built natively, which answers a "render this path" event the way the browser's script asks for views. Maxime chose both over build time only (a blog post loaded from a database would show "Loading...") and per request only (a page served as static files would get nothing).

The server first started the renderer once per request. That kept each render alone, but starting a program cost more than rendering (its HTTP library, a new connection back to the server), and a crowd of visitors meant as many programs at once. The renderer now also answers "render this path" event after event, so the server keeps one per thread and hands requests to the free ones (item 154). Each render still starts from the page's first state, since `update` is pure: nothing one visitor's render does reaches the next.

The page holds the answers its first fetches got, and the program in the browser replays them instead of asking again. Since `update` is pure, the same answers lead to the same state, so the page takes over without a second request or a flash, and without the state having to be turned into JSON (it may hold functions).

## Routes look like a server's

A page with several URLs declares them as a server does: `@app.route("/blog/{slug}")` on the function giving that URL's view, its values read the same way (`{name}` parts, then the query). One way to write a URL on both sides was worth more than the alternatives' strengths: a route enum would have been checked both ways, so `url_for` makes up for it, checking each link when the program is built. A change of URL is a message to `update` (`opened`), like everything else that happens to a page, so loading a post's data is an ordinary command. Plain links to the page's own URLs work without reloading, which keeps HTML rendered ahead and trusted HTML working; a server built with the page serves it at its routes, so shared links open where they point.

## Forms are read into a class

Decided with Maxime on 2026-12-15 ([item 101](../spec-questions.md#item-101)). `on_submit_form(Msg.Saved)` reads a form's named fields into the class its message holds, the way a server's `Form<T>` reads a posted form, and a form that does not fit gives a list of problems. The compiler writes the reader, so a class a form cannot fill is reported when the program is built. Rejected: an `on_input` message for every field, and a map of texts by name, which was my pick but leaves every conversion to hand-written code.

## How it is built

The browser build is the same runtime, compiled by clang to `wasm32-wasi` with stand-ins for threads and signals (`runtime/web.h`), and linked with wasi-libc; the page's script gives it the few system calls it makes (the console, clocks, random bytes). The program and its script talk in text: an event is a line or two, and the answer is the new view and the new commands as JSON. The script compares each view with the one on screen and changes only what differs. Making the runtime work on 32-bit WebAssembly needed one change, the offset of a list's items, which is now the same on every target.
