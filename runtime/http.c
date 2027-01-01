// Requests, through libcurl or the client of `http_native.c`.
// Part of the runtime of every program: see runtime.c.

// ----- Library: HTTP ---------------------------------------------------------

#ifndef DESTRIER_WINDOWS
#include <netinet/in.h>
#include <sys/socket.h>
#endif

// Requests go through libcurl, loaded when the first request is made, so
// that building a program needs neither its headers nor linking with it.

typedef void Curl;
typedef struct CurlList CurlList;

typedef struct CurlCalls {
    void *(*easy_init)(void);
    int (*easy_setopt)(Curl *, int, ...);
    int (*easy_perform)(Curl *);
    int (*easy_getinfo)(Curl *, int, ...);
    void (*easy_cleanup)(Curl *);
    void (*easy_reset)(Curl *);
    const char *(*easy_strerror)(int);
    CurlList *(*slist_append)(CurlList *, const char *);
    void (*slist_free_all)(CurlList *);
    int (*global_init)(long);
    const char *problem;
} CurlCalls;

static CurlCalls curl;

static pthread_once_t curl_once = PTHREAD_ONCE_INIT;

// Option and information numbers from curl.h, which are part of its stable
// interface.
enum {
    CURL_WRITEDATA = 10001,
    CURL_URL = 10002,
    CURL_ERRORBUFFER = 10010,
    CURL_POSTFIELDS = 10015,
    CURL_HTTPHEADER = 10023,
    CURL_HEADERDATA = 10029,
    CURL_CUSTOMREQUEST = 10036,
    CURL_WRITEFUNCTION = 20011,
    CURL_HEADERFUNCTION = 20079,
    CURL_POSTFIELDSIZE_LARGE = 30120,
    CURL_NOBODY = 44,
    CURL_FOLLOWLOCATION = 52,
    CURL_MAXREDIRS = 68,
    CURL_FRESH_CONNECT = 74,
    CURL_PROXY = 10004,
    CURL_OPENSOCKETFUNCTION = 20163,
    CURL_FORBID_REUSE = 75,
    CURL_PROTOCOLS = 181,
    CURL_REDIR_PROTOCOLS = 182,
    CURL_NOSIGNAL = 99,
    CURL_TIMEOUT_MS = 155,
    CURL_SSL_VERIFYPEER = 64,
    CURL_SSL_VERIFYHOST = 81,
    CURL_ACCEPT_ENCODING = 10102,
    CURL_RESPONSE_CODE = 0x200002,
    CURL_GLOBAL_ALL = 3,
};
#define CURL_HTTP_AND_HTTPS 3L

#ifdef DESTRIER_HTTP_NATIVE
static void native_curl(CurlCalls *calls);
#endif

static void load_curl(void) {
#ifdef DESTRIER_HTTP_NATIVE
    // Requests made by the runtime itself (http_native.c).
    native_curl(&curl);
    return;
#endif
    const char *names[] = {"libcurl.so.4", "libcurl.so", "libcurl-gnutls.so.4",
                           "libcurl.4.dylib", "libcurl.dylib", "libcurl-x64.dll",
                           "libcurl.dll", NULL};
    void *library = NULL;
    for (int i = 0; names[i] != NULL && library == NULL; i++) {
        library = dlopen(names[i], RTLD_NOW | RTLD_LOCAL);
    }
    if (library == NULL) {
        curl.problem = "cannot make HTTP requests: libcurl is not installed";
        return;
    }
#define CURL_FUNCTION(field, name)                                                       \
    *(void **)&curl.field = dlsym(library, name);                                        \
    if (curl.field == NULL) {                                                            \
        curl.problem = "cannot make HTTP requests: libcurl lacks " name;                 \
        return;                                                                          \
    }
    CURL_FUNCTION(easy_init, "curl_easy_init")
    CURL_FUNCTION(easy_setopt, "curl_easy_setopt")
    CURL_FUNCTION(easy_perform, "curl_easy_perform")
    CURL_FUNCTION(easy_getinfo, "curl_easy_getinfo")
    CURL_FUNCTION(easy_cleanup, "curl_easy_cleanup")
    CURL_FUNCTION(easy_reset, "curl_easy_reset")
    CURL_FUNCTION(easy_strerror, "curl_easy_strerror")
    CURL_FUNCTION(slist_append, "curl_slist_append")
    CURL_FUNCTION(slist_free_all, "curl_slist_free_all")
    CURL_FUNCTION(global_init, "curl_global_init")
#undef CURL_FUNCTION
    if (curl.global_init(CURL_GLOBAL_ALL) != 0) {
        curl.problem = "cannot make HTTP requests: libcurl did not start";
    }
}

typedef struct {
    char *bytes;
    size_t length;
    size_t capacity;
} Buffer;

static void buffer_add(Buffer *buffer, const char *bytes, size_t length) {
    if (buffer->length + length + 1 > buffer->capacity) {
        size_t capacity = buffer->capacity == 0 ? 1024 : buffer->capacity;
        while (buffer->length + length + 1 > capacity) {
            capacity *= 2;
        }
        buffer->bytes = realloc(buffer->bytes, capacity);
        if (buffer->bytes == NULL) {
            out_of_memory();
        }
        buffer->capacity = capacity;
    }
    memcpy(buffer->bytes + buffer->length, bytes, length);
    buffer->length += length;
    buffer->bytes[buffer->length] = '\0';
}

// What the request made on this thread may do, and why it was stopped (see
// `http_setup`).
static _Thread_local struct {
    // The largest body taken, in bytes (-1: any).
    long long body_limit;
    bool too_large;
    // An address that is not public was refused.
    bool refused;
} http_rules = {.body_limit = -1};

static size_t http_body(char *bytes, size_t size, size_t count, void *data) {
    Buffer *buffer = data;
    if (http_rules.body_limit >= 0 &&
        (unsigned long long)buffer->length + size * count >
            (unsigned long long)http_rules.body_limit) {
        http_rules.too_large = true;
        return 0;
    }
    buffer_add(buffer, bytes, size * count);
    return size * count;
}

// Whether an IPv4 address (in the network's order) is one of the public
// internet's: not this machine's, a private network's, a cloud's metadata
// service (link-local), nor one kept for documentation, tests or groups.
static bool http_public_v4(const unsigned char *at) {
    unsigned a = at[0], b = at[1], c = at[2];
    return !(a == 0 || a == 10 || a == 127 || a >= 224 || (a == 100 && b >= 64 && b < 128) ||
             (a == 169 && b == 254) || (a == 172 && b >= 16 && b < 32) ||
             (a == 192 && b == 0 && (c == 0 || c == 2)) || (a == 192 && b == 88 && c == 99) ||
             (a == 192 && b == 168) || (a == 198 && (b == 18 || b == 19)) ||
             (a == 198 && b == 51 && c == 100) || (a == 203 && b == 0 && c == 113));
}

// The same for any address a connection is about to be made to.
static bool http_public_address(const struct sockaddr *address) {
    if (address->sa_family == AF_INET) {
        struct sockaddr_in v4;
        memcpy(&v4, address, sizeof v4);
        return http_public_v4((const unsigned char *)&v4.sin_addr);
    }
    if (address->sa_family != AF_INET6) {
        return false;
    }
    struct sockaddr_in6 v6;
    memcpy(&v6, address, sizeof v6);
    const unsigned char *at = (const unsigned char *)&v6.sin6_addr;
    // A public IPv4 address as a network with only IPv6 writes it (NAT64).
    static const unsigned char translated[12] = {0x00, 0x64, 0xff, 0x9b};
    if (memcmp(at, translated, sizeof translated) == 0) {
        return http_public_v4(at + 12);
    }
    // Only 2000::/3 is given out. In it, 2001::/23 (tunnels among others),
    // 2001:db8::/32 and 3fff::/20 (documentation) and 2002::/16 (IPv4 in
    // IPv6) are not public. IPv4-mapped addresses are outside.
    return (at[0] & 0xe0) == 0x20 && !(at[0] == 0x20 && at[1] == 0x01 && at[2] < 2) &&
           !(at[0] == 0x20 && at[1] == 0x01 && at[2] == 0x0d && at[3] == 0xb8) &&
           !(at[0] == 0x20 && at[1] == 0x02) &&
           !(at[0] == 0x3f && at[1] == 0xff && at[2] < 0x10);
}

bool destrier_public_address(const struct sockaddr *address) {
    return http_public_address(address);
}

// libcurl's `struct curl_sockaddr`: where it connects next.
typedef struct {
    int family;
    int kind;
    int protocol;
    unsigned length;
    struct sockaddr address;
} CurlAddress;

#ifdef DESTRIER_WINDOWS
typedef uintptr_t CurlSocket;
#else
typedef int CurlSocket;
#endif

// Opens the socket of a request that may only reach public addresses: the
// one connected to is checked, whatever the name said a moment before, and
// so is each redirect's.
static CurlSocket http_open_public(void *data, int purpose, CurlAddress *place) {
    (void)data;
    (void)purpose;
    if (!http_public_address(&place->address)) {
        http_rules.refused = true;
        return (CurlSocket)-1;
    }
#ifdef DESTRIER_WEB
    // (A page's requests are the browser's.)
    return (CurlSocket)-1;
#else
    int made = socket(place->family, place->kind, place->protocol);
#ifndef DESTRIER_WINDOWS
    if (made >= 0) {
        fcntl(made, F_SETFD, FD_CLOEXEC);
    }
#endif
    return (CurlSocket)made;
#endif
}

// Says in `problem` when a rule of the request stopped it.
static void http_rule_told(char problem[256]) {
    if (http_rules.too_large) {
        snprintf(problem, 256, "the body is larger than %lld bytes", http_rules.body_limit);
    } else if (http_rules.refused) {
        snprintf(problem, 256, "the address is not a public one");
    }
}

#if defined(DESTRIER_HTTP_NATIVE) || defined(DESTRIER_HTTP_OWN)
#include "http_native.c"
#endif

// Keeps the header lines of the last response (redirects start over), one
// per line without the line break; the status line comes first.
static size_t http_header(char *bytes, size_t size, size_t count, void *data) {
    Buffer *buffer = data;
    size_t length = size * count;
    if (length >= 5 && memcmp(bytes, "HTTP/", 5) == 0) {
        buffer->length = 0;
    }
    while (length > 0 && (bytes[length - 1] == '\n' || bytes[length - 1] == '\r')) {
        length--;
    }
    if (length > 0) {
        buffer_add(buffer, bytes, length);
        buffer_add(buffer, "\n", 1);
    }
    return size * count;
}

// Makes one request. `headers` holds "Name: value" lines. On success, gives
// the status code on the first line, then the status line and the header
// lines of the response, an empty line, and the body; on failure, NULL with
// the reason in `error`.
static String *http_exchange(const CurlCalls *calls, Curl *handle, String *method, String *url, String *headers,
                             String *body, int64_t timeout_word, String **error);
// The request itself; `http_exchange` is this, or puts it in a span of the
// trace first (observe.c).
#ifdef DESTRIER_OBSERVE
static String *http_exchange_plain(const CurlCalls *calls, Curl *handle, String *method, String *url, String *headers,
                                   String *body, int64_t timeout_word, String **error);
#else
#define http_exchange_plain http_exchange
#endif

// The headers a page rendered for a request passes on to its own server:
// DESTRIER_PAGE_HEADERS for one render, or the request's when the page
// renders one request after another (see destrier_browser_next).
static char *page_headers_now = NULL;
static bool page_serving = false;

static const char *page_forwarded_headers(void) {
    return page_serving ? page_headers_now : getenv("DESTRIER_PAGE_HEADERS");
}

// Whether `url` is at the page's own server, `base` (a scheme, a host and a
// port): `http://127.0.0.1:80801/` is not at `http://127.0.0.1:8080`, nor is
// `http://127.0.0.1:8080@example.com/`. What the request carried goes only
// there.
static bool page_own_url(const char *base, const char *url) {
    if (base == NULL || base[0] == '\0') {
        return false;
    }
    size_t length = strlen(base);
    return strncmp(url, base, length) == 0 && strchr("/?#", url[length]) != NULL;
}

// A page rendering request after request keeps its connections to its own
// server open for the next renders: the handles of finished fetches wait
// here.
static pthread_mutex_t page_handles_lock = PTHREAD_MUTEX_INITIALIZER;
static Curl **page_handles = NULL;
static size_t page_handle_count = 0;

#ifdef DESTRIER_HTTP_OWN
// Reads from the page's own server, over loopback, go by the runtime's own
// client (http_native.c): a write and a read, where libcurl sets up and
// polls for several times that. What only libcurl does (TLS, compressed
// bodies) is asked of it instead: `HTTP_ELSEWHERE`.
static Curl **own_handles = NULL;
static size_t own_handle_count = 0;

static bool own_server_reads(const String *method, const String *url) {
    if (strncmp(url->bytes, "http://", 7) != 0 || strcmp(method->bytes, "GET") != 0) {
        return false;
    }
    for (int64_t index = 0; index < url->length; index++) {
        unsigned char byte = (unsigned char)url->bytes[index];
        if (byte <= ' ' || byte == 0x7f) {
            return false;
        }
    }
    return true;
}

// The answer, or NULL with `error` set; NULL without one when libcurl must
// make the request.
static String *own_server_read(String *method, String *url, String *headers, String *body,
                               int64_t timeout_word, String **error) {
    static CurlCalls own;
    pthread_mutex_lock(&page_handles_lock);
    if (own.easy_init == NULL) {
        native_curl(&own);
    }
    Curl *handle = own_handle_count > 0 ? own_handles[--own_handle_count] : NULL;
    pthread_mutex_unlock(&page_handles_lock);
    if (handle != NULL) {
        own.easy_reset(handle);
    } else {
        handle = own.easy_init();
        if (handle == NULL) {
            out_of_memory();
        }
    }
    *error = NULL;
    String *answer = http_exchange(&own, handle, method, url, headers, body, timeout_word, error);
    pthread_mutex_lock(&page_handles_lock);
    own_handles = realloc(own_handles, (own_handle_count + 1) * sizeof(Curl *));
    if (own_handles == NULL) {
        out_of_memory();
    }
    own_handles[own_handle_count++] = handle;
    pthread_mutex_unlock(&page_handles_lock);
    if (answer == NULL && strcmp((*error)->bytes, HTTP_ELSEWHERE) == 0) {
        destrier_release(*error);
        *error = NULL;
    }
    return answer;
}
#endif

// Plain requests (`get`, `post`...) leave their connection open for the next
// one to the same server, for a few seconds: a loop of them connects and
// shakes hands once. `Client` keeps as many as it needs for as long as it is
// open.
enum { HTTP_WAITING = 8, HTTP_WAIT_MILLISECONDS = 5000 };

typedef struct {
    Curl *handle;
    char *server;
    int64_t since;
} HttpWaiting;

static pthread_mutex_t http_waiting_lock = PTHREAD_MUTEX_INITIALIZER;
static HttpWaiting http_waiting[HTTP_WAITING];

static int64_t http_clock(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

// The scheme, host and port of `url`.
static char *http_server_of(const char *url) {
    const char *start = strstr(url, "://");
    size_t length = start == NULL ? 0 : (size_t)(start - url) + 3;
    length += strcspn(url + length, "/?#");
    char *server = allocate_bytes(length + 1);
    memcpy(server, url, length);
    server[length] = '\0';
    return server;
}

// A handle whose connection to `server` is open, or NULL. Those that waited
// too long are closed on the way.
static Curl *http_waiting_take(const char *server) {
    Curl *found = NULL;
    Curl *old[HTTP_WAITING];
    size_t count = 0;
    int64_t now = http_clock();
    pthread_mutex_lock(&http_waiting_lock);
    for (size_t index = 0; index < HTTP_WAITING; index++) {
        HttpWaiting *each = &http_waiting[index];
        if (each->handle == NULL) {
            continue;
        }
        bool late = now - each->since > HTTP_WAIT_MILLISECONDS;
        if (late || (found == NULL && strcmp(each->server, server) == 0)) {
            if (late) {
                old[count++] = each->handle;
            } else {
                found = each->handle;
            }
            free(each->server);
            *each = (HttpWaiting){0};
        }
    }
    pthread_mutex_unlock(&http_waiting_lock);
    for (size_t index = 0; index < count; index++) {
        curl.easy_cleanup(old[index]);
    }
    return found;
}

// Keeps `handle` (and frees or keeps `server`); the one that waited longest
// goes when there is no room.
static void http_waiting_give(Curl *handle, char *server) {
    pthread_mutex_lock(&http_waiting_lock);
    HttpWaiting *place = &http_waiting[0];
    for (size_t index = 1; index < HTTP_WAITING && place->handle != NULL; index++) {
        HttpWaiting *each = &http_waiting[index];
        if (each->handle == NULL || each->since < place->since) {
            place = each;
        }
    }
    HttpWaiting last = *place;
    *place = (HttpWaiting){handle, server, http_clock()};
    pthread_mutex_unlock(&http_waiting_lock);
    if (last.handle != NULL) {
        curl.easy_cleanup(last.handle);
        free(last.server);
    }
}

String *destrier_http(String *method, String *url, String *headers, String *body,
                    int64_t timeout_word, String **error) {
#ifdef DESTRIER_HTTP_OWN
    const char *base = page_serving ? getenv("DESTRIER_PAGE_BASE") : NULL;
    if (page_own_url(base, url->bytes) && own_server_reads(method, url)) {
        String *answer = own_server_read(method, url, headers, body, timeout_word, error);
        if (answer != NULL || *error != NULL) {
            return answer;
        }
    }
#endif
    pthread_once(&curl_once, load_curl);
    if (curl.problem != NULL) {
        *error = string_from_c(curl.problem);
        return NULL;
    }
    const char *own = page_serving ? getenv("DESTRIER_PAGE_BASE") : NULL;
    bool kept = page_own_url(own, url->bytes);
    Curl *handle = NULL;
    if (kept) {
        pthread_mutex_lock(&page_handles_lock);
        if (page_handle_count > 0) {
            handle = page_handles[--page_handle_count];
        }
        pthread_mutex_unlock(&page_handles_lock);
        if (handle != NULL) {
            // The options of the last fetch go; its connection stays.
            curl.easy_reset(handle);
        }
    }
    char *server = kept ? NULL : http_server_of(url->bytes);
    if (server != NULL) {
        handle = http_waiting_take(server);
        if (handle != NULL) {
            curl.easy_reset(handle);
        }
    }
    if (handle == NULL) {
        handle = curl.easy_init();
    }
    if (handle == NULL) {
        free(server);
        *error = string_from_c("cannot start an HTTP request");
        return NULL;
    }
    String *answer = http_exchange(&curl, handle, method, url, headers, body, timeout_word, error);
    if (server != NULL && answer != NULL) {
        http_waiting_give(handle, server);
        return answer;
    }
    free(server);
    if (kept && answer != NULL) {
        pthread_mutex_lock(&page_handles_lock);
        page_handles = realloc(page_handles, (page_handle_count + 1) * sizeof(Curl *));
        if (page_handles == NULL) {
            out_of_memory();
        }
        page_handles[page_handle_count++] = handle;
        pthread_mutex_unlock(&page_handles_lock);
    } else {
        curl.easy_cleanup(handle);
    }
    return answer;
}

// HTTP clients (`http.Client`): each keeps the handles of its finished
// requests, and with them their open connections, for its next requests,
// until it is closed. Requests running at the same time each take a handle
// of their own.
typedef struct {
    bool open;
    Curl **idle;
    size_t idle_count;
} HttpClient;

static pthread_mutex_t http_clients_lock = PTHREAD_MUTEX_INITIALIZER;
static HttpClient *http_clients = NULL;
static size_t http_client_count = 0;

// A new client, by number (from 1).
int64_t destrier_http_open(void) {
    pthread_mutex_lock(&http_clients_lock);
    http_clients = realloc(http_clients, (http_client_count + 1) * sizeof(HttpClient));
    if (http_clients == NULL) {
        out_of_memory();
    }
    http_clients[http_client_count] = (HttpClient){.open = true};
    int64_t number = (int64_t)++http_client_count;
    pthread_mutex_unlock(&http_clients_lock);
    return small_word(number);
}

// Closes a client's connections. Its requests still running close theirs
// when they finish.
void destrier_http_close(int64_t number_word) {
    int64_t number = is_small(number_word) ? small_value(number_word) : 0;
    Curl **idle = NULL;
    size_t count = 0;
    pthread_mutex_lock(&http_clients_lock);
    if (number >= 1 && (size_t)number <= http_client_count && http_clients[number - 1].open) {
        HttpClient *client = &http_clients[number - 1];
        client->open = false;
        idle = client->idle;
        count = client->idle_count;
        client->idle = NULL;
        client->idle_count = 0;
    }
    pthread_mutex_unlock(&http_clients_lock);
    for (size_t index = 0; index < count; index++) {
        curl.easy_cleanup(idle[index]);
    }
    free(idle);
}

// One request of a client: as `destrier_http`, on a handle that may already
// hold a connection to the server.
String *destrier_http_client(int64_t number_word, String *method, String *url, String *headers,
                           String *body, int64_t timeout_word, String **error) {
    pthread_once(&curl_once, load_curl);
    if (curl.problem != NULL) {
        *error = string_from_c(curl.problem);
        return NULL;
    }
    int64_t number = is_small(number_word) ? small_value(number_word) : 0;
    Curl *handle = NULL;
    pthread_mutex_lock(&http_clients_lock);
    if (number >= 1 && (size_t)number <= http_client_count) {
        HttpClient *client = &http_clients[number - 1];
        if (client->idle_count > 0) {
            handle = client->idle[--client->idle_count];
        }
    }
    pthread_mutex_unlock(&http_clients_lock);
    if (handle == NULL) {
        handle = curl.easy_init();
        if (handle == NULL) {
            *error = string_from_c("cannot start an HTTP request");
            return NULL;
        }
    } else {
        // The options of the last request go; its connection stays.
        curl.easy_reset(handle);
    }
    String *answer = http_exchange(&curl, handle, method, url, headers, body, timeout_word, error);
    bool kept = false;
    pthread_mutex_lock(&http_clients_lock);
    if (number >= 1 && (size_t)number <= http_client_count && http_clients[number - 1].open) {
        HttpClient *client = &http_clients[number - 1];
        client->idle = realloc(client->idle, (client->idle_count + 1) * sizeof(Curl *));
        if (client->idle == NULL) {
            out_of_memory();
        }
        client->idle[client->idle_count++] = handle;
        kept = true;
    }
    pthread_mutex_unlock(&http_clients_lock);
    if (!kept) {
        curl.easy_cleanup(handle);
    }
    return answer;
}

// Why a request cannot be sent as it is written, or NULL: its method, its
// URL or a header holds a character that would end the line it goes on, and
// so let whoever wrote that value add headers or a request of their own
// (spec item 459). In `headers`, `\n` only ends a header's line:
// `header_line` in http.dst writes the one of a name or a value as `\r`.
static const char *http_refusal(const String *method, const String *url, const String *headers) {
    for (int64_t index = 0; index < method->length; index++) {
        unsigned char byte = (unsigned char)method->bytes[index];
        if (byte <= ' ' || byte >= 0x7f || strchr("(),/:;<=>?@[\\]{}\"", byte) != NULL) {
            return "the request's method holds a character a method cannot";
        }
    }
    for (int64_t index = 0; index < url->length; index++) {
        unsigned char byte = (unsigned char)url->bytes[index];
        if (byte < ' ' || byte == 0x7f) {
            return "the URL holds a line break or another control character";
        }
    }
    for (int64_t index = 0; index < headers->length; index++) {
        unsigned char byte = (unsigned char)headers->bytes[index];
        if ((byte < ' ' && byte != '\n' && byte != '\t') || byte == 0x7f) {
            return "a header holds a line break or another control character";
        }
    }
    return NULL;
}

// Sets the options of one request on `handle` but those for its body and
// headers; gives the list of header lines to free after the request.
static CurlList *http_setup(const CurlCalls *calls, Curl *handle, String *method, String *url, String *headers,
                            String *body, char *problem) {
    CurlList *list = NULL;
    const char *line = headers->bytes;
    bool public_only = false;
    long redirects = -1;
    http_rules.body_limit = -1;
    http_rules.too_large = false;
    http_rules.refused = false;
    while (*line != '\0') {
        const char *end = strchr(line, '\n');
        size_t length = end == NULL ? strlen(line) : (size_t)(end - line);
        if (line[0] == ':') {
            // A rule of the request (`rules_text` in http.dst): the first of
            // each kind counts.
            if (strncmp(line, ":public", 7) == 0) {
                public_only = true;
            } else if (strncmp(line, ":redirects ", 11) == 0 && redirects < 0) {
                redirects = strtol(line + 11, NULL, 10);
            } else if (strncmp(line, ":body ", 6) == 0 && http_rules.body_limit < 0) {
                http_rules.body_limit = strtoll(line + 6, NULL, 10);
            }
            line += length + (end == NULL ? 0 : 1);
            continue;
        }
        char *copy = allocate_bytes(length + 1);
        memcpy(copy, line, length);
        copy[length] = '\0';
        list = calls->slist_append(list, copy);
        free(copy);
        line += length + (end == NULL ? 0 : 1);
    }
    // A page rendered for a request passes on the request's language, and
    // its cookies when the server renders personal pages
    // (DESTRIER_PAGE_HEADERS, `name: value` lines), to its own server alone,
    // unless the fetch names that header itself. A redirect to another
    // server leaves the cookies out.
    const char *page_base = getenv("DESTRIER_PAGE_BASE");
    const char *forwarded = page_forwarded_headers();
    if (forwarded != NULL && page_own_url(page_base, url->bytes)) {
        for (const char *at = forwarded; *at != '\0';) {
            const char *end = strchr(at, '\n');
            size_t length = end == NULL ? strlen(at) : (size_t)(end - at);
            const char *colon = memchr(at, ':', length);
            bool named = false;
            if (colon != NULL) {
                size_t name_length = (size_t)(colon - at);
                for (const char *given = headers->bytes; *given != '\0';) {
                    if (strncasecmp(given, at, name_length) == 0 && given[name_length] == ':') {
                        named = true;
                        break;
                    }
                    const char *next = strchr(given, '\n');
                    if (next == NULL) {
                        break;
                    }
                    given = next + 1;
                }
            }
            if (colon != NULL && !named) {
                char *copy = allocate_bytes(length + 1);
                memcpy(copy, at, length);
                copy[length] = '\0';
                list = calls->slist_append(list, copy);
                free(copy);
            }
            at += length + (end == NULL ? 0 : 1);
        }
    }
    calls->easy_setopt(handle, CURL_URL, url->bytes);
    calls->easy_setopt(handle, CURL_NOSIGNAL, 1L);
    calls->easy_setopt(handle, CURL_FOLLOWLOCATION, redirects == 0 ? 0L : 1L);
    calls->easy_setopt(handle, CURL_MAXREDIRS, redirects > 0 ? redirects : 30L);
    if (public_only) {
        calls->easy_setopt(handle, CURL_OPENSOCKETFUNCTION, http_open_public);
        // Straight to the address (a proxy would look the name up itself),
        // over a connection opened under these rules, by HTTP alone.
        calls->easy_setopt(handle, CURL_PROXY, "");
        calls->easy_setopt(handle, CURL_FRESH_CONNECT, 1L);
        calls->easy_setopt(handle, CURL_FORBID_REUSE, 1L);
    }
    // Never the other protocols libcurl knows: `file://` would read this
    // machine's files, `gopher://` speak to any server.
    calls->easy_setopt(handle, CURL_PROTOCOLS, CURL_HTTP_AND_HTTPS);
    calls->easy_setopt(handle, CURL_REDIR_PROTOCOLS, CURL_HTTP_AND_HTTPS);
    calls->easy_setopt(handle, CURL_ACCEPT_ENCODING, "");
    calls->easy_setopt(handle, CURL_ERRORBUFFER, problem);
    calls->easy_setopt(handle, CURL_HTTPHEADER, list);
    // A page rendered by its own server asks that server over loopback
    // (DESTRIER_PAGE_BASE, https://127.0.0.1:<port> when it serves HTTPS),
    // where its certificate names another host: that server is trusted.
    const char *own = getenv("DESTRIER_PAGE_BASE");
    if (own != NULL && strncmp(own, "https://127.0.0.1:", 18) == 0 &&
        page_own_url(own, url->bytes)) {
        calls->easy_setopt(handle, CURL_SSL_VERIFYPEER, 0L);
        calls->easy_setopt(handle, CURL_SSL_VERIFYHOST, 0L);
    }
    if (strcmp(method->bytes, "HEAD") == 0) {
        calls->easy_setopt(handle, CURL_NOBODY, 1L);
    } else if (strcmp(method->bytes, "GET") != 0) {
        calls->easy_setopt(handle, CURL_CUSTOMREQUEST, method->bytes);
        calls->easy_setopt(handle, CURL_POSTFIELDSIZE_LARGE, (long long)body->length);
        calls->easy_setopt(handle, CURL_POSTFIELDS, body->bytes);
    }
    return list;
}

static String *http_exchange_plain(const CurlCalls *calls, Curl *handle, String *method, String *url, String *headers,
                                   String *body, int64_t timeout_word, String **error) {
    char problem[256] = "";
    const char *refusal = http_refusal(method, url, headers);
    if (refusal != NULL) {
        *error = string_from_c(refusal);
        return NULL;
    }
    Buffer received = {0}, head = {0};
    CurlList *list = http_setup(calls, handle, method, url, headers, body, problem);
    int64_t milliseconds = is_small(timeout_word) ? timeout_word >> 1 : 0;
    calls->easy_setopt(handle, CURL_WRITEFUNCTION, http_body);
    calls->easy_setopt(handle, CURL_WRITEDATA, &received);
    calls->easy_setopt(handle, CURL_HEADERFUNCTION, http_header);
    calls->easy_setopt(handle, CURL_HEADERDATA, &head);
    if (milliseconds > 0) {
        calls->easy_setopt(handle, CURL_TIMEOUT_MS, (long)milliseconds);
    }
    int code = calls->easy_perform(handle);
    long status = 0;
    calls->easy_getinfo(handle, CURL_RESPONSE_CODE, &status);
    calls->slist_free_all(list);
    if (code != 0) {
        http_rule_told(problem);
        *error = string_from_c(problem[0] != '\0' ? problem : calls->easy_strerror(code));
        free(received.bytes);
        free(head.bytes);
        return NULL;
    }
    Buffer result = {0};
    char number[32];
    int written = snprintf(number, sizeof number, "%ld\n", status);
    buffer_add(&result, number, (size_t)written);
    buffer_add(&result, head.bytes == NULL ? "" : head.bytes, head.length);
    buffer_add(&result, "\n", 1);
    buffer_add(&result, received.bytes == NULL ? "" : received.bytes, received.length);
    String *text = destrier_string_new(result.bytes, (int64_t)result.length);
    free(result.bytes);
    free(received.bytes);
    free(head.bytes);
    return text;
}
