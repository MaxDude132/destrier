# Logging

`from log import Logger, Level, Output, Format`

A `Logger` writes lines with a level, a message and fields. Give each part of a program its own, named:

```destrier
from log import Logger

fun billing() -> Logger {
    Logger(name = "billing", fields = ["region" -> "eu"])
}

amount = 12
billing().info("charged", ["amount" -> "{amount}"])
billing().warning("card expires soon", ["days" -> "9"])
```

On a terminal, that writes:

```text
2026-12-16T18:15:00.123Z INFO    billing: charged region=eu amount=12
2026-12-16T18:15:00.124Z WARNING billing: card expires soon region=eu days=9
```

and anywhere else (in a container, under systemd, piped to a file or a log collector), one JSON object per line:

```text
{"time":"2026-12-16T18:15:00.123Z","level":"info","logger":"billing","message":"charged","region":"eu","amount":"12"}
{"time":"2026-12-16T18:15:00.124Z","level":"warning","logger":"billing","message":"card expires soon","region":"eu","days":"9"}
```

Functions do not see the script's top-level bindings, so a logger used in several functions is made by a function of its own, as above (or passed as a parameter). Making one costs nothing: it is a plain value.

## Loggers

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `name` | `String` | `""` | Written before the message (`billing:`), and as `"logger"` in JSON; left out when empty |
| `level` | `Level?` | `none` | The lowest level written. `none`: the `DESTRIER_LOG_LEVEL` environment variable, else `Level.Info` |
| `format` | `Format?` | `none` | `Format.Text` or `Format.Json`. `none`: the `DESTRIER_LOG_FORMAT` environment variable, else text when the output is a terminal and JSON otherwise |
| `output` | `Output` | `Output.Standard` | `Output.Standard` (standard output), `Output.Error` (standard error) or `Output.File(path = "app.log")` (appended to, created when missing; JSON unless `format` says otherwise) |
| `fields` | `List<Pair<String, String>>` | `[]` | Written on every line, before the line's own fields |

| Method | Gives | Notes |
| --- | --- | --- |
| `debug(message, fields = [])` | `Unit` | A line at `Level.Debug` |
| `info(message, fields = [])` | `Unit` | A line at `Level.Info` |
| `warning(message, fields = [])` | `Unit` | A line at `Level.Warning` |
| `error(message, fields = [])` | `Unit` | A line at `Level.Error` |
| `write(level, message, fields = [])` | `Unit` | A line at a level chosen when the program runs |
| `adding(fields)` | `Logger` | The same logger with more fields on every line: `log.adding(["order" -> "{id}"])` |
| `writes(level)` | `Bool` | Whether a line of that level would be written, to skip building an expensive message |
| `chosen_level()` | `Level` | The level the logger writes from, the environment read |

The levels, from the lowest: `Level.Debug`, `Level.Info`, `Level.Warning`, `Level.Error`. `Level.named("warning")` gives the level of a name, in any case, or `none`.

Field values are text: write numbers and other values with interpolation, `"{amount}"`. In JSON they stay strings, so a log collector never sees a field change type from one line to the next.

```destrier
from log import Logger, Level, Output, Format

audit = Logger(name = "audit", output = Output.File(path = "audit.log"), level = Level.Debug)
audit.debug("kept in audit.log")
quiet = Logger(level = Level.Error)
quiet.warning("not written")
print(quiet.writes(Level.Warning))
```

```text output
false
```

## What a line looks like

Text lines are the time (UTC, in milliseconds), the level, the logger's name and the message, then each field as `name=value`. A value with a space, a quote, `=` or a control character, or an empty one, is quoted like a JSON string (`note="two words"`, `empty=""`); line breaks in a message are written `\n`, so a line is always one line. On a terminal the level is in color, unless the `NO_COLOR` environment variable is set.

JSON lines hold `time`, `level`, `logger` (when the logger has a name), `message`, then the fields in order.

## Order and atomic blocks

Writing a line is an effect, ordered like `print`: lines come in the order the code writes them, after what was printed before them, whatever their output (standard output, standard error or a file). Inside an `atomic` block (and a server's handler is one), lines are held like printed text: they are written when the block succeeds, and dropped with everything else when it fails.

## The environment

`DESTRIER_LOG_LEVEL` (`debug`, `info`, `warning`, `error`) and `DESTRIER_LOG_FORMAT` (`text`, `json`) set the level and format of every logger that does not set its own: a level written in the code is kept as written. An unknown value is ignored. In a container:

```text
docker run -e DESTRIER_LOG_LEVEL=debug shop
```

## The server's lines

A server writes one line per request through its `logger` setting, `Logger(name = "server")` by default: the method and path as the message, then `status`, `milliseconds` (numbers in JSON) and `client`, at `error` level for a 5xx answer and `info` otherwise. A handler that panics adds an `error` line, `a request panicked`, with the panic in its `panic` field and the line of the program it was written on in `at`. `Server(logger = none)` writes neither.

To be told of errors rather than look for them, have them [sent to Sentry](metrics-and-traces.md#errors-sent-to-sentry).

```destrier check
from server import Server
from log import Logger, Output

app = Server(logger = Logger(name = "shop", output = Output.Error, fields = ["service" -> "api"]))

@app.get("/")
fun home() -> String {
    "hello"
}

app.serve(port = 8000)!
```

The line saying where the server listens, and the one when it stops, stay on standard error as plain text.
