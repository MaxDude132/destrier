# Metrics and traces

`from metrics import Counter, Gauge, Histogram, metrics_text, metrics_response`

`from trace import span, current_trace`

Two ways to see what a program does once it runs somewhere else. **Metrics** are numbers it keeps about itself, which Prometheus (or Grafana, Datadog and the others that read its format) fetches from time to time. **Traces** tell what one request made happen and how long each part took, across services. [Logs](log.md) are the third. What goes wrong in a server can also be [sent to Sentry](#errors-sent-to-sentry), which groups it and sends an alert.

## Metrics

```destrier
from metrics import Counter, Gauge, Histogram, metrics_text

fun orders() -> Counter {
    Counter("orders_total", "Orders placed.")
}

orders().add()
orders().add(2.0, Map("country" -> "CA"))
Gauge("queue_length").set(3.0)
Histogram("basket_items", limits = [1.0, 5.0]).observe(4.0)

print(metrics_text().split("# HELP process_").first() ?? "")
```

```text output
# TYPE basket_items histogram
basket_items_bucket{le="1"} 0
basket_items_bucket{le="5"} 1
basket_items_bucket{le="+Inf"} 1
basket_items_sum 4
basket_items_count 1
# HELP orders_total Orders placed.
# TYPE orders_total counter
orders_total 1
orders_total{country="CA"} 2
# TYPE queue_length gauge
queue_length 3

```

| Class | Functions | For |
| --- | --- | --- |
| `Counter(name, help = "")` | `add(amount = 1.0, labels = Map())` | A number that only goes up: orders, bytes sent. Its name ends in `_total` by custom |
| `Gauge(name, help = "")` | `set(value, labels = Map())`, `add(amount = 1.0, labels = Map())` | A number that goes up and down: open connections, waiting messages |
| `Histogram(name, help = "", limits = [...])` | `observe(value, labels = Map())` | How times or sizes are spread. The limits given when left out suit times in seconds |

- **A metric is its name.** Two `Counter("orders_total")` count together, so a metric is made where it is used, or by a small function as above.
- **Labels** split a metric: one number for each set of values. Use values of which there are few (a country, a kind), never a user's id: each new value is one more number kept until the program ends.
- **In an atomic block**, which a server's handler is, changes count once the block succeeds.
- **`add` and `observe`** need no order between them, so loops that count still run on several cores.

A server that imports the module also counts its requests by itself, as `http_requests_total` (by `method`, `route` and `status`) and `http_request_duration_seconds`. The route is the pattern, `/items/{id}`, and empty for a path no route is for. `metrics_response()` answers with all of it, beside the processor time and memory of the program:

```destrier
from server import Server
from http import Response
from metrics import metrics_response

app = Server()

@app.get("/metrics")
fun metrics() -> Response {
    metrics_response()
}
```

Prometheus is then told to fetch `/metrics`. The page says how busy the program is: keep it from the public, with a [`Bearer`](server.md) or in the proxy, when that matters.

## Traces

A trace is made of spans inside one another: a name, a start, an end, and attributes. A server's requests, the requests sent with [`http`](http.md) and the statements of [`sql`](sql.md) are spans without the program doing anything; `span` adds its own:

```destrier
from trace import span

fun report() -> Int {
    21 * 2
}

print(span("make the report", report, Map("kind" -> "monthly")))
```

```text output
42
```

Nothing is recorded until the environment names an OpenTelemetry collector (Jaeger, Tempo, Honeycomb and most services take its protocol), with the variables every program that speaks it reads:

```text
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
OTEL_SERVICE_NAME=shop
```

| Variable | |
| --- | --- |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Where to send traces; `/v1/traces` is added |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | The same, as the whole URL |
| `OTEL_EXPORTER_OTLP_HEADERS` | Headers to send with them, often a key: `x-api-key=abc,x-other=d` |
| `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES` | What the program is called, and more about it (`deployment.environment=production`) |
| `OTEL_TRACES_SAMPLER`, `OTEL_TRACES_SAMPLER_ARG` | `traceidratio` and `0.1` keep one trace in ten; `always_off` none |
| `OTEL_SDK_DISABLED=true` | Sends nothing |

- **Across services**, the trace goes on: requests carry it in the standard `traceparent` header, and a server takes up the one it is given.
- **A span is marked as failed** when its work fails or panics, when a request is answered with a 5xx, and when a request sent gets 400 or more.
- **What is sent** of a URL leaves out its query and any password, and of a statement its values: those are parameters. Attributes given to `span` are sent as they are.
- **Spans are sent every second** as JSON over HTTP, from a thread of their own, and those that wait when the program ends are sent then. When the collector does not answer, the program says so once on standard error and goes on.
- **Log lines** written in a trace have its id, `trace_id`. `current_trace()` gives it to the program (`none` when nothing is recorded), to show on an error page.
- **In a script**, `span` and the requests and statements are recorded once it imports `trace`; servers always can.

## Errors sent to Sentry

A server tells [Sentry](https://sentry.io) what goes wrong when the `SENTRY_DSN` environment variable holds the address (the DSN) that Sentry gives for a project. There is nothing to import or to call. Services that read the same reports, such as GlitchTip and Bugsink, work too.

```text
SENTRY_DSN=https://<key>@<server>/<project>
SENTRY_ENVIRONMENT=staging
SENTRY_RELEASE=shop@1.4.0
```

`SENTRY_ENVIRONMENT` is `production` when it is not set. `SENTRY_RELEASE` may be left out.

These are reported:

- a handler that panics, with the file, the line and the function of the `panic`;
- any other answer of 500 or more;
- a [job](server.md#background-jobs) that failed its last run, a schedule that failed, and either one panicking;
- a line logged at the `error` level by a [`Logger`](log.md) of the program, with its fields. It is reported even when the handler then fails and its lines are not written.

A report names the route as it is declared (`GET /orders/{id}`), the method and the status, or the job. When someone is signed in through [`sessions`](server.md#sessions), it has their id, if the session holds a number or a text. When [traces](#traces) are on, it names the trace.

**Personal data stays out.** Bodies, headers, cookies, query strings, a job's arguments and the client's address are not sent. In messages, mail addresses become `[email]` and IP addresses `[address]`. A field of a logged line is left out when its name speaks of a password, a secret, a token, a cookie, an authorization, a mail, a client, a phone or an address. The rest of a message is sent as it is written, so do not write a person's name in a panic.

Reports are sent by a thread of their own: a slow or absent Sentry never delays an answer. At most 100 wait, and more are dropped. When Sentry answers that there are too many, none is sent for a minute. When the server stops, those that wait are sent, for two seconds at most.
