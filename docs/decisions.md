# Decision log

Every design decision, newest areas last, with the date it was made and a link to the full record: the reasoning, the details and the alternatives rejected. The [design rationale](rationale/README.md) pages explain the larger ones in prose.

## Foundations (V1 spec)

| Decision | Date | Rejected | Record |
| --- | --- | --- | --- |
| No `async`/`await`: statements run when their inputs exist, on a thread pool | 2026-12-11 | explicit async, threads | [rationale](rationale/concurrency.md) |
| Effects ordered per target (console, file, URL); different targets run concurrently | 2026-12-11 | one global order, no order | [rationale](rationale/effects.md) |
| No mutation, no binding keyword, no rebinding | 2026-12-11 | `let`/`var`, shadowing | [rationale](rationale/immutability.md) |
| Structural types checked at compile time, stricter than TypeScript | 2026-12-11 | run-time duck typing | [rationale](rationale/shapes.md) |
| `T?` and `T ! E` with no visible wrappers; `fail error`; `Failure(e)` only in patterns | 2026-12-11 | `Option`/`Result` wrappers, exceptions | [rationale](rationale/absence-and-failure.md) |
| `?` is only a presence check; `if` needs a `Bool` or `to_bool()` | 2026-12-11 | truthiness | [rationale](rationale/shapes.md#no-truthiness) |
| `?` for absence, `!` for failure (`value!`, `value! { }`, `value ! a : b`); both at once written `!?`; `??` only for `none` | 2026-12-15 | one `?` for both, a deprecation period, `!!` fallback for failures | [item 100](spec-questions.md#item-100), [rationale](rationale/absence-and-failure.md#why--and-not--for-failures) |
| Braces, no semicolons; full words except `fun`, `Int`, `Bool` | 2026-12-11 | | [rationale](rationale/syntax.md) |
| Python-style classes, composition only | 2026-12-11 | inheritance | [rationale](rationale/objects.md) |
| Partial failure across targets accepted for V1 | 2026-12-11 | | [rationale](rationale/effects.md#what-is-not-guaranteed) |
| Reference counting; cycles impossible | 2026-12-11 | tracing GC, arenas, ownership | [rationale](rationale/memory.md) |
| Compiler in Rust with inkwell (LLVM 18) | 2026-12-11 | | [item 14](spec-questions.md#item-14) |

## Syntax and type checking

| Decision | Date | Record |
| --- | --- | --- |
| Function types `(Int) -> Int`, shorthand for a `call` method | 2026-12-11 | [item 2](spec-questions.md#item-2) |
| Operator precedence; `??` binds tighter than comparisons | 2026-12-11 | [item 3](spec-questions.md#item-3) |
| Top-level statements are the program; no `main` | 2026-12-11 | [item 4](spec-questions.md#item-4) |
| Positional arguments first, then named ones | 2026-12-11 | [item 7](spec-questions.md#item-7) |
| Ranges and `for` expressions are lazy generators | 2026-12-12 | [item 15](spec-questions.md#item-15) |
| `==` built in for basic types; other types define `equals` | 2026-12-12 | [item 16](spec-questions.md#item-16) |
| Narrowing in presence blocks, `match` arms and after exits | 2026-12-12 | [item 23](spec-questions.md#item-23) |
| Unused failures are errors | 2026-12-12 | [item 24](spec-questions.md#item-24) |
| Methods as values are bound to their object | 2026-12-12 | [item 25](spec-questions.md#item-25) |
| Lists may mix classes (runtime dispatch, shared shape inferred) | 2026-12-12 | [item 28](spec-questions.md#item-28), [item 52](spec-questions.md#item-52) |

## Code generation and runtime

| Decision | Date | Record |
| --- | --- | --- |
| `return`, `fail`, `?` inside a lazy `for` expression are errors | 2026-12-12 | [item 29](spec-questions.md#item-29) |
| Floats print as the shortest text that reads back the same | 2026-12-12 | [item 30](spec-questions.md#item-30) |
| Top-level failure exits 1, panic exits 101 | 2026-12-12 | [item 31](spec-questions.md#item-31) |
| `Int` never overflows (big integers); `Int` division by zero is a failure | 2026-12-12 | [item 32](spec-questions.md#item-32), [item 59](spec-questions.md#item-59) |
| `String.length` counts code points | 2026-12-12 | [item 33](spec-questions.md#item-33) |
| Effects inferred per compiled copy; functions followed into fields and lists | 2026-12-12 | [item 36](spec-questions.md#item-36), [item 37](spec-questions.md#item-37) |
| A generator can be consumed only once | 2026-12-12 | [item 39](spec-questions.md#item-39) |
| Reads of one file overlap; writes wait | 2026-12-12 | [item 41](spec-questions.md#item-41) |
| Only the branch that runs holds later effects back | 2026-12-12 | [item 42](spec-questions.md#item-42) |
| Early exit cancels only effects written after it | 2026-12-12 | [item 43](spec-questions.md#item-43) |
| Effects do not wait for earlier lines that may fail | 2026-12-12 | [item 44](spec-questions.md#item-44) |
| Nothing runs ahead of an early exit when it could recurse | 2026-12-12 | [item 48](spec-questions.md#item-48) |

## Language features after V1

| Decision | Date | Record |
| --- | --- | --- |
| `expose` fields: composition with the convenience of inheritance | 2026-12-12 | [item 53](spec-questions.md#item-53) |
| Enums whose variants are classes, scoped names | 2026-12-12 | [item 54](spec-questions.md#item-54) |
| Explicit generics with shape bounds | 2026-12-12 | [item 55](spec-questions.md#item-55) |
| Local named functions instead of lambdas | 2026-12-12 | [item 57](spec-questions.md#item-57) |
| `atomic { }` blocks: all or nothing | 2026-12-12 | [item 58](spec-questions.md#item-58) |
| Panics reviewed: indexing fails with `IndexError`, `Int` grows | 2026-12-12 | [item 59](spec-questions.md#item-59) |
| Implicit `self`; class functions inferred from the body | 2026-12-12 | [item 60](spec-questions.md#item-60) |
| Modules: `from a.b import x`, `private`, paths from the entry script | 2026-12-12 | [item 61](spec-questions.md#item-61) |
| Default values for parameters and fields | 2026-12-14 | [item 72](spec-questions.md#item-72) |
| Paths of fields narrow like names | 2026-12-14 | [item 75](spec-questions.md#item-75) |
| `?` in `for` expressions consumed at once; `all_or_failure()` | 2026-12-14 | [item 77](spec-questions.md#item-77) |
| `now()` waits for the work above it | 2026-12-14 | [item 78](spec-questions.md#item-78) |
| Items with effects run together when targets differ | 2026-12-14 | [item 79](spec-questions.md#item-79) |
| Optional chaining left out for now; strings may span lines | 2026-12-14 | [item 80](spec-questions.md#item-80), [item 83](spec-questions.md#item-83) |
| A block after a call fills its last `List` parameter; list items may be `if`, `?` and `for`; items convert through the item type's `from`. Page elements take attributes by name and children as a block; `dst fix` rewrites old pages | 2026-12-17 | [item 159](spec-questions.md#item-159) |
| N+1 cannot happen: rows of one query load references and relations together, however reached; `filter`/`get` comparing a column with a row's field is rewritten into one `IN` query; any other query per row of a `for` loop over rows is a compile error | 2026-12-17 | [item 161](spec-questions.md#item-161) |

## Tooling

| Decision | Date | Record |
| --- | --- | --- |
| One formatter style, no options | 2026-12-12 | [item 62](spec-questions.md#item-62) |
| Language server plus a VS Code extension | 2026-12-12 | [item 63](spec-questions.md#item-63) |
| Releases for four platforms, nightly builds, install script | 2026-12-14 | [Releasing](releasing.md) |
| Intel Macs dropped from releases; three platforms | 2026-12-16 | [Releasing](releasing.md) |
| Documentation site built with mdBook, published on GitHub Pages | 2026-12-14 | [Writing these docs](contributing/docs.md) |
| Packages from git repositories by URL: `destrier.toml`, Go-style minimal versions, `destrier.lock` checksums, allowed effects, `dst add` | 2026-12-16 | [item 151](spec-questions.md#item-151) |

## Standard library

| Decision | Date | Record |
| --- | --- | --- |
| Methods built in; modules imported by plain name; name clashes are errors | 2026-12-12 | [item 64](spec-questions.md#item-64), [item 66](spec-questions.md#item-66) |
| Maps and sets built from pairs `a -> b`, ordered by key | 2026-12-12 | [item 65](spec-questions.md#item-65) |
| Every file function in the `files` module; pure `path` module | 2026-12-12 | [item 66](spec-questions.md#item-66) |
| Random numbers are pure generator values | 2026-12-12 | [item 67](spec-questions.md#item-67) |
| Time with zones; `sleep` is a barrier | 2026-12-13 | [item 68](spec-questions.md#item-68) |
| JSON: both `Json` values and typed classes, exact key names | 2026-12-13 | [item 69](spec-questions.md#item-69) |
| HTTP: exact URL targets, status 400+ fails, simple and full forms | 2026-12-13 | [item 70](spec-questions.md#item-70) |
| Library additions from the sample programs; `system` module | 2026-12-14 | [item 73](spec-questions.md#item-73), [item 74](spec-questions.md#item-74) |
| Binary data: built-in `Bytes`, `to_text()` fails with `TextError`, bodies are bytes and take text or bytes | 2026-12-16 | [item 146](spec-questions.md#item-146) |

## Applications

| Decision | Date | Record |
| --- | --- | --- |
| SQLite and Postgres built in; schema declared in Destrier; conditions as expressions | 2026-12-14 | [item 81](spec-questions.md#item-81) |
| Generated migrations, `destructive` marks, `data` blocks, expand/backfill/contract | 2026-12-14 | [item 82](spec-questions.md#item-82) |
| Driver chosen by URL; Postgres atomic is SERIALIZABLE with retries | 2026-12-14 | [item 83](spec-questions.md#item-83) |
| Annotations and the FastAPI-style `server` module | 2026-12-14 | [item 84](spec-questions.md#item-84) |
| Deployment: Dockerfile on `debian:bookworm-slim` | 2026-12-14 | [item 85](spec-questions.md#item-85) |
| Sessions, sign-in, Argon2id, forms, CORS, rate limits | 2026-12-14 | [item 87](spec-questions.md#item-87) |
| `map_failure` plus `!` converting through `from`; enums as JSON names or tagged objects and as columns | 2026-12-14 | [item 88](spec-questions.md#item-88) |
| Pages in the browser: Elm-style `browser` module, commands from `update`, WebAssembly build, `dst dev`, `Server(frontend = ...)` | 2026-12-14 | [item 89](spec-questions.md#item-89) |
| SVG in pages: `svg`, shapes and their attributes in `browser`, made in the SVG namespace | 2026-12-14 | [item 90](spec-questions.md#item-90) |
| A page's head: `Head` given to `Page`, written into index.html at build time; `set_meta` command | 2026-12-14 | [item 91](spec-questions.md#item-91) |
| HTML the program trusts: `unsafe_html(tag, attributes, markup)`, never escaped, named so the risk shows | 2026-12-14 | [item 92](spec-questions.md#item-92) |
| `mail` module: SMTP over TLS/STARTTLS; in atomic code the final SMTP step waits for commit | 2026-12-14 | [item 93](spec-questions.md#item-93) |
| `Date` and `Instant` database columns (DATE/TIMESTAMPTZ in Postgres, text in SQLite); dates as ISO text in JSON | 2026-12-14 | [item 94](spec-questions.md#item-94) |
| Translations: `.po` read at run time, the language from request headers through `languages()` middleware, date styles plus ICU patterns | 2026-12-14 | [item 95](spec-questions.md#item-95) |
| Dates in Norwegian (Bokmål and Nynorsk), and in any language a program brings with `with_dates` | 2026-12-14 | [item 98](spec-questions.md#item-98) |
| Pages rendered ahead for search engines: at build time and per request on the server, one native renderer, fetch answers replayed | 2026-12-14 | [item 96](spec-questions.md#item-96) |
| Pages and links: `@app.route` views on a page, `url_for`, links and Back without reloads, `opened` message, servers serving deep links | 2026-12-14 | [item 97](spec-questions.md#item-97) |
| Upload validation: `Image` and file kinds read from bytes, 10 MB and 40 MP defaults, `only`/`limit` in `validate`, `store` into a served media folder | 2026-12-15 | [item 99](spec-questions.md#item-99) |
| HTML element helpers (`img`, `nav`, `textarea`, `select`...); `on_submit_form` reads a form's fields into a class | 2026-12-15 | [item 101](spec-questions.md#item-101) |
| Many-to-many relations: `List<Table>` fields with optional `through` and `back`, read as a query that adds and removes links, conditions through them about one related row per `filter` | 2026-12-15 | [item 102](spec-questions.md#item-102) |
| Translated columns: `Translated<T>` with `languages [...]` on the database, a translation table, `in(lang)` falling back to the default language, `.language(lang)` queries, JSON by fetch, migrations keeping text as the default language's | 2026-12-15 | [item 103](spec-questions.md#item-103) |
| The admin: `Server(admin = Admin(Blog))` at `/admin`, a class per table (`@admin.table`), own accounts, view methods in the browser, list with side panel, Tailwind, `can_...` methods | 2026-12-15 | [item 104](spec-questions.md#item-104) |
| Profiling: frame pointers kept by default (`DESTRIER_FRAME_POINTERS=0` to leave them out), every compiler-written function named after its function and line | 2026-12-15 | [item 109](spec-questions.md#item-109) |
| Calls inside one statement (`f(a) + f(b)`) run apart on the pool while a thread is idle, when they act on nothing; `DESTRIER_SPLIT=0` turns it off | 2026-12-15 | [item 117](spec-questions.md#item-117) |
| `with name = value { }` closes resources (anything with `close()`) after the block and on early exits; explicit, not on last use; `close()` failures make it `T ! E`; library: `temporary_folder()`, `http.Client`, `mailer.connect()` | 2026-12-16 | [item 129](spec-questions.md#item-129) |
| Tables declared in files of their own, listed in their database as `table User`; the database's file is loaded with a table that a program imports | 2026-12-16 | [item 130](spec-questions.md#item-130) |
| Uploads in S3-compatible buckets: `media` takes `Folder(path)` or a `storage.Bucket` (a shape both fit; `dst fix` rewrites `media = "..."`); `/media/` answered from the bucket through the server | 2026-12-16 | [item 135](spec-questions.md#item-135) |
| Statements, schemas and migrations built database-neutral, then written per kind of database (`Backend`: SQLite, Postgres) at compile time; `connect(URL)` holds each backend's text and picks by driver; only values, list lengths and chained queries are put together when the program runs | 2026-12-16 | [item 136](spec-questions.md#item-136) |
| Generic shapes (`type Source<T>`); `==` on lists, maps and sets; `for` over a map gives `Pair`s in key order; `Int.power` fails with `NegativeExponent` unless the exponent is a literal; `first<Int>([])`; `Int.to_string` as a function | 2026-12-16 | [item 137](spec-questions.md#item-137) |
| Classes as map keys, set items and sorted items when they have `equals` and `compare(other) -> Int`; maps order by `compare` | 2026-12-16 | [item 139](spec-questions.md#item-139) |
| Stores, shared state in memory: `store Visits: Int (limit = 1000)` declared like a database, `get`/`put`/`change`/`forget` by text key with optional expiry; writes held in atomic blocks and handlers (a clash reruns them); optional limit drops the least recently used key | 2026-12-16 | [item 140](spec-questions.md#item-140) |
| OAuth sign-in: an `oauth([google(), github(), oidc(name, issuer)], secret)` middleware handles state, PKCE and the code exchange, and the app's own callback handler gets `who: OAuthUser` and answers `SignIn`; the app links identities to its users; websockets read `SignedIn` (upgrades go through the middleware) | 2026-12-16 | [item 141](spec-questions.md#item-141) |
| Calling C libraries: `foreign "m" { fun cosine(x: Float) -> Float = "cos" }` with sized C types (`Int32`, `Size`, `Float32`, `String`, `Pointer`), `handle Name = "release"` freed after last use or by `with`, every call `T ! ForeignError` (range, NUL, `errno`, null), one target per library with `pure fun`, libraries by name, C file or library file | 2026-12-16 | [item 142](spec-questions.md#item-142) |
| Process basics: `eprint` beside `print`; `system.exit(code)` (a barrier, drops open atomic blocks); `system.run(program, arguments, ...)` gives `Output ! RunError`, a non-zero exit code being a failure, and is a barrier like `sleep`; `run_all(commands)` runs several at once as one barrier | 2026-12-16 | [item 144](spec-questions.md#item-144) |
| Postgres: atomic blocks that only read run `SERIALIZABLE READ ONLY DEFERRABLE` (no predicate locks); "out of shared memory" (53200) runs the block again; a failed statement in an atomic block is undone alone (statement savepoints, except plain `SELECT`s), so the block's other writes commit as on SQLite | 2026-12-16 | [item 145](spec-questions.md#item-145) |
| Regular expressions in linear time with RE2's syntax (`regex` module), written as raw strings `r"..."` (a literal of the whole language); `hashing` module (SHA-2, SHA-3, MD5, SHA-1, HMAC) of text; UUIDs as a `Uuid` class (`random`, `time_ordered`, `parse`) that JSON, database columns (`UUID` in Postgres), route parameters and the admin know | 2026-12-16 | [item 147](spec-questions.md#item-147) |
| Tests: `@test` on a function, a soft built-in `expect(condition)` showing both sides of a comparison, `dst test` finding tests in every `.dst` file and running each in its own process, in parallel, with fresh databases of the declared kind; no fixture system | 2026-12-16 | [item 148](spec-questions.md#item-148) |
| Logging: named `Logger` objects (`name`, `fields`, `level`, `format`, `output`) with `debug`/`info`/`warning`/`error`; text on a terminal, JSON lines otherwise; standard output by default (standard error or a file by parameter); held like `print` in atomic blocks; `DESTRIER_LOG_LEVEL`/`DESTRIER_LOG_FORMAT` as defaults the code overrides; the server's request lines through `Server(logger = ...)`, on by default | 2026-12-16 | [item 149](spec-questions.md#item-149) |
| Background jobs `@app.job(retries = 3)` queued with `job.later(...)`/`job.after(delay, ...)` once the handler succeeds; kept in memory or in `Server(jobs = Shop)`'s tables; schedules as typed values `@app.schedule(Every(minutes = 5))`, `Daily`, `Weekly`, `Monthly`; failed runs undone and retried with backoff, then kept as failed | 2026-12-16 | [item 150](spec-questions.md#item-150) |
| (Removed on 2026-12-23, [item 347](spec-questions.md#item-347)) MySQL and MariaDB: `mysql(url)` and `mariadb(url)` backends (or `connect` with `mysql://`, `mariadb://`), each writing its own SQL, spoken natively; tables `utf8mb4_bin` so text compares exactly; blocks `SERIALIZABLE`, a deadlock running them again | 2026-12-16 | [item 152](spec-questions.md#item-152) |
| Effects wait for every earlier statement of their block holding a `return` or `fail` written out (a guard clause), whatever their target; `!` and `?` keep item 44's rule (issue #143) | 2026-12-16 | [item 153](spec-questions.md#item-153) |
| Vector columns: `embedding: Vector(1536) (index)` with each database's own vectors (pgvector on Postgres, exact on SQLite and Redis); `order_by(Doc.embedding.distance(v))`, `l2_distance`, `inner_product`, distances compared in conditions; approximate indexes only when asked (on SQLite and Redis an HNSW graph the program keeps, [item 179](spec-questions.md#item-179)) | 2026-12-16 | [item 155](spec-questions.md#item-155) |
| (Removed on 2026-12-23, [item 347](spec-questions.md#item-347)) MongoDB: one more backend (`mongo(url)`, `connect` with `mongodb://`) with the same table functions; raw SQL, views and triggers only where every backend has them, `Shop.command(json)` only on `mongo(...)`; `Int` ids; real transactions on a replica set; `$jsonSchema` validators and unique indexes, with migrations | 2026-12-16 | [item 156](spec-questions.md#item-156) |
| Redis: `database Cache on redis(url) { table Visit {...}  list Inbox(user: Int): Message }` holds tables (the functions of every backend; filters narrowed by a set of ids per column value) and typed keys (value, counter, list, set, hash, channel; parameters make families, `Inbox(5)` is `Inbox:5`), values as JSON, `run(words)` for any command; channel handlers `@Cache.on(News)` and `listen()` loops; writes held until an atomic group commits (`MULTI`/`EXEC`, read keys watched, a clash reruns); `store X: T on redis(url)` keeps a store in Redis | 2026-12-16 | [item 157](spec-questions.md#item-157) |
| Graphics: `App(state, draw, update, on_frame = ...)` in the Elm style of pages; `draw` gives a scene of 2D shapes with 3D views among them (`scene3d { cube() }`); WebGPU everywhere (wgpu-native and SDL3 loaded at start on the desktop, `navigator.gpu` in a page), WebGL2 fallback later; scenes now, widgets later; `sound` a module of its own | 2026-12-18 | [item 178](spec-questions.md#item-178) |
| Graphics stage 2: outlines, rounded corners, concave polygons, lines, sprites and sprite sheets from `asset("x.png")` (read at build time, embedded on desktop and web), an image atlas; planes, meshes, materials (specular, emissive, textures), suns and lamps lit per pixel on the GPU; `scene_text` for tests | 2026-12-19 | [item 183](spec-questions.md#item-183) |
| Graphics stage 3: `model(asset("x.glb"))` draws glTF 2.0 models (cgltf; nodes, normals, base color and image, roughness, double-sided); `on_click` on 3D solids and models goes to the solid drawn nearest at the pointer, found by the runtime from the drawn triangles (also in `app.test()`) | 2026-12-19 | [item 188](spec-questions.md#item-188) |
| Graphics stage 4: a page draws an app with WebGL2 when the browser has no WebGPU (same triangles, lights, images and clicks; nothing changes for the program) | 2026-12-19 | [item 189](spec-questions.md#item-189) |
| Graphics stage 5: `label`, `paragraph`, `text_size` and `label3d` draw text laid out by the runtime (distance-field glyphs in the atlas, DejaVu Sans by default, fonts as bytes) | 2026-12-19 | [item 190](spec-questions.md#item-190) |
| Graphics stage 6: `canvas(scene, width, height)` shows a scene in a page as an `Html<M>` element, its clicks sent to the page's `update` | 2026-12-19 | [item 191](spec-questions.md#item-191) |
| Graphics stage 7: the `sound` module: `play`, `stop` and `volume` commands for apps and pages (`perform` and `wait` in other programs), WAV and Ogg Vorbis mixed by the runtime, named channels, SDL3 or Web Audio | 2026-12-19 | [item 192](spec-questions.md#item-192) |
| Graphics stage 8: `dst bundle` (a macOS `.app` or a Linux folder with a menu entry, holding SDL3 and wgpu-native and the icon) and `dst dev` opening an app's window again after each save | 2026-12-19 | [item 193](spec-questions.md#item-193) |
| Apps keep data between runs with `save`, `load` and `remove` (local storage in a page, one file per key in the app's data folder on the desktop); `app.test(storage = ...)` runs `run` and keeps storage in memory | 2026-12-19 | [item 194](spec-questions.md#item-194) |
| Apps read the clock with `clock(done)` and hear `on_show`/`on_hide` (minimized, tab left, page left, window closing); sounds wait while hidden; tests set the clock | 2026-12-19 | [item 195](spec-questions.md#item-195) |
| Apps have timers: `after(milliseconds, message)` and `App(every = (state) -> [Every(milliseconds, message)])`, steady and without bursts; tests step time with `wait` | 2026-12-19 | [item 196](spec-questions.md#item-196) |
| `Int` and `Float` gain `to_short()`/`to_short_with(digits)` (`1.23M`, `4.71Qa`, `1e36`); no big-number type yet | 2026-12-19 | [item 197](spec-questions.md#item-197) |
| Graphics stage 9a: the `ui` module, one widget set for every target (`App(state, view, update)` with `view -> Ui<M>`); on the web widgets become semantic HTML with one generated CSS class per `Style`; `Style` values and a `Theme` (with `dark_theme`) instead of CSS classes; raw HTML only behind a per-target fallback; `dst fix` then removal of `browser` elements at stage 9f; library modules pass on what they import | 2026-12-19 | [item 198](spec-questions.md#item-198) |
| Graphics stage 9b: `ui` apps open a window natively, laid out as the web build's CSS lays them out (flexible rows and columns, wrapping, scrolling areas cut off, routes); `graphics` gains `clip` and wheel events; the browser build leaves the desktop part out | 2026-12-19 | [item 199](spec-questions.md#item-199) |
| Graphics stage 9c: inputs (`text_field`, `text_area`, `checkbox`, `choice`, `slider`) kept in the state; on the desktop focus, caret, selection and clipboard kept by the renderer; `graphics` gains `on_key`, `on_text`, `copy`, `paste` | 2026-12-19 | [item 200](spec-questions.md#item-200) |
| Graphics stage 9d: `grid`, `table`, `lazy_list` (fixed row height, only rows in sight built in a window), `switch`, `select`, `menu`, `dialog`, `toast`; dialogs and toasts shown while the view gives them, menus kept open by the renderer | 2026-12-19 | [item 201](spec-questions.md#item-201) |
| Graphics stage 9e: `rich_text` with spans, `markdown` parsed into widgets (HTML escaped), `drawing(scene)`, `video`, `audio`, and raw HTML only through `on_target(web = web_html(...), other = ...)` | 2026-12-19 | [item 202](spec-questions.md#item-202) |
| Graphics stage 9f: `dst fix` rewrites pages written with HTML elements into widgets, whole files only, CSS classes as empty style functions; examples, benchmark and docs moved to `ui` | 2026-12-19 | [item 203](spec-questions.md#item-203) |
| Graphics stage 9g: programs no longer import the browser module's elements, attributes, `Page` or `Html` (an error naming `dst fix`); features with no widget kept in the browser module, unexported; admin views give widgets | 2026-12-19 | [item 204](spec-questions.md#item-204) |
| `fetch` in a window: graphics `fetch` on a thread beside the app, `App(server = ...)` for paths, `fetched()`/`answer()` in tests | 2026-12-19 | [item 205](spec-questions.md#item-205) |
| Images from URLs in a window: graphics `download`, images read once by source, sized as a browser's `img` | 2026-12-19 | [item 206](spec-questions.md#item-206) |
| Links to other sites in a window open in the system's browser (`open_url`), web, mail and phone URLs only | 2026-12-19 | [item 207](spec-questions.md#item-207) |
| Video and sound in a window, decoded by the `ffmpeg` program; graphics players (`play_media`...), ui controls; `dst bundle` ships ffmpeg from `DESTRIER_FFMPEG` | 2026-12-19 | [item 208](spec-questions.md#item-208) |
| Italic (slanted), tooltips, nested menus and input methods in a window | 2026-12-19 | [item 209](spec-questions.md#item-209) |
| Screen readers in a window, through AccessKit in a library loaded at run time | 2026-12-19 | [item 210](spec-questions.md#item-210) |
| `dst fix` rewrites tables, selects, labels and other input kinds into widgets | 2026-12-19 | [item 211](spec-questions.md#item-211) |
| A window takes its icon and language from the head; status and meta stay web-only | 2026-12-19 | [item 212](spec-questions.md#item-212) |
| `dst` on Windows: MinGW-w64's GCC for programs, Windows releases and `install.ps1`; `--target windows` cross-builds; no databases or servers there yet | 2026-12-19 | [item 213](spec-questions.md#item-213) |
| A type parameter hides only the types of its own file: classes named `A`, `B`, `T` no longer clash with `Pair` or library generics | 2026-12-21 | [item 249](spec-questions.md#item-249) |
| Websocket client: `http.WebSocket`, and `open_socket`/`send_socket`/`close_socket` commands in pages and apps, sockets named by URL | 2026-12-21 | [item 250](spec-questions.md#item-250) |
| Defaults on inner functions; the right sides of `\|\|` and `&&` and match guards narrow; lists and map values of different classes join; `Self` in shapes (`==` through shapes, different classes never equal); files pass on imports unless `private from` | 2026-12-21 | [item 251](spec-questions.md#item-251) |
| Widget animations as styles: `transition`, `appear`, `animation` (`Transition`, `Animation`, `Ease`), and `shift_x`, `shift_y`, `scale`, `rotate`; CSS on the web, a clock ticking only while something moves in a window | 2026-12-21 | [item 252](spec-questions.md#item-252) |
| Widget apps take a fixed `canvas` as graphics apps do: crisp text in a window, the root scaled by the page's script on the web | 2026-12-21 | [item 253](spec-questions.md#item-253) |
| Scroll bars in windows: a thin bar on every area holding more than shows, its thumb dragged, the bar pressed to move a page | 2026-12-21 | [item 254](spec-questions.md#item-254) |
| `label3d(crisp = true)`: whole pixels to the em where the label stands, letters on whole pixels | 2026-12-21 | [item 255](spec-questions.md#item-255) |
| A dialog in a page takes the keyboard's focus when shown, keeps Tab in it, and gives the focus back when it closes | 2026-12-22 | [item 276](spec-questions.md#item-276) |
| A `menu`'s `style` is its button's on every target; `content`, `list_style`, `align`, and `menu_item(style)` | 2026-12-22 | [item 277](spec-questions.md#item-277) |
| A page's browser build is written in cached parts, unchanged code comes whole from the cache, and its renderer leaves the desktop half of `ui` out | 2026-12-22 | [item 278](spec-questions.md#item-278) |
| A page's routes answer every client that does not refuse HTML (`*/*`, no `Accept`); unknown paths give the page only to clients naming `text/html` | 2026-12-22 | [item 279](spec-questions.md#item-279) |
| Methods that only exist for some lists (`contains`, `sorted`, `join`...) can be taken as functions | 2026-12-22 | [item 295](spec-questions.md#item-295) |
| `==` compares two pairs part by part | 2026-12-22 | [item 296](spec-questions.md#item-296) |
| Pairs and lists of keys are keys: map keys, set items, `sorted()` | 2026-12-22 | [item 297](spec-questions.md#item-297) |
| Generators have `any`, `all`, `find` and `count` | 2026-12-22 | [item 298](spec-questions.md#item-298) |
| Lists have `flat_map` and `flatten` | 2026-12-22 | [item 299](spec-questions.md#item-299) |
| `Mood.variants()` lists the variants of an enum without fields | 2026-12-22 | [item 300](spec-questions.md#item-300) |
| A command-line field gives its short name in the class, `mood: Mood? = option(none, short = "o")`; the first field with a letter keeps it | 2026-12-22 | [item 301](spec-questions.md#item-301) |
| `dst format` keeps comments between the items of a list or a call | 2026-12-22 | [item 303](spec-questions.md#item-303) |
| A page of widgets is rendered ahead whatever it imports from `ui` | 2026-12-22 | [item 304](spec-questions.md#item-304) |
| `dst` takes a clang that has the WebAssembly runtime library | 2026-12-22 | [item 305](spec-questions.md#item-305) |
| Ctrl-C, SIGTERM, `exit` and a panic close what `with` blocks opened | 2026-12-22 | [item 306](spec-questions.md#item-306) |
| `icon_dark` and `icon_tinted` in `[bundle.ios]` | 2026-12-22 | [item 307](spec-questions.md#item-307) |
| `sound.ready()` says whether sound can be heard | 2026-12-22 | [item 309](spec-questions.md#item-309) |
| `play(..., after = seconds)` and `queue` join sounds to the sample | 2026-12-22 | [item 310](spec-questions.md#item-310) |
| `tune` changes a sound while it plays; `tone` makes one | 2026-12-22 | [item 311](spec-questions.md#item-311) |
| Long work runs beside the app with `work(compute, done)`: a thread in a window, a copy of the program in a Web Worker in a page; the sound is mixed in an AudioWorklet | 2026-12-22 | [item 312](spec-questions.md#item-312) |
| A drawing among widgets takes the events of a graphics app, `on_pointer` tells fingers apart by an id, and `ui.App(on_key)` hears the keys no widget uses | 2026-12-22 | [item 313](spec-questions.md#item-313) |
| `fullscreen`, `pointer_lock` and `preferences` are commands, with an event each for what the person changes | 2026-12-22 | [item 314](spec-questions.md#item-314) |
| 3D shapes (`cylinder`, `torus`, `capsule`, `tube` and others) are solids of their own, made in C; `mesh` takes `smooth`, `normals` and `places` | 2026-12-22 | [item 315](spec-questions.md#item-315) |
| Shadows come from the scene's main light, when asked with `Light(shadows = true)`; see-through solids are drawn last, the farthest first | 2026-12-22 | [item 316](spec-questions.md#item-316) |
| Fog, glow, metalness and roughness, filmic tone, spots, 3D lines and sprites are all asked for: scenes without them look as before | 2026-12-22 | [item 317](spec-questions.md#item-317) |
| `+` on lists adds in place when nothing else holds the left one; `instances` draws one solid at many places | 2026-12-22 | [item 318](spec-questions.md#item-318) |
| The arms of enum variants that a program never makes are left out of it, so a page without drawings has no drawing engine | 2026-12-22 | [item 319](spec-questions.md#item-319) |
| Dividing by what works out to a number other than zero, or by `x.maximum(1)`, cannot fail; functions with default parameters can be passed as functions | 2026-12-22 | [item 320](spec-questions.md#item-320) |
| `option(..., heading = "Details")` groups a command line's options in the help | 2026-12-22 | [item 321](spec-questions.md#item-321) |
| `choice(look = ChoiceLook.Buttons)`, `Style.window_height` and `short`, `Theme.fonts` | 2026-12-22 | [item 322](spec-questions.md#item-322) |
| `fitted_drawing` is given its width; a page draws a drawing again only when it changed and shows | 2026-12-22 | [item 323](spec-questions.md#item-323) |
| A window lays itself out once for each event | 2026-12-22 | [item 324](spec-questions.md#item-324) |
| `Location.origin`; `share` tells what it did; `copy_text` and `can_share_files` | 2026-12-22 | [item 325](spec-questions.md#item-325) |
| `encode` writes samples as FLAC or WAV; `sound_role` says sound is what an app is for | 2026-12-22 | [item 326](spec-questions.md#item-326) |
| Served files are packed ahead with gzip, answered with a 304 when unchanged, and kept as `cache_control` says | 2026-12-22 | [item 327](spec-questions.md#item-327) |
| Homebrew's SDL3 and wgpu-native are found on a Mac | 2026-12-22 | [item 328](spec-questions.md#item-328) |
| `dst test` finds modules from the same folder, whichever tests are asked for | 2026-12-22 | [item 330](spec-questions.md#item-330) |
| A list holding only `none` compiles; what a function captures is found by place, not by name | 2026-12-22 | [item 331](spec-questions.md#item-331) |
| A program may give its own functions the names of built-ins, in the entry script as in modules | 2026-12-22 | [item 332](spec-questions.md#item-332) |
| The `zip` module: `zip_bytes`, `unzip`, `crc32`, in pages too | 2026-12-22 | [item 333](spec-questions.md#item-333) |
| `save(key, value, done)` tells whether the value was kept | 2026-12-22 | [item 334](spec-questions.md#item-334) |
| `app.test(storage, storage_full)` answers `load`, `save` and `remove` in `ui` and `browser` | 2026-12-22 | [item 335](spec-questions.md#item-335) |
| `fold(none, f)`, and generic views whose local functions name the type around them, build | 2026-12-23 | [item 337](spec-questions.md#item-337) |
| A list returned, bound or given as a default converts its items with `from`, as an argument does | 2026-12-23 | [item 338](spec-questions.md#item-338) |
| Control characters in a page's address stay encoded until its parts are read | 2026-12-23 | [item 339](spec-questions.md#item-339) |
| A page's head takes `asset(...).to_base64()`, and names the fonts written in the program | 2026-12-23 | [item 340](spec-questions.md#item-340) |
| `choice(style_of, label_style)`: a style for each option, and for the label | 2026-12-23 | [item 341](spec-questions.md#item-341) |
| `items.group_by(key)` gives a map, ordered by key; `first.zip(second)` a list of pairs, as long as the shorter | 2026-12-23 | [item 342](spec-questions.md#item-342) |
| `map` and `filter` over a nested function without effects run on several cores | 2026-12-23 | [item 343](spec-questions.md#item-343) |
| A list, map or set in a field that is not read again is added to in place | 2026-12-23 | [item 344](spec-questions.md#item-344) |
| Type arguments and type parameters may end with a comma | 2026-12-23 | [item 345](spec-questions.md#item-345) |
| `dst graph` shows the code that compiler-written code stands for | 2026-12-23 | [item 346](spec-questions.md#item-346) |
| MySQL, MariaDB and MongoDB are gone from the language: databases are SQLite, Postgres and Redis; importing `mysql`, `mariadb` or `mongo`, or a `mysql://`, `mariadb://` or `mongodb://` address, is a compile error saying so | 2026-12-23 | [item 347](spec-questions.md#item-347) |
| `encode` writes MP3 and Ogg Vorbis files, with encoders of its own | 2026-12-23 | [item 348](spec-questions.md#item-348) |
| Middleware runs for every file the server sends | 2026-12-23 | [item 349](spec-questions.md#item-349) |
| A `Color` is compared, printed and sorted | 2026-12-23 | [item 350](spec-questions.md#item-350) |
| `files` copies, moves, describes and reads files line by line | 2026-12-23 | [item 351](spec-questions.md#item-351) |
| Methods of generic classes have type parameters of their own | 2026-12-23 | [item 352](spec-questions.md#item-352) |
| List patterns (`[first, ..rest]`), and `Point { x, y } = point` with the patterns of `match` | 2026-12-23 | [item 353](spec-questions.md#item-353) |
| `private` on a class's fields and methods keeps them to their file | 2026-12-23 | [item 354](spec-questions.md#item-354) |
| Queries have `sum`, `average`, `minimum`, `maximum` and `values`; the compiler groups them, there is no `group_by` | 2026-12-23 | [item 355](spec-questions.md#item-355) |
| A `for` loop that only creates rows inserts them together | 2026-12-23 | [item 356](spec-questions.md#item-356) |
| `Table.create_or_update(...)` finds the row by the table's only unique column | 2026-12-23 | [item 357](spec-questions.md#item-357) |
| Raw SQL takes window functions and `WITH RECURSIVE` | 2026-12-23 | [item 358](spec-questions.md#item-358) |
| `Decimal` for exact amounts, text in JSON, and `price: Decimal(2)` in databases | 2026-12-23 | [item 359](spec-questions.md#item-359) |
| `format_number`, `format_money` and `format_percent` write numbers as each language does | 2026-12-23 | [item 360](spec-questions.md#item-360) |
| `within(limit, work)` and `first_of(works)` put a time limit on any work | 2026-12-23 | [item 361](spec-questions.md#item-361) |
| Mail attachments, `post_form` for forms with files, and the `csv` module | 2026-12-23 | [item 362](spec-questions.md#item-362) |
| The server counts its requests once `metrics` is imported; traces are turned on by the standard `OTEL_` variables | 2026-12-23 | [item 363](spec-questions.md#item-363) |
| Route answers are compressed by `compress()`, middleware the program chooses | 2026-12-23 | [item 364](spec-questions.md#item-364) |
| Dates, tabs and progress bars are widgets of `ui`; charts are a module of widgets, `charts` | 2026-12-23 | [item 365](spec-questions.md#item-365) |
| Drawn text has emoji and right-to-left scripts, with characters its font lacks from the system | 2026-12-23 | [item 366](spec-questions.md#item-366) |
| 3D models are drawn at a moment of their animations, given by the app; `Material(normal_map = ...)` | 2026-12-23 | [item 367](spec-questions.md#item-367) |
| The debugger works out conditions and watches itself, from the values the program sends, and never calls the program's code | 2026-12-23 | [item 368](spec-questions.md#item-368) |
| A `@benchmark` function is measured by `dst bench`; when it gives a function, that one is measured and the rest is its setup | 2026-12-23 | [item 369](spec-questions.md#item-369) |
| The REPL compiles the session as one program at each entry: bindings run again, other statements once | 2026-12-23 | [item 370](spec-questions.md#item-370) |
| `network` listens on this machine's own address unless told otherwise, and all its operations keep the order written | 2026-12-23 | [item 371](spec-questions.md#item-371) |
| `[web] offline = true` keeps a page's own files and the pages seen, never what `fetch` got | 2026-12-23 | [item 372](spec-questions.md#item-372) |
| `record(done)` hears the microphone until `stop_recording()`; `sound.record(length)` waits, for programs | 2026-12-23 | [item 373](spec-questions.md#item-373) |
| `App(menus = ...)` is a function to `menu` widgets: the system's bar on a Mac, drawn elsewhere; items take a `shortcut` | 2026-12-23 | [item 374](spec-questions.md#item-374) |
| `updates`: an app checks, installs and restarts its newer version, signed with ES256; `[update]` in destrier.toml, `pack` for the site | 2026-12-23 | [item 375](spec-questions.md#item-375) |
| Emails are written with widgets (`html = column { ... }`), not HTML; a widget an email cannot show is a compile error | 2026-12-23 | [item 379](spec-questions.md#item-379) |
| The admin on phones as on desktops: rows as cards, a menu, panels over panels, Back closes them; its styles built in instead of Tailwind's CDN; `history`, `groups`, `related`; bulk delete, CSV, home page | 2026-12-24 | [item 387](spec-questions.md#item-387) |
| `sides` sets the detail of round solids (48 as before); a solid's shape is kept on the GPU from the second frame that shows it | 2026-12-24 | [item 388](spec-questions.md#item-388) |
| `new_tab = true` on `link` and on `button` with `to` opens the address in a new tab, without `window.opener` | 2026-12-24 | [item 389](spec-questions.md#item-389) |
| A request's `url` is its path alone, in `app.test` as over the network | 2026-12-24 | [item 390](spec-questions.md#item-390) |
| What is typed and clicked in a page before its program runs is done again once it does | 2026-12-24 | [item 391](spec-questions.md#item-391) |
| `disclosure(title, open, on_toggle) { ... }` shows and hides a part of the page, and tells screen readers | 2026-12-24 | [item 394](spec-questions.md#item-394) |
| An admin class names its table with `title` (`label` still works without a `label` method); rows are not named by a column with a default | 2026-12-24 | [item 398](spec-questions.md#item-398) |
| `mood.name()` and `Mood.named(text)` for enums without fields | 2026-12-25 | [item 400](spec-questions.md#item-400) |
| JSON reads and writes `Map<Int, T>`, its keys as text | 2026-12-25 | [item 401](spec-questions.md#item-401) |
| A class of command-line options shared by several; `only_with` for options that exclude the others | 2026-12-25 | [item 402](spec-questions.md#item-402) |
| A `Float`'s functions give the same digits on every system and in a page | 2026-12-25 | [item 403](spec-questions.md#item-403) |
| `encode_wav` makes a FLAC, MP3 or Ogg file from a WAV file | 2026-12-25 | [item 404](spec-questions.md#item-404) |
| A theme's `card` color; thin scroll bars in the text's color, `scroll_color` | 2026-12-25 | [item 405](spec-questions.md#item-405) |
| `zoom` lays a widget out larger or smaller; `scale` only draws it so | 2026-12-25 | [item 406](spec-questions.md#item-406) |
| A grid with a height shares it by the `grow` of its widgets, a row taking the largest | 2026-12-25 | [item 407](spec-questions.md#item-407) |
| Painted frames (`Frame`), pictures cut to fill their box (`Fit.Cover`), `max_window_height` | 2026-12-25 | [item 408](spec-questions.md#item-408) |
| `under` holds styles for the width of the widget's own place | 2026-12-25 | [item 412](spec-questions.md#item-412) |
| Client addresses from a number of trusted proxies, none by default | 2026-12-25 | [item 419](spec-questions.md#item-419) |
| `limit = Limit(...)` on a route; counts kept elsewhere by a function | 2026-12-25 | [item 420](spec-questions.md#item-420) |
| `Form<T> ! FormProblems` gives a handler the form that does not fit | 2026-12-25 | [item 421](spec-questions.md#item-421) |
| Pages rendered with the visitor's cookies only with `personal_pages = true` | 2026-12-25 | [item 422](spec-questions.md#item-422) |
| Handlers answer `ui` widgets as plain HTML (`PlainPage`), with no template language | 2026-12-25 | [item 424](spec-questions.md#item-424) |
| `html` reads a page into a tree and never fails | 2026-12-26 | [item 426](spec-questions.md#item-426) |
| `unique (a, b)` has no condition: rows with `none` are never equal | 2026-12-26 | [item 428](spec-questions.md#item-428) |
| Errors go to Sentry by `SENTRY_DSN`, without personal data and without a setting to add it | 2026-12-26 | [item 429](spec-questions.md#item-429) |
| WebP comes from libwebp, bundled like SQLite | 2026-12-26 | [item 430](spec-questions.md#item-430) |
| Links that work once are tied to what they change, with no table of tokens | 2026-12-26 | [item 431](spec-questions.md#item-431) |
| A class asks for a written `equals` or `compare` by declaring it without a body | 2026-12-26 | [item 437](spec-questions.md#item-437) |
| Enums are ordered by variant, then fields, and can be map keys, with nothing to declare | 2026-12-26 | [item 437](spec-questions.md#item-437) |
| Patterns joined by `\|` bind no names | 2026-12-26 | [item 438](spec-questions.md#item-438) |
| File permissions are written `rwxr-xr-x`, not in octal | 2026-12-26 | [item 439](spec-questions.md#item-439) |
| What a C function writes through a pointer comes back as fields of a struct | 2026-12-26 | [item 440](spec-questions.md#item-440) |
| A TOML document keeps its text, and changes touch only their own bytes | 2026-12-26 | [item 441](spec-questions.md#item-441) |
| `under_around` follows the nearest widget around with `under`, not a named place | 2026-12-26 | [item 449](spec-questions.md#item-449) |
| `security_headers` lets the scripts Destrier writes in a page run, by their hashes | 2026-12-26 | [item 445](spec-questions.md#item-445) |
| Requests that a proxy and the server could read differently are refused, never guessed at | 2027-01-01 | [item 457](spec-questions.md#item-457) |
| `purpose` says what a sealed token is for; sessions have their own | 2027-01-01 | [item 458](spec-questions.md#item-458) |
| A package runs other programs only with `programs`, and reads the device with `device` | 2027-01-01 | [item 460](spec-questions.md#item-460) |
| A password is not sent to Postgres without encryption, unless the URL says `sslmode=disable` | 2027-01-01 | [item 461](spec-questions.md#item-461) |

New decisions are added to [every decision in detail](spec-questions.md) as they are made; add a line here for each.
