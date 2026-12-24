// What a running program tells the systems that watch it: metrics, which
// Prometheus reads, and traces, sent to an OpenTelemetry collector.
//
// Included right after runtime.c for servers and for programs using the
// `metrics` or `trace` module. The server, the HTTP client and the `sql`
// module report to it on their own.

#ifndef DESTRIER_WINDOWS
#include <sys/resource.h>
#endif

// ----- Metrics -----------------------------------------------------------------
//
// Each metric has a value (or, for a histogram, counts) per set of labels.
// They live here, under one lock, until the program ends. Changes made in
// an atomic group count only once it succeeds.

typedef struct MetricValue {
    char *labels;  // `kind="a",place="b"`, or ""
    double value;  // a histogram's sum
    int64_t count;
    int64_t *buckets;  // observations at most each of the metric's limits
    struct MetricValue *next;
} MetricValue;

typedef struct Metric {
    char kind;  // 'c' counter, 'g' gauge, 'h' histogram
    char *name;
    char *help;
    double *limits;
    size_t limit_count;
    MetricValue *values;
    struct Metric *next;
} Metric;

// A change waiting for its atomic group.
typedef struct MetricChange {
    Group *group;
    char operation;  // '+' add, '=' set, 'o' observe
    Metric *metric;
    char *labels;
    double amount;
    struct MetricChange *next;
} MetricChange;

static pthread_mutex_t metric_lock = PTHREAD_MUTEX_INITIALIZER;
static Metric *metrics;
static _Thread_local MetricChange *metric_changes;

// The metric of this name, made the first time. Called with the lock.
static Metric *metric_named(char kind, const char *name, const char *help, const double *limits,
                            size_t limit_count) {
    Metric **place = &metrics;
    while (*place != NULL) {
        int order = strcmp((*place)->name, name);
        if (order == 0) {
            return *place;
        }
        if (order > 0) {
            break;
        }
        place = &(*place)->next;
    }
    Metric *metric = allocate_bytes(sizeof(Metric));
    memset(metric, 0, sizeof *metric);
    metric->kind = kind;
    metric->name = copy_text(name);
    metric->help = copy_text(help);
    metric->limits = allocate_bytes((limit_count + 1) * sizeof(double));
    memcpy(metric->limits, limits, limit_count * sizeof(double));
    metric->limit_count = limit_count;
    metric->next = *place;
    *place = metric;
    return metric;
}

// Called with the lock.
static void metric_apply(Metric *metric, char operation, const char *labels, double amount) {
    MetricValue **place = &metric->values;
    MetricValue *value = NULL;
    while (*place != NULL && value == NULL) {
        int order = strcmp((*place)->labels, labels);
        if (order == 0) {
            value = *place;
        } else if (order > 0) {
            break;
        } else {
            place = &(*place)->next;
        }
    }
    if (value == NULL) {
        value = allocate_bytes(sizeof(MetricValue));
        memset(value, 0, sizeof *value);
        value->labels = copy_text(labels);
        value->buckets = allocate_bytes((metric->limit_count + 1) * sizeof(int64_t));
        memset(value->buckets, 0, (metric->limit_count + 1) * sizeof(int64_t));
        value->next = *place;
        *place = value;
    }
    if (operation == '=') {
        value->value = amount;
        return;
    }
    value->value += amount;
    if (operation == 'o') {
        value->count++;
        for (size_t index = 0; index < metric->limit_count; index++) {
            if (amount <= metric->limits[index]) {
                value->buckets[index]++;
            }
        }
    }
}

static void metric_change(Metric *metric, char operation, const char *labels, double amount) {
    if (current_group == NULL) {
        pthread_mutex_lock(&metric_lock);
        metric_apply(metric, operation, labels, amount);
        pthread_mutex_unlock(&metric_lock);
        return;
    }
    MetricChange *change = allocate_bytes(sizeof(MetricChange));
    *change = (MetricChange){current_group, operation, metric, copy_text(labels), amount, NULL};
    MetricChange **last = &metric_changes;
    while (*last != NULL) {
        last = &(*last)->next;
    }
    *last = change;
}

static void metric_group_done(Group *group, Group *parent, bool committed) {
    MetricChange **place = &metric_changes;
    while (*place != NULL) {
        MetricChange *change = *place;
        if (change->group != group) {
            place = &change->next;
            continue;
        }
        if (committed && parent != NULL) {
            change->group = parent;
            place = &change->next;
            continue;
        }
        *place = change->next;
        if (committed) {
            pthread_mutex_lock(&metric_lock);
            metric_apply(change->metric, change->operation, change->labels, change->amount);
            pthread_mutex_unlock(&metric_lock);
        }
        free(change->labels);
        free(change);
    }
}

static void metric_number(Buffer *out, double value) {
    char text[64];
    if (value != value) {
        strcpy(text, "NaN");
    } else if (value - value != 0) {
        strcpy(text, value > 0 ? "+Inf" : "-Inf");
    } else if (value == (double)(int64_t)value && value > -1e15 && value < 1e15) {
        snprintf(text, sizeof text, "%" PRId64, (int64_t)value);
    } else {
        // The shortest of the usual lengths that reads back the same.
        for (int digits = 6; digits <= 17; digits++) {
            snprintf(text, sizeof text, "%.*g", digits, value);
            if (strtod(text, NULL) == value) {
                break;
            }
        }
    }
    buffer_add(out, text, strlen(text));
}

static void metric_text(Buffer *out, const char *text) {
    buffer_add(out, text, strlen(text));
}

static void metric_line(Buffer *out, const char *name, const char *suffix, const char *labels,
                        const char *more, double value) {
    metric_text(out, name);
    metric_text(out, suffix);
    if (labels[0] != '\0' || more[0] != '\0') {
        metric_text(out, "{");
        metric_text(out, labels);
        if (labels[0] != '\0' && more[0] != '\0') {
            metric_text(out, ",");
        }
        metric_text(out, more);
        metric_text(out, "}");
    }
    metric_text(out, " ");
    metric_number(out, value);
    metric_text(out, "\n");
}

static void metric_head(Buffer *out, const char *name, const char *help, const char *kind) {
    if (help[0] != '\0') {
        metric_text(out, "# HELP ");
        metric_text(out, name);
        metric_text(out, " ");
        for (const char *at = help; *at != '\0'; at++) {
            if (*at == '\n') {
                metric_text(out, "\\n");
            } else if (*at == '\\') {
                metric_text(out, "\\\\");
            } else {
                buffer_add(out, at, 1);
            }
        }
        metric_text(out, "\n");
    }
    metric_text(out, "# TYPE ");
    metric_text(out, name);
    metric_text(out, " ");
    metric_text(out, kind);
    metric_text(out, "\n");
}

// The process itself, as Prometheus's own clients name it.
static void metric_process(Buffer *out) {
#ifndef DESTRIER_WINDOWS
    struct rusage usage;
    if (getrusage(RUSAGE_SELF, &usage) == 0) {
        double seconds = (double)(usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) +
                         (double)(usage.ru_utime.tv_usec + usage.ru_stime.tv_usec) / 1e6;
        metric_head(out, "process_cpu_seconds_total", "Processor time used, in seconds.",
                    "counter");
        metric_line(out, "process_cpu_seconds_total", "", "", "", seconds);
    }
#endif
#ifdef __linux__
    FILE *file = fopen("/proc/self/statm", "r");
    if (file != NULL) {
        long long all = 0, resident = 0;
        if (fscanf(file, "%lld %lld", &all, &resident) == 2) {
            metric_head(out, "process_resident_memory_bytes", "Memory in use, in bytes.",
                        "gauge");
            metric_line(out, "process_resident_memory_bytes", "", "", "",
                        (double)resident * (double)sysconf(_SC_PAGESIZE));
        }
        fclose(file);
    }
#endif
}

static String *metrics_written(void) {
    Buffer out = {0};
    pthread_mutex_lock(&metric_lock);
    for (Metric *metric = metrics; metric != NULL; metric = metric->next) {
        metric_head(&out, metric->name, metric->help,
                    metric->kind == 'c'   ? "counter"
                    : metric->kind == 'g' ? "gauge"
                                          : "histogram");
        for (MetricValue *value = metric->values; value != NULL; value = value->next) {
            if (metric->kind != 'h') {
                metric_line(&out, metric->name, "", value->labels, "", value->value);
                continue;
            }
            for (size_t index = 0; index < metric->limit_count; index++) {
                Buffer limit = {0};
                metric_text(&limit, "le=\"");
                metric_number(&limit, metric->limits[index]);
                buffer_add(&limit, "\"", 2);
                metric_line(&out, metric->name, "_bucket", value->labels, limit.bytes,
                            (double)value->buckets[index]);
                free(limit.bytes);
            }
            metric_line(&out, metric->name, "_bucket", value->labels, "le=\"+Inf\"",
                        (double)value->count);
            metric_line(&out, metric->name, "_sum", value->labels, "", value->value);
            metric_line(&out, metric->name, "_count", value->labels, "", (double)value->count);
        }
    }
    pthread_mutex_unlock(&metric_lock);
    metric_process(&out);
    String *text = destrier_string_new(out.bytes == NULL ? "" : out.bytes, (int64_t)out.length);
    free(out.bytes);
    return text;
}

// What the `metrics` module calls. "text" gives them all. The others change
// one: "add", "set" or "observe", with its kind, name, help, limits
// (separated by spaces), labels and the amount, one per line.
String *destrier_metrics_run(String *operation, String *arguments) {
    if (strcmp(operation->bytes, "text") == 0) {
        return metrics_written();
    }
    char *all = copy_text(arguments->bytes);
    char *lines[6];
    char *at = all;
    for (int index = 0; index < 6; index++) {
        lines[index] = at;
        char *end = strchr(at, '\n');
        if (end == NULL) {
            at += strlen(at);
        } else {
            *end = '\0';
            at = end + 1;
        }
    }
    double limits[64];
    size_t limit_count = 0;
    char *number = lines[3];
    while (*number != '\0' && limit_count < 64) {
        char *end;
        limits[limit_count] = strtod(number, &end);
        if (end == number) {
            break;
        }
        limit_count++;
        number = end;
    }
    bool fine = lines[1][0] != '\0' && !(lines[1][0] >= '0' && lines[1][0] <= '9');
    for (const char *letter = lines[1]; *letter != '\0'; letter++) {
        fine = fine && (*letter == '_' || *letter == ':' || (*letter >= '0' && *letter <= '9') ||
                        ((*letter | 32) >= 'a' && (*letter | 32) <= 'z'));
    }
    if (!fine) {
        char message[256];
        snprintf(message, sizeof message,
                 "metrics: \"%.100s\" is not a name: letters, digits and _ only, a digit not first",
                 lines[1]);
        free(all);
        raise_panic(copy_text(message));
    }
    pthread_mutex_lock(&metric_lock);
    Metric *metric = metric_named(lines[0][0], lines[1], lines[2], limits, limit_count);
    pthread_mutex_unlock(&metric_lock);
    if (metric->kind != lines[0][0]) {
        char message[256];
        snprintf(message, sizeof message, "metrics: \"%.100s\" is already a metric of another kind",
                 lines[1]);
        free(all);
        raise_panic(copy_text(message));
    }
    char change = operation->bytes[0] == 'a' ? '+' : operation->bytes[0] == 's' ? '=' : 'o';
    metric_change(metric, change, lines[4], strtod(lines[5], NULL));
    free(all);
    return destrier_string_new("", 0);
}

// The route `App.route` chose for the request, for its metrics and span.
#define ROUTE_ROOM 256

void destrier_server_route(String *path) {
    if (trace_current == NULL || trace_current->route == NULL) {
        return;
    }
    size_t length = (size_t)path->length;
    if (length >= ROUTE_ROOM) {
        length = ROUTE_ROOM - 1;
    }
    memcpy(trace_current->route, path->bytes, length);
    trace_current->route[length] = '\0';
}

static void metric_label(Buffer *out, const char *name, const char *value) {
    if (out->length > 0) {
        metric_text(out, ",");
    }
    metric_text(out, name);
    metric_text(out, "=\"");
    for (const char *at = value; *at != '\0'; at++) {
        if (*at == '"' || *at == '\\') {
            buffer_add(out, "\\", 1);
        }
        buffer_add(out, *at == '\n' ? " " : at, 1);
    }
    metric_text(out, "\"");
}

// One request answered (server.c). A path no route is for counts as "",
// or any client could make as many metrics as it likes.
#ifdef DESTRIER_METRICS
static void metric_request(const char *method, const char *route, int status, int64_t taken) {
    static const double limits[] = {0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10};
    Buffer labels = {0};
    metric_label(&labels, "method", method);
    metric_label(&labels, "route", route);
    Buffer counted = {0};
    buffer_add(&counted, labels.bytes, labels.length);
    char number[16];
    snprintf(number, sizeof number, "%d", status);
    metric_label(&counted, "status", number);
    buffer_add(&labels, "", 1);
    buffer_add(&counted, "", 1);
    pthread_mutex_lock(&metric_lock);
    metric_apply(metric_named('c', "http_requests_total", "Requests answered.", limits, 0), '+',
                 counted.bytes, 1);
    metric_apply(metric_named('h', "http_request_duration_seconds",
                              "Time to answer a request, in seconds.", limits,
                              sizeof limits / sizeof limits[0]),
                 'o', labels.bytes, (double)taken / 1e9);
    pthread_mutex_unlock(&metric_lock);
    free(labels.bytes);
    free(counted.bytes);
}
#endif

// ----- Traces ------------------------------------------------------------------
//
// A trace is what one request made happen, here and in the services it
// called: spans, each with a name, a start and an end, inside one another.
// Tracing is on when the environment names a collector, with the variables
// every OpenTelemetry program reads:
//
//     OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
//     OTEL_SERVICE_NAME=shop
//
// Then each request answered, request sent and SQL statement is a span, and
// so is the work given to `span`. The span a thread is in is its
// `trace_current`, which the nodes of its blocks take over (`run_node`).
// Finished spans wait in a queue that a thread sends every second, as JSON.

typedef struct TraceSpan {
    TraceContext context;
    TraceContext *outer;
    unsigned char parent[8];
    bool has_parent;
    int kind;  // 1 internal, 2 server, 3 client
    char *name;
    int64_t started;  // since 1970, in nanoseconds
    int64_t moment;   // `now()` then
    Buffer attributes;
    char *problem;  // why it failed, or NULL
} TraceSpan;

static pthread_once_t trace_once = PTHREAD_ONCE_INIT;
static char *trace_url;
static char *trace_headers;
static char *trace_resource;
static double trace_share = 1;

static pthread_mutex_t trace_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t trace_changed = PTHREAD_COND_INITIALIZER;
static Buffer trace_queue;
static size_t trace_queued;
static bool trace_sending;
static bool trace_ending;
// Past this many waiting spans (a collector that does not answer), new ones
// are dropped.
#define TRACE_MOST 20000

static void trace_json(Buffer *out, const char *text) {
    buffer_add(out, "\"", 1);
    for (const unsigned char *at = (const unsigned char *)text; *at != '\0'; at++) {
        if (*at == '"' || *at == '\\') {
            char pair[2] = {'\\', (char)*at};
            buffer_add(out, pair, 2);
        } else if (*at < 0x20) {
            char code[8];
            snprintf(code, sizeof code, "\\u%04x", *at);
            buffer_add(out, code, 6);
        } else {
            buffer_add(out, (const char *)at, 1);
        }
    }
    buffer_add(out, "\"", 1);
}

static void trace_attribute_onto(Buffer *out, const char *name, const char *value, bool number) {
    metric_text(out, out->length > 0 ? ",{\"key\":" : "{\"key\":");
    trace_json(out, name);
    metric_text(out, number ? ",\"value\":{\"intValue\":" : ",\"value\":{\"stringValue\":");
    trace_json(out, value);
    metric_text(out, "}}");
}

static void trace_hex(char *out, const unsigned char *bytes, size_t count) {
    for (size_t index = 0; index < count; index++) {
        snprintf(out + index * 2, 3, "%02x", bytes[index]);
    }
}

// Sends what waits. Called with the lock, which it gives up meanwhile.
static void trace_send(void) {
    Buffer spans = trace_queue;
    trace_queue = (Buffer){0};
    trace_queued = 0;
    trace_sending = true;
    pthread_mutex_unlock(&trace_lock);
    Buffer body = {0};
    metric_text(&body, "{\"resourceSpans\":[{\"resource\":{\"attributes\":[");
    metric_text(&body, trace_resource);
    metric_text(&body, "]},\"scopeSpans\":[{\"scope\":{\"name\":\"destrier\"},\"spans\":[");
    buffer_add(&body, spans.bytes, spans.length);
    metric_text(&body, "]}]}]}");
    pthread_once(&curl_once, load_curl);
    Curl *handle = curl.problem == NULL ? curl.easy_init() : NULL;
    static bool told;
    char *problem = NULL;
    if (handle == NULL) {
        problem = copy_text(curl.problem != NULL ? curl.problem : "cannot start a request");
    } else {
        String *method = string_from_c("POST");
        String *url = string_from_c(trace_url);
        String *headers = string_from_c(trace_headers);
        String *text = destrier_string_new(body.bytes, (int64_t)body.length);
        String *error = NULL;
        String *answer =
            http_exchange_plain(&curl, handle, method, url, headers, text, small_word(10000), &error);
        if (answer == NULL) {
            problem = copy_text(error->bytes);
            destrier_release(error);
        } else if (answer->bytes[0] != '2') {
            char status[64];
            snprintf(status, sizeof status, "it answered with status %.3s", answer->bytes);
            problem = copy_text(status);
        }
        destrier_release(answer);
        destrier_release(method);
        destrier_release(url);
        destrier_release(headers);
        destrier_release(text);
        curl.easy_cleanup(handle);
    }
    if (problem != NULL && !told) {
        told = true;
        fprintf(stderr, "trace: could not send to %s: %s\n", trace_url, problem);
    }
    free(problem);
    free(body.bytes);
    free(spans.bytes);
    pthread_mutex_lock(&trace_lock);
    trace_sending = false;
    pthread_cond_broadcast(&trace_changed);
}

static void trace_wait(int64_t milliseconds) {
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_nsec += (long)(milliseconds % 1000) * 1000000;
    until.tv_sec += (time_t)(milliseconds / 1000) + until.tv_nsec / 1000000000;
    until.tv_nsec %= 1000000000;
    pthread_cond_timedwait(&trace_changed, &trace_lock, &until);
}

static void *trace_sender(void *unused) {
    (void)unused;
    serial_thread = true;
    pthread_mutex_lock(&trace_lock);
    for (;;) {
        if (trace_queued == 0) {
            pthread_cond_wait(&trace_changed, &trace_lock);
            continue;
        }
        if (!trace_ending) {
            trace_wait(1000);
        }
        if (trace_queued > 0) {
            trace_send();
        }
    }
    return NULL;
}

// The end of the program: what waits is sent, unless the collector takes
// longer than two seconds.
static void trace_end_all(void) {
    pthread_mutex_lock(&trace_lock);
    trace_ending = true;
    pthread_cond_broadcast(&trace_changed);
    int64_t started = now();
    while ((trace_queued > 0 || trace_sending) && now() - started < 2000000000) {
        trace_wait(50);
    }
    pthread_mutex_unlock(&trace_lock);
}

// `name=value,name=value`, as the OTEL_ variables write lists.
static void trace_list(const char *text, Buffer *out, bool attributes) {
    while (text != NULL && *text != '\0') {
        size_t length = strcspn(text, ",");
        char *one = strndup(text, length);
        char *equals = strchr(one, '=');
        if (equals != NULL) {
            *equals = '\0';
            char *name = one + strspn(one, " ");
            // Values are percent-encoded.
            char *write = equals + 1;
            for (char *read = equals + 1; *read != '\0'; read++) {
                unsigned code;
                if (*read == '%' && sscanf(read + 1, "%2x", &code) == 1 && read[1] != '\0' &&
                    read[2] != '\0') {
                    *write++ = (char)code;
                    read += 2;
                } else {
                    *write++ = *read;
                }
            }
            *write = '\0';
            if (attributes) {
                trace_attribute_onto(out, name, equals + 1, false);
            } else {
                metric_text(out, name);
                metric_text(out, ": ");
                metric_text(out, equals + 1);
                metric_text(out, "\n");
            }
        }
        free(one);
        text += length;
        text += *text == ',';
    }
}

static void trace_start(void) {
    const char *off = getenv("OTEL_SDK_DISABLED");
    const char *exporter = getenv("OTEL_TRACES_EXPORTER");
    const char *whole = getenv("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT");
    const char *base = getenv("OTEL_EXPORTER_OTLP_ENDPOINT");
    bool named = (whole != NULL && whole[0] != '\0') || (base != NULL && base[0] != '\0');
    if (!named || (off != NULL && strcasecmp(off, "true") == 0) ||
        (exporter != NULL && strcmp(exporter, "none") == 0)) {
        return;
    }
    Buffer url = {0};
    if (whole != NULL && whole[0] != '\0') {
        metric_text(&url, whole);
    } else {
        size_t length = strlen(base);
        while (length > 0 && base[length - 1] == '/') {
            length--;
        }
        buffer_add(&url, base, length);
        metric_text(&url, "/v1/traces");
    }
    buffer_add(&url, "", 1);
    trace_url = url.bytes;
    Buffer headers = {0};
    metric_text(&headers, "Content-Type: application/json\n");
    trace_list(getenv("OTEL_EXPORTER_OTLP_HEADERS"), &headers, false);
    buffer_add(&headers, "", 1);
    trace_headers = headers.bytes;
    Buffer resource = {0};
    const char *service = getenv("OTEL_SERVICE_NAME");
    const char *own = getenv("OTEL_RESOURCE_ATTRIBUTES");
    if (service != NULL && service[0] != '\0') {
        trace_attribute_onto(&resource, "service.name", service, false);
    } else if (own == NULL || strstr(own, "service.name=") == NULL) {
        trace_attribute_onto(&resource, "service.name", "unknown_service", false);
    }
    trace_attribute_onto(&resource, "telemetry.sdk.language", "destrier", false);
    trace_attribute_onto(&resource, "telemetry.sdk.name", "destrier", false);
    trace_list(own, &resource, true);
    buffer_add(&resource, "", 1);
    trace_resource = resource.bytes;
    const char *sampler = getenv("OTEL_TRACES_SAMPLER");
    const char *share = getenv("OTEL_TRACES_SAMPLER_ARG");
    if (sampler != NULL && strstr(sampler, "always_off") != NULL) {
        trace_share = 0;
    } else if (sampler != NULL && strstr(sampler, "ratio") != NULL && share != NULL) {
        trace_share = strtod(share, NULL);
    }
    destrier_sharing_forever();
    pthread_t thread;
    if (pthread_create(&thread, NULL, trace_sender, NULL) != 0) {
        return;
    }
    pthread_detach(thread);
    atexit(trace_end_all);
    trace_on = true;
}

static inline bool tracing(void) {
    pthread_once(&trace_once, trace_start);
    return trace_on;
}

static void trace_random(unsigned char *out, size_t count) {
    static _Thread_local uint64_t state;
    if (state == 0) {
        struct timespec time;
        clock_gettime(CLOCK_REALTIME, &time);
        state = (uint64_t)time.tv_nsec * 0x9E3779B97F4A7C15u ^ (uint64_t)time.tv_sec ^
                (uint64_t)(uintptr_t)&state ^ ((uint64_t)getpid() << 40);
        FILE *file = fopen("/dev/urandom", "rb");
        if (file != NULL) {
            uint64_t more;
            if (fread(&more, sizeof more, 1, file) == 1) {
                state ^= more;
            }
            fclose(file);
        }
    }
    for (size_t index = 0; index < count; index += 8) {
        state += 0x9E3779B97F4A7C15u;
        uint64_t word = state;
        word = (word ^ (word >> 30)) * 0xBF58476D1CE4E5B9u;
        word = (word ^ (word >> 27)) * 0x94D049BB133111EBu;
        word ^= word >> 31;
        memcpy(out + index, &word, count - index < 8 ? count - index : 8);
    }
}

// Reads a `traceparent` header: whether it is one.
static bool trace_read(const char *text, TraceSpan *span) {
    unsigned char bytes[26];
    if (text == NULL || strlen(text) < 55 || text[2] != '-' || text[35] != '-' ||
        text[52] != '-') {
        return false;
    }
    size_t count = 0;
    for (const char *at = text; count < sizeof bytes && at < text + 55; at += 2) {
        at += *at == '-';
        unsigned code;
        if (sscanf(at, "%2x", &code) != 1) {
            return false;
        }
        bytes[count++] = (unsigned char)code;
    }
    static const unsigned char zero[16];
    if (count != 26 || memcmp(bytes + 1, zero, 16) == 0 || memcmp(bytes + 17, zero, 8) == 0) {
        return false;
    }
    memcpy(span->context.trace, bytes + 1, 16);
    memcpy(span->parent, bytes + 17, 8);
    span->has_parent = true;
    span->context.kept = (bytes[25] & 1) != 0;
    return true;
}

// Begins a span inside the one the thread is in, or, given the header of a
// request that names one, inside that.
static void trace_begin(TraceSpan *span, int kind, const char *name, const char *header) {
    memset(span, 0, sizeof *span);
    span->outer = trace_current;
    span->kind = kind;
    if (kind == 2 && trace_read(header, span)) {
        // Its caller decided whether it is kept.
    } else if (trace_current != NULL && kind != 2) {
        memcpy(span->context.trace, trace_current->trace, 16);
        memcpy(span->parent, trace_current->span, 8);
        span->has_parent = true;
        span->context.kept = trace_current->kept;
    } else {
        trace_random(span->context.trace, 16);
        uint64_t lot;
        memcpy(&lot, span->context.trace + 8, 8);
        span->context.kept = trace_on && (double)(lot >> 11) / 9007199254740992.0 < trace_share;
    }
    if (trace_current != NULL) {
        span->context.route = trace_current->route;
    }
    trace_random(span->context.span, 8);
    span->name = copy_text(name);
    struct timespec time;
    clock_gettime(CLOCK_REALTIME, &time);
    span->started = (int64_t)time.tv_sec * 1000000000 + time.tv_nsec;
    span->moment = now();
    trace_current = &span->context;
}

static void trace_attribute(TraceSpan *span, const char *name, const char *value) {
    trace_attribute_onto(&span->attributes, name, value, false);
}

static void trace_attribute_number(TraceSpan *span, const char *name, int64_t value) {
    char text[32];
    snprintf(text, sizeof text, "%" PRId64, value);
    trace_attribute_onto(&span->attributes, name, text, true);
}

static void trace_name(TraceSpan *span, const char *name) {
    free(span->name);
    span->name = copy_text(name);
}

static void trace_end(TraceSpan *span) {
    trace_current = span->outer;
    if (span->context.kept) {
        Buffer out = {0};
        char hex[33];
        metric_text(&out, "{\"traceId\":\"");
        trace_hex(hex, span->context.trace, 16);
        metric_text(&out, hex);
        metric_text(&out, "\",\"spanId\":\"");
        trace_hex(hex, span->context.span, 8);
        metric_text(&out, hex);
        if (span->has_parent) {
            metric_text(&out, "\",\"parentSpanId\":\"");
            trace_hex(hex, span->parent, 8);
            metric_text(&out, hex);
        }
        char times[160];
        snprintf(times, sizeof times,
                 "\",\"kind\":%d,\"startTimeUnixNano\":\"%" PRId64
                 "\",\"endTimeUnixNano\":\"%" PRId64 "\",\"name\":",
                 span->kind, span->started, span->started + (now() - span->moment));
        metric_text(&out, times);
        trace_json(&out, span->name);
        metric_text(&out, ",\"attributes\":[");
        buffer_add(&out, span->attributes.bytes == NULL ? "" : span->attributes.bytes,
                   span->attributes.length);
        metric_text(&out, "],\"status\":{");
        if (span->problem != NULL) {
            metric_text(&out, "\"code\":2,\"message\":");
            trace_json(&out, span->problem);
        }
        metric_text(&out, "}}");
        pthread_mutex_lock(&trace_lock);
        if (trace_queued < TRACE_MOST) {
            if (trace_queued > 0) {
                buffer_add(&trace_queue, ",", 1);
            }
            buffer_add(&trace_queue, out.bytes, out.length);
            if (++trace_queued == 1) {
                pthread_cond_broadcast(&trace_changed);
            }
        }
        pthread_mutex_unlock(&trace_lock);
        free(out.bytes);
    }
    free(span->name);
    free(span->attributes.bytes);
    free(span->problem);
}

// The `traceparent` header a request made in this span carries.
static void trace_header(const TraceContext *context, char out[56]) {
    strcpy(out, "00-");
    trace_hex(out + 3, context->trace, 16);
    out[35] = '-';
    trace_hex(out + 36, context->span, 8);
    strcpy(out + 52, context->kept ? "-01" : "-00");
}

// A URL without the names, passwords and values it may hold.
static char *trace_url_shown(const char *url) {
    char *shown = strndup(url, strcspn(url, "?#"));
    char *start = strstr(shown, "://");
    if (start != NULL) {
        start += 3;
        char *slash = strchr(start, '/');
        char *at = strchr(start, '@');
        if (at != NULL && (slash == NULL || at < slash)) {
            memmove(start, at + 1, strlen(at + 1) + 1);
        }
    }
    return shown;
}

// An HTTP request, in a span of its own when tracing.
static String *http_exchange(const CurlCalls *calls, Curl *handle, String *method, String *url, String *headers,
                             String *body, int64_t timeout_word, String **error) {
    if (!tracing()) {
        return http_exchange_plain(calls, handle, method, url, headers, body, timeout_word, error);
    }
    TraceSpan span;
    trace_begin(&span, 3, method->bytes, NULL);
    trace_attribute(&span, "http.request.method", method->bytes);
    char *shown = trace_url_shown(url->bytes);
    trace_attribute(&span, "url.full", shown);
    free(shown);
    char line[56];
    trace_header(&span.context, line);
    Buffer all = {0};
    buffer_add(&all, headers->bytes, (size_t)headers->length);
    if (all.length > 0 && all.bytes[all.length - 1] != '\n') {
        buffer_add(&all, "\n", 1);
    }
    metric_text(&all, "traceparent: ");
    metric_text(&all, line);
    String *sent = destrier_string_new(all.bytes, (int64_t)all.length);
    free(all.bytes);
    String *answer = http_exchange_plain(calls, handle, method, url, sent, body, timeout_word, error);
    destrier_release(sent);
    if (answer == NULL) {
        span.problem = copy_text((*error)->bytes);
    } else {
        int status = atoi(answer->bytes);
        trace_attribute_number(&span, "http.response.status_code", status);
        if (status >= 400) {
            char problem[32];
            snprintf(problem, sizeof problem, "status %d", status);
            span.problem = copy_text(problem);
        }
    }
    trace_end(&span);
    return answer;
}

// A request the server answers (server.c).
typedef struct ServedRequest {
    TraceSpan span;
    char route[ROUTE_ROOM];
    const char *method;
    bool on;
} ServedRequest;

__attribute__((unused)) static void served_begin(ServedRequest *served, const char *method,
                                                 const char *path, const char *header) {
#ifdef DESTRIER_METRICS
    served->on = true;
#else
    served->on = tracing();
#endif
    if (!served->on) {
        return;
    }
    // A method nobody knows counts as "other", and a path no route is for
    // as "": a client cannot make as many metrics as it likes.
    static const char *const known[] = {"GET",   "HEAD",   "POST",    "PUT",
                                        "PATCH", "DELETE", "OPTIONS"};
    served->method = "other";
    for (size_t index = 0; index < sizeof known / sizeof known[0]; index++) {
        if (strcmp(known[index], method) == 0) {
            served->method = known[index];
        }
    }
    served->route[0] = '\0';
    trace_begin(&served->span, 2, served->method, header);
    served->span.context.route = served->route;
    if (tracing()) {
        trace_attribute(&served->span, "http.request.method", served->method);
        char *shown = trace_url_shown(path);
        trace_attribute(&served->span, "url.path", shown);
        free(shown);
    }
}

__attribute__((unused)) static void served_end(ServedRequest *served, int status) {
    if (!served->on) {
        return;
    }
    TraceSpan *span = &served->span;
    if (tracing()) {
        trace_attribute_number(span, "http.response.status_code", status);
        if (served->route[0] != '\0') {
            trace_attribute(span, "http.route", served->route);
            char name[ROUTE_ROOM + 16];
            snprintf(name, sizeof name, "%s %s", served->method, served->route);
            trace_name(span, name);
        }
        if (status >= 500) {
            char problem[32];
            snprintf(problem, sizeof problem, "status %d", status);
            span->problem = copy_text(problem);
        }
    }
#ifdef DESTRIER_METRICS
    metric_request(served->method, served->route, status, now() - span->moment);
#endif
    trace_end(span);
}

// `span(name, work)`: runs `work` in a span. `failing`: its result starts
// with whether it is a failure. A list of the one result.
List *destrier_trace_span(List *works, String *name, String *attributes, Adapter0 adapter,
                          const TypeInfo *info, int32_t failing) {
    Closure *work = ((Closure **)works->data)[0];
    List *result = destrier_list_new(info, 1);
    if (!tracing()) {
        result->length = 0;
        adapter(work, result->data);
        result->length = 1;
        return result;
    }
    TraceSpan span;
    trace_begin(&span, 1, name->bytes, NULL);
    // Names and values, one per line.
    const char *at = attributes->bytes;
    while (*at != '\0') {
        size_t first = strcspn(at, "\n");
        char *key = strndup(at, first);
        at += first + (at[first] == '\n');
        size_t second = strcspn(at, "\n");
        char *value = strndup(at, second);
        at += second + (at[second] == '\n');
        trace_attribute(&span, key, value);
        free(key);
        free(value);
    }
    result->length = 0;
    Boundary here;
    here.outer = boundary;
    here.stays = stays_here;
    if (sigsetjmp(here.jump, 0) == 0) {
        boundary = &here;
        adapter(work, result->data);
        boundary = here.outer;
        result->length = 1;
        if (failing && result->data[0]) {
            span.problem = copy_text("failed");
        }
        trace_end(&span);
        return result;
    }
    boundary = here.outer;
    char *message = panic_message;
    panic_message = NULL;
    if (!is_limit(message) && !is_exit(message)) {
        span.problem = copy_text(message);
    }
    trace_end(&span);
    raise_panic(message);
}

// The trace the program is in, as its 32 hexadecimal digits, or "".
String *destrier_trace_id(void) {
    char hex[33] = "";
    if (trace_on && trace_current != NULL) {
        trace_hex(hex, trace_current->trace, 16);
    }
    return string_from_c(hex);
}
