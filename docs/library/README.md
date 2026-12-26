# Standard library reference

Destrier's standard library comes in two parts.

**Built in, no import.** Methods on the built-in types, and the few global functions (`print`, `read_line`, `panic`):

- [Text, lists and numbers](text-lists-numbers.md): `String`, `List<T>`, generators, `Int`, `Float`, `BigFloat` (the `bignum` module), `Bool`, the global functions and the built-in error classes.
- [Maps, sets and pairs](maps-sets-pairs.md): `Map<K, V>`, `Set<T>` and `Pair<A, B>` (`a -> b`).

**Modules, imported by name.** `from json import parse`, with no prefix:

- [Regular expressions](regex.md): the `regex` module (patterns in RE2 syntax matched in linear time: finding, checking, replacing, splitting, named groups; literal patterns checked by the compiler), and raw strings `r"..."` to write them.
- [Hashes and UUIDs](hashes-and-ids.md): the `hashing` module (SHA-2, SHA-3, MD5 and SHA-1 in hexadecimal, HMAC signatures) and the `uuid` module (`Uuid`: random and time-ordered UUIDs, read and written by JSON, database columns and routes).
- [Files and paths](files-and-paths.md): the `files` module (reading, writing, appending, deleting, folders) and the `path` module (pure helpers on path text).
- [Random numbers and time](random-and-time.md): the `random` module (seeded generators as values) and the `time` module (instants, durations, dates, time zones, `now` and `sleep`).
- [JSON](json.md): the `json` module, typed (`parse<User>`, `to_json`) and untyped (the `Json` enum).
- [HTTP](http.md): the `http` module (`get`, `post`, `put`, `delete`, `send`).
- [HTML pages](html.md): the `html` module (`read_html`, `decode_html`, `unescape`).
- [Connections and packets](network.md): the `network` module (TCP connections with or without TLS, listening on a port, UDP packets).
- [Web servers](server.md): the `server` module (FastAPI-style apps: routes declared with annotations, parameters read and checked from the request, JSON answers, dependencies, middleware, websockets, OpenAPI docs, forms and uploads checked by their bytes, a media folder, sessions and signing in, CORS, rate limits).
- [Widgets: one interface for every target](ui.md): the `ui` module (one widget set for every target: layout, text, images, buttons and links, structure widgets, `Style` values and a `Theme` with dark mode, Elm style apps with routes and a head; on the web, semantic HTML with a generated stylesheet, rendered ahead; `app.test()` clicking widgets).
- [Charts](charts.md): the `charts` module (columns, lines and rings from numbers, as widgets for pages and windows, and the numbers as a table).
- [Pages in the browser](browser.md): the `browser` module (Elm-style pages compiled to WebAssembly: HTML and SVG views, events as messages, forms read into a class, commands for fetch, uploads, timers and local storage, routes and links, the page's head, HTML rendered ahead for search engines, `page.test()`).
- [Graphics: apps that draw](graphics.md): the `graphics` module (apps in a window or a page's canvas, Elm style: 2D shapes, lines and sprites and lit 3D solids and glTF models in one scene, text in 2D and 3D, clicks on all, images embedded with `asset`, drawn with the GPU through WebGPU, keys, pointer and clicks as messages, `app.test()`).
- [Sound](sound.md): the `sound` module (WAV and Ogg Vorbis files played and mixed by the runtime, as commands of apps and pages or from a program of its own: `play`, `stop`, `volume`, channels, loops; SDL3 on the desktop, Web Audio in a browser).
- [MIDI files](midi.md): the `midi` module (notes, tempo and instruments written to standard MIDI files, and read back).
- [The phone's features](device.md): commands of apps and pages for the phone (haptics, the share sheet, secrets kept in the Keychain or encrypted by the Android Keystore, where the phone is, photos from the camera or the photo picker, push notifications), with the `device` module's values; Android, iOS, and pages and the desktop where they can.
- [The admin](admin.md): the `admin` module (pages at `/admin` that list, search, filter, sort and edit every table of a database; accounts from `dst admin user add`; a class per table to change columns, checks, permissions, actions and views).
- [Images](images.md): the `images` module (PNG, JPEG and WebP images resized for thumbnails: `fit`, `cover`, `resize`, `image_info`; phone photos turned upright).
- [CSV tables](csv.md): the `csv` module (`parse_rows`, `parse_records`, `to_csv`; in pages too).
- [TOML settings](toml.md): the `toml` module (`parse`, `Document`, `Toml`): settings files, read and changed without losing their comments; in pages too.
- [Apps that update themselves](updates.md): the `updates` module (`check`, `install` and `restart` in an app made with `dst bundle`, `pack` for the files of its site).
- [ZIP archives](zip.md): the `zip` module (`zip_bytes`, `unzip`, `crc32`; in pages too).
- [Validation](validation.md): the `validation` module (`Invalid`, what a class's `validate` fails with, in servers and pages alike).
- [Security](security.md): the `security` module (password hashes with Argon2id, random tokens, sealed tokens, JSON Web Tokens, signatures).
- [Signing in with Google, GitHub and others](oauth.md): the `oauth` module (a middleware for OAuth 2 and OpenID Connect sign-in, with state, PKCE and ID token checks; the app's handler links the identity to its users).
- [Push notifications from a server](push.md): the `push` module (notifications sent to the app's phones through Apple's push service and Firebase Cloud Messaging, and to pages through their browser's, with the tokens apps get from `ask_push`).
- [Mail](mail.md): the `mail` module (email through an SMTP server, over TLS or STARTTLS, with sign-in; messages made of widgets, or plain text; held until an atomic block succeeds).
- [Redis](redis.md): the `redis` module and `redis` blocks (values, counters, lists, sets, hashes and channels kept in a Redis server and shared by every process, written as JSON; channel handlers; writes held until an atomic block succeeds; stores kept in Redis).
- [Buckets](storage.md): the `storage` module (files in S3-compatible buckets such as AWS S3, Cloudflare R2, Railway buckets and MinIO: put, get, delete and signed URLs; a server keeps its uploads there with `Server(media = bucket)`, or in a `Folder`).
- [SQL databases](sql.md): the `sql` module and `database` declarations (SQLite, Postgres and Redis: tables as classes of rows, conditions written in Destrier, many-to-many relations, translated columns, raw SQL the compiler reads, transactions, migrations).
- [Accounts](authentication.md): the `authentication` module (links that work once, to choose a new password or confirm an address; checks of a new password; codes of an authenticator app and recovery codes).
- [System](system.md): the `system` module (the program's command-line arguments and environment variables).
- [Command-line options](cli.md): the `cli` module (`parse_arguments<Options>(arguments())`: a class filled from the command line, with its `--help`).
- [Logging](log.md): the `log` module (named loggers with levels and fields, text on a terminal and JSON lines elsewhere, to standard output, standard error or a file, held by atomic blocks like `print`; the server's line per request).
- [Metrics and traces](metrics-and-traces.md): the `metrics` module (counters, gauges and histograms in Prometheus's format; the server's requests) and the `trace` module (spans sent to an OpenTelemetry collector); and a server's errors sent to Sentry.
- [Translations](i18n.md): the `i18n` module (gettext `.po` catalogs, plural rules, choosing a language from `Accept-Language`, dates and month and day names in English, French and Norwegian, and in any language a program brings; with the server's `languages()` middleware, each request's language).

A file of your project with the same name as a library module (`json.dst`, `path.dst`) makes the import an error until one of them is renamed.

Every value in the library is immutable, like every other Destrier value: methods that "change" something return a new value. Functions that can fail give `T ! E` with a specific error class (`FileError`, `JsonError`, `HttpError`, `TimeError`, `SqlError`, `ServerError`, `MailError`, `StorageError`, `RedisError`), and every effect (the console, a file, a URL, a database table, the clock, mail) is ordered by its target, as the [tutorial](../tutorial.md#automatic-concurrency) explains.
