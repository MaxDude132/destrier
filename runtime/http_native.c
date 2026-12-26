// HTTP requests without libcurl, for the systems where a program cannot load
// it: Android apps (the system's libcurl is not theirs to load) and iOS.
// This is the part of libcurl's easy interface the runtime uses (runtime.c,
// "Library: HTTP"), over the runtime's sockets and its TLS (tls.c, Mbed
// TLS): HTTP/1.1, one connection a request, redirects followed, chunked
// bodies, a timeout. Responses come uncompressed (no Accept-Encoding sent).
//
// Included by runtime.c when DESTRIER_HTTP_NATIVE is defined; load_curl then
// fills its table with these functions.

#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdarg.h>
#include <strings.h>
#include <sys/socket.h>
#include <time.h>
// Apple's systems before macOS 14 / iOS 17 lack MSG_NOSIGNAL (SO_NOSIGPIPE
// is set on each socket there).
#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0
#endif

// TLS from the bundled libraries (tls.c), when `dst` carries them for this
// system: weak, so that a program links without them and only HTTPS fails.
typedef struct DestrierTls DestrierTls;
#ifdef DESTRIER_HTTP_NATIVE
__attribute__((weak)) DestrierTls *destrier_tls_start(int socket, const char *host, int verify,
                                                      const char *root_file, char **error);
__attribute__((weak)) int destrier_tls_send(DestrierTls *tls, const unsigned char *bytes,
                                            size_t length);
__attribute__((weak)) long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes,
                                                size_t length);
__attribute__((weak)) void destrier_tls_end(DestrierTls *tls);
#endif

// The error of a request that is libcurl's to make, where there is one
// (DESTRIER_HTTP_OWN).
#define HTTP_ELSEWHERE "(a request for libcurl)"

struct CurlList {
    char *data;
    struct CurlList *next;
};

typedef size_t (*NativeWrite)(char *bytes, size_t size, size_t count, void *data);

typedef struct {
    char *url;
    char *method;
    const char *body;
    long long body_length;
    bool body_given;
    bool nobody;
    bool follow;
    long redirects;
    // Only public addresses are connected to (`http_public_address`).
    bool public_only;
    // A redirect went to another server than the one asked.
    bool elsewhere;
    bool verify_peer;
    bool verify_host;
    long timeout;
    struct CurlList *headers;
    char *error;
    NativeWrite write;
    void *write_data;
    NativeWrite header;
    void *header_data;
    long status;
    // The connection kept open after a response, for the next request to
    // the same place (as libcurl keeps it, also across resets).
    struct NativeConnection *kept;
    char *kept_place;
} NativeCurl;

static void native_close(struct NativeConnection *connection);

static void *native_easy_init(void) {
    NativeCurl *handle = calloc(1, sizeof(NativeCurl));
    if (handle != NULL) {
        handle->verify_peer = true;
        handle->verify_host = true;
    }
    return handle;
}

static void native_easy_reset(Curl *given) {
    NativeCurl *handle = given;
    free(handle->url);
    free(handle->method);
    struct NativeConnection *kept = handle->kept;
    char *kept_place = handle->kept_place;
    memset(handle, 0, sizeof *handle);
    handle->kept = kept;
    handle->kept_place = kept_place;
    handle->verify_peer = true;
    handle->verify_host = true;
}

static void native_easy_cleanup(Curl *given) {
    if (given != NULL) {
        NativeCurl *handle = given;
        native_easy_reset(given);
        native_close(handle->kept);
        free(handle->kept_place);
        free(given);
    }
}

static int native_easy_setopt(Curl *given, int option, ...) {
    NativeCurl *handle = given;
    va_list arguments;
    va_start(arguments, option);
    switch (option) {
    case CURL_URL:
        free(handle->url);
        handle->url = strdup(va_arg(arguments, const char *));
        break;
    case CURL_CUSTOMREQUEST:
        free(handle->method);
        handle->method = strdup(va_arg(arguments, const char *));
        break;
    case CURL_POSTFIELDS:
        handle->body = va_arg(arguments, const char *);
        handle->body_given = true;
        break;
    case CURL_POSTFIELDSIZE_LARGE:
        handle->body_length = va_arg(arguments, long long);
        break;
    case CURL_NOBODY:
        handle->nobody = va_arg(arguments, long) != 0;
        break;
    case CURL_FOLLOWLOCATION:
        handle->follow = va_arg(arguments, long) != 0;
        break;
    case CURL_MAXREDIRS:
        handle->redirects = va_arg(arguments, long);
        break;
    case CURL_OPENSOCKETFUNCTION:
        handle->public_only = va_arg(arguments, void *) != NULL;
        break;
    case CURL_SSL_VERIFYPEER:
        handle->verify_peer = va_arg(arguments, long) != 0;
        break;
    case CURL_SSL_VERIFYHOST:
        handle->verify_host = va_arg(arguments, long) != 0;
        break;
    case CURL_TIMEOUT_MS:
        handle->timeout = va_arg(arguments, long);
        break;
    case CURL_HTTPHEADER:
        handle->headers = va_arg(arguments, struct CurlList *);
        break;
    case CURL_ERRORBUFFER:
        handle->error = va_arg(arguments, char *);
        break;
    case CURL_WRITEFUNCTION:
        handle->write = va_arg(arguments, NativeWrite);
        break;
    case CURL_WRITEDATA:
        handle->write_data = va_arg(arguments, void *);
        break;
    case CURL_HEADERFUNCTION:
        handle->header = va_arg(arguments, NativeWrite);
        break;
    case CURL_HEADERDATA:
        handle->header_data = va_arg(arguments, void *);
        break;
    default:
        // CURL_NOSIGNAL, CURL_ACCEPT_ENCODING: nothing to do here.
        (void)va_arg(arguments, void *);
        break;
    }
    va_end(arguments);
    return 0;
}

static int native_easy_getinfo(Curl *given, int info, ...) {
    NativeCurl *handle = given;
    va_list arguments;
    va_start(arguments, info);
    if (info == CURL_RESPONSE_CODE) {
        *va_arg(arguments, long *) = handle->status;
    }
    va_end(arguments);
    return 0;
}

static const char *native_easy_strerror(int code) {
    return code == 0 ? "No error" : "HTTP request failed";
}

static struct CurlList *native_slist_append(struct CurlList *list, const char *text) {
    struct CurlList *added = calloc(1, sizeof *added);
    if (added == NULL) {
        out_of_memory();
    }
    added->data = strdup(text);
    if (list == NULL) {
        return added;
    }
    struct CurlList *last = list;
    while (last->next != NULL) {
        last = last->next;
    }
    last->next = added;
    return list;
}

static void native_slist_free_all(struct CurlList *list) {
    while (list != NULL) {
        struct CurlList *next = list->next;
        free(list->data);
        free(list);
        list = next;
    }
}

static int native_global_init(long flags) {
    (void)flags;
    return 0;
}

// ----- One exchange ------------------------------------------------------------------

typedef struct NativeConnection {
    int socket;
    DestrierTls *tls;
    // Read ahead of what was taken.
    char buffer[16384];
    size_t start, end;
    // When the request must be done (milliseconds of the monotonic clock), or 0.
    int64_t deadline;
    // The socket's timeout as last set, in milliseconds.
    int64_t timeout;
} NativeConnection;

static void native_close(NativeConnection *connection) {
    if (connection == NULL) {
        return;
    }
#ifdef DESTRIER_HTTP_NATIVE
    if (connection->tls != NULL) {
        destrier_tls_end(connection->tls);
    }
#endif
    if (connection->socket >= 0) {
        close(connection->socket);
    }
    free(connection);
}

static int64_t native_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

// The time left, for the socket's timeouts: at least a millisecond.
static void native_time_left(NativeConnection *connection) {
    if (connection->deadline == 0) {
        return;
    }
    int64_t left = connection->deadline - native_now();
    if (left < 1) {
        left = 1;
    }
    // Close enough as it is: a connection kept for the next request needs
    // no two system calls each time.
    if (connection->timeout >= left && connection->timeout - left <= left / 16) {
        return;
    }
    connection->timeout = left;
    struct timeval timeout = {.tv_sec = left / 1000, .tv_usec = (left % 1000) * 1000};
    setsockopt(connection->socket, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof timeout);
    setsockopt(connection->socket, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof timeout);
}

static bool native_send(NativeConnection *connection, const char *bytes, size_t length) {
    native_time_left(connection);
#ifdef DESTRIER_HTTP_NATIVE
    if (connection->tls != NULL) {
        return destrier_tls_send(connection->tls, (const unsigned char *)bytes, length) == 0;
    }
#endif
    while (length > 0) {
        ssize_t sent = send(connection->socket, bytes, length, MSG_NOSIGNAL);
        if (sent <= 0) {
            if (sent < 0 && errno == EINTR) {
                continue;
            }
            return false;
        }
        bytes += sent;
        length -= (size_t)sent;
    }
    return true;
}

// Reads more into the buffer: false at the end or on an error.
static bool native_fill(NativeConnection *connection) {
    if (connection->start == connection->end) {
        connection->start = connection->end = 0;
    } else if (connection->end == sizeof connection->buffer) {
        memmove(connection->buffer, connection->buffer + connection->start,
                connection->end - connection->start);
        connection->end -= connection->start;
        connection->start = 0;
    }
    native_time_left(connection);
    size_t room = sizeof connection->buffer - connection->end;
    long got;
#ifdef DESTRIER_HTTP_NATIVE
    if (connection->tls != NULL) {
        got = destrier_tls_receive(connection->tls,
                                   (unsigned char *)connection->buffer + connection->end, room);
    } else
#endif
    {
        do {
            got = recv(connection->socket, connection->buffer + connection->end, room, 0);
        } while (got < 0 && errno == EINTR);
    }
    if (got <= 0) {
        return false;
    }
    connection->end += (size_t)got;
    return true;
}

// A line without its line break, or NULL at the end.
static char *native_line(NativeConnection *connection) {
    for (;;) {
        char *found = memchr(connection->buffer + connection->start, '\n',
                             connection->end - connection->start);
        if (found != NULL) {
            size_t length = (size_t)(found - (connection->buffer + connection->start));
            char *line = allocate_bytes(length + 1);
            memcpy(line, connection->buffer + connection->start, length);
            line[length] = '\0';
            if (length > 0 && line[length - 1] == '\r') {
                line[length - 1] = '\0';
            }
            connection->start += length + 1;
            return line;
        }
        if (connection->end - connection->start == sizeof connection->buffer) {
            return NULL;
        }
        if (!native_fill(connection)) {
            return NULL;
        }
    }
}

// Passes `length` bytes of body on (all of them while `length` is -1, to
// the end of the connection).
static bool native_body(NativeConnection *connection, NativeCurl *handle, long long length) {
    while (length != 0) {
        if (connection->start == connection->end && !native_fill(connection)) {
            return length < 0;
        }
        size_t have = connection->end - connection->start;
        size_t taken = length < 0 || (long long)have < length ? have : (size_t)length;
        if (handle->write != NULL &&
            handle->write(connection->buffer + connection->start, 1, taken,
                          handle->write_data) != taken) {
            // The one who asked wants no more.
            return false;
        }
        connection->start += taken;
        if (length > 0) {
            length -= (long long)taken;
        }
    }
    return true;
}

static int native_fail(NativeCurl *handle, const char *format, ...) {
    if (handle->error != NULL) {
        va_list arguments;
        va_start(arguments, format);
        vsnprintf(handle->error, 256, format, arguments);
        va_end(arguments);
    }
    return 1;
}

// The parts of an http:// or https:// URL.
typedef struct {
    bool secure;
    char host[256];
    char port[8];
    // The path and query, from the `/`.
    char *target;
} NativeUrl;

static bool native_parse_url(const char *url, NativeUrl *parts) {
    memset(parts, 0, sizeof *parts);
    const char *rest;
    if (strncasecmp(url, "https://", 8) == 0) {
        parts->secure = true;
        rest = url + 8;
    } else if (strncasecmp(url, "http://", 7) == 0) {
        rest = url + 7;
    } else {
        return false;
    }
    size_t authority = strcspn(rest, "/?#");
    const char *at = memchr(rest, '@', authority);
    const char *host = at != NULL ? at + 1 : rest;
    size_t host_length = authority - (size_t)(host - rest);
    const char *port = NULL;
    if (host_length > 0 && host[0] == '[') {
        const char *close = memchr(host, ']', host_length);
        if (close == NULL) {
            return false;
        }
        size_t inner = (size_t)(close - host - 1);
        if (inner >= sizeof parts->host) {
            return false;
        }
        memcpy(parts->host, host + 1, inner);
        if (close + 1 < host + host_length && close[1] == ':') {
            port = close + 2;
        }
    } else {
        const char *colon = memchr(host, ':', host_length);
        size_t name = colon != NULL ? (size_t)(colon - host) : host_length;
        if (name == 0 || name >= sizeof parts->host) {
            return false;
        }
        memcpy(parts->host, host, name);
        if (colon != NULL) {
            port = colon + 1;
        }
    }
    size_t port_length = port != NULL ? (size_t)(host + host_length - port) : 0;
    if (port_length > 0 && port_length < sizeof parts->port) {
        memcpy(parts->port, port, port_length);
    } else {
        strcpy(parts->port, parts->secure ? "443" : "80");
    }
    const char *path = rest + authority;
    size_t path_length = strcspn(path, "#");
    parts->target = allocate_bytes(path_length + 2);
    if (path_length == 0 || path[0] != '/') {
        parts->target[0] = '/';
        memcpy(parts->target + 1, path, path_length);
        parts->target[path_length + 1] = '\0';
    } else {
        memcpy(parts->target, path, path_length);
        parts->target[path_length] = '\0';
    }
    return true;
}

// Connects to the host, within the deadline. -1 with the reason written on
// failure.
static int native_connect(NativeCurl *handle, NativeUrl *url, int64_t deadline) {
    struct addrinfo hints = {.ai_family = AF_UNSPEC, .ai_socktype = SOCK_STREAM};
    struct addrinfo *found = NULL;
    int code = getaddrinfo(url->host, url->port, &hints, &found);
    if (code != 0) {
        native_fail(handle, "Could not resolve host: %s", url->host);
        return -1;
    }
    int connected = -1;
    for (struct addrinfo *each = found; each != NULL && connected < 0; each = each->ai_next) {
        if (handle->public_only && !http_public_address(each->ai_addr)) {
            http_rules.refused = true;
            continue;
        }
#ifdef SOCK_CLOEXEC
        int fd = socket(each->ai_family, each->ai_socktype | SOCK_CLOEXEC, each->ai_protocol);
        if (fd < 0) {
            continue;
        }
#else
        // Apple's systems: no SOCK_CLOEXEC, and SIGPIPE turned off per socket.
        int fd = socket(each->ai_family, each->ai_socktype, each->ai_protocol);
        if (fd < 0) {
            continue;
        }
        fcntl(fd, F_SETFD, FD_CLOEXEC);
#ifdef SO_NOSIGPIPE
        int quiet = 1;
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &quiet, sizeof quiet);
#endif
#endif
        int flags = fcntl(fd, F_GETFL, 0);
        fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        int result = connect(fd, each->ai_addr, each->ai_addrlen);
        if (result != 0 && errno == EINPROGRESS) {
            struct pollfd waiting = {.fd = fd, .events = POLLOUT};
            int wait = deadline == 0 ? -1 : (int)(deadline - native_now());
            if (deadline != 0 && wait < 1) {
                wait = 1;
            }
            if (poll(&waiting, 1, wait) == 1) {
                int problem = 0;
                socklen_t size = sizeof problem;
                getsockopt(fd, SOL_SOCKET, SO_ERROR, &problem, &size);
                result = problem == 0 ? 0 : -1;
            } else {
                result = -1;
            }
        }
        if (result == 0) {
            fcntl(fd, F_SETFL, flags);
            int on = 1;
            setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
            connected = fd;
        } else {
            close(fd);
        }
    }
    freeaddrinfo(found);
    if (connected < 0) {
        native_fail(handle, "Failed to connect to %s port %s: Couldn't connect to server",
                    url->host, url->port);
    }
    return connected;
}

// A new connection, with TLS for https; NULL (and `*result` set) when it fails.
static NativeConnection *native_open(NativeCurl *handle, NativeUrl *url, int64_t deadline,
                                     int *result) {
#ifdef DESTRIER_HTTP_NATIVE
    if (url->secure && destrier_tls_start == NULL) {
        *result = native_fail(handle, "HTTPS needs TLS, which this `dst` lacks for this system");
        return NULL;
    }
#else
    if (url->secure) {
        *result = native_fail(handle, HTTP_ELSEWHERE);
        return NULL;
    }
#endif
    NativeConnection *connection = calloc(1, sizeof(NativeConnection));
    if (connection == NULL) {
        out_of_memory();
    }
    connection->deadline = deadline;
    connection->socket = native_connect(handle, url, deadline);
    if (connection->socket < 0) {
        native_close(connection);
        *result = 1;
        return NULL;
    }
#ifdef DESTRIER_HTTP_NATIVE
    if (url->secure) {
        char *problem = NULL;
        int verify = !handle->verify_peer ? 0 : handle->verify_host ? 2 : 1;
        native_time_left(connection);
        connection->tls = destrier_tls_start(connection->socket, url->host, verify, NULL, &problem);
        if (connection->tls == NULL) {
            *result = native_fail(handle, "TLS with %s failed: %s", url->host,
                                  problem != NULL ? problem : "no memory");
            free(problem);
            native_close(connection);
            return NULL;
        }
    }
#endif
    return connection;
}

// A chunked body, passed on chunk by chunk; false when it ends early.
static bool native_chunks(NativeConnection *connection, NativeCurl *handle) {
    for (;;) {
        char *size_line = native_line(connection);
        if (size_line == NULL) {
            return false;
        }
        long long size = strtoll(size_line, NULL, 16);
        free(size_line);
        if (size == 0) {
            // Trailers, to the empty line.
            char *trailer;
            while ((trailer = native_line(connection)) != NULL && trailer[0] != '\0') {
                free(trailer);
            }
            bool ended = trailer != NULL;
            free(trailer);
            return ended;
        }
        if (!native_body(connection, handle, size)) {
            return false;
        }
        char *end = native_line(connection);
        if (end == NULL) {
            return false;
        }
        free(end);
    }
}

static bool native_named(struct CurlList *headers, const char *name) {
    size_t length = strlen(name);
    for (; headers != NULL; headers = headers->next) {
        if (strncasecmp(headers->data, name, length) == 0 && headers->data[length] == ':') {
            return true;
        }
    }
    return false;
}

// One request and its response; `*location` gets a redirect's target.
static int native_exchange(NativeCurl *handle, const char *url_text, const char *method,
                           int64_t deadline, char **location) {
    NativeUrl url;
    if (!native_parse_url(url_text, &url)) {
        return native_fail(handle, "URL rejected: %s", url_text);
    }
    // A kept connection to the same place is used again; if the server
    // closed it meanwhile, the request goes once more over a new one.
    char place[600];
    snprintf(place, sizeof place, "%s://%s:%s %d%d", url.secure ? "https" : "http", url.host,
             url.port, handle->verify_peer, handle->verify_host);
    NativeConnection *connection = NULL;
    bool reused = false;
    if (handle->kept != NULL && handle->kept_place != NULL && !handle->public_only &&
        strcmp(handle->kept_place, place) == 0) {
        connection = handle->kept;
        reused = true;
    } else {
        native_close(handle->kept);
    }
    handle->kept = NULL;
    free(handle->kept_place);
    handle->kept_place = NULL;
    int result = 0;
    bool keep = false;
    if (connection == NULL) {
        connection = native_open(handle, &url, deadline, &result);
        if (connection == NULL) {
            free(url.target);
            return result;
        }
    }
    connection->deadline = deadline;
    // The request: its line, the headers (the program's win over these),
    // and the body.
    Buffer request = {0};
    char line[512];
    buffer_add(&request, method, strlen(method));
    buffer_add(&request, " ", 1);
    buffer_add(&request, url.target, strlen(url.target));
    buffer_add(&request, " HTTP/1.1\r\n", 11);
    bool usual_port = strcmp(url.port, url.secure ? "443" : "80") == 0;
    bool literal_v6 = strchr(url.host, ':') != NULL;
    if (!native_named(handle->headers, "Host")) {
        snprintf(line, sizeof line, "Host: %s%s%s%s%s\r\n", literal_v6 ? "[" : "", url.host,
                 literal_v6 ? "]" : "", usual_port ? "" : ":", usual_port ? "" : url.port);
        buffer_add(&request, line, strlen(line));
    }
    if (!native_named(handle->headers, "Accept")) {
        buffer_add(&request, "Accept: */*\r\n", 13);
    }
    bool sends_body = handle->body_given && strcmp(method, "GET") != 0 &&
                      strcmp(method, "HEAD") != 0;
    if (sends_body && !native_named(handle->headers, "Content-Length")) {
        snprintf(line, sizeof line, "Content-Length: %lld\r\n", handle->body_length);
        buffer_add(&request, line, strlen(line));
    }
    for (struct CurlList *each = handle->headers; each != NULL; each = each->next) {
        // `Name:` alone removes a header, as with libcurl.
        size_t length = strlen(each->data);
        if (length > 0 && each->data[length - 1] == ':') {
            continue;
        }
        if (handle->elsewhere && (strncasecmp(each->data, "Authorization:", 14) == 0 ||
                                  strncasecmp(each->data, "Cookie:", 7) == 0)) {
            continue;
        }
        buffer_add(&request, each->data, length);
        buffer_add(&request, "\r\n", 2);
    }
    buffer_add(&request, "\r\n", 2);
    if (sends_body && handle->body_length > 0) {
        buffer_add(&request, handle->body, (size_t)handle->body_length);
    }
    bool sent = native_send(connection, request.bytes, request.length);
    free(request.bytes);
    if (!sent) {
        if (reused) {
            goto again;
        }
        result = native_fail(handle, "Failed sending data to %s", url.host);
        goto done;
    }
    // The response: interim ones (100 Continue) are passed over.
    long long length = -1;
    bool chunked = false;
    for (;;) {
        char *status = native_line(connection);
        if (status == NULL && reused) {
            goto again;
        }
        if (status == NULL) {
            result = native_fail(handle, native_now() >= deadline && deadline != 0
                                             ? "Operation timed out"
                                             : "Empty reply from server");
            goto done;
        }
        int code = 0;
        if (sscanf(status, "HTTP/%*s %d", &code) != 1) {
            free(status);
            result = native_fail(handle, "Unsupported response from %s", url.host);
            goto done;
        }
        handle->status = code;
        reused = false;
        keep = strncmp(status, "HTTP/1.0", 8) != 0;
        if (handle->header != NULL) {
            handle->header(status, 1, strlen(status), handle->header_data);
        }
        free(status);
        length = -1;
        chunked = false;
        for (;;) {
            char *header = native_line(connection);
            if (header == NULL) {
                result = native_fail(handle, "The response from %s ended early", url.host);
                goto done;
            }
            if (header[0] == '\0') {
                free(header);
                break;
            }
            if (handle->header != NULL) {
                handle->header(header, 1, strlen(header), handle->header_data);
            }
            if (strncasecmp(header, "Connection:", 11) == 0) {
                if (strcasestr(header + 11, "close") != NULL) {
                    keep = false;
                } else if (strcasestr(header + 11, "keep-alive") != NULL) {
                    keep = true;
                }
            }
            if (strncasecmp(header, "Content-Length:", 15) == 0) {
                length = strtoll(header + 15, NULL, 10);
            } else if (strncasecmp(header, "Transfer-Encoding:", 18) == 0 &&
                       strcasestr(header + 18, "chunked") != NULL) {
                chunked = true;
            } else if (strncasecmp(header, "Location:", 9) == 0 && location != NULL) {
                const char *value = header + 9;
                while (*value == ' ' || *value == '\t') {
                    value++;
                }
                free(*location);
                *location = strdup(value);
            }
#ifndef DESTRIER_HTTP_NATIVE
            // Compressed: libcurl undoes that.
            if (strncasecmp(header, "Content-Encoding:", 17) == 0) {
                free(header);
                result = native_fail(handle, HTTP_ELSEWHERE);
                goto done;
            }
#endif
            free(header);
        }
        if (code >= 200 || code == 101) {
            break;
        }
        free(*location);
        *location = NULL;
    }
    bool redirect = handle->follow && *location != NULL &&
                    (handle->status == 301 || handle->status == 302 ||
                     handle->status == 303 || handle->status == 307 ||
                     handle->status == 308);
    if (!redirect) {
        free(*location);
        *location = NULL;
    }
    // No body after HEAD, 204 and 304; a redirect's body is dropped.
    if (handle->nobody || strcmp(method, "HEAD") == 0 || handle->status == 204 ||
        handle->status == 304) {
        goto done;
    }
    if (redirect) {
        // The body is read and dropped, so that the connection can be kept.
        NativeWrite write = handle->write;
        handle->write = NULL;
        bool read = chunked || length >= 0;
        if (read && !chunked) {
            read = native_body(connection, handle, length);
        } else if (chunked) {
            read = native_chunks(connection, handle);
        }
        handle->write = write;
        keep = keep && read;
        goto done;
    }
    if (chunked) {
        if (!native_chunks(connection, handle)) {
            result = native_fail(handle, "The response from %s ended early", url.host);
        }
    } else if (!native_body(connection, handle, length)) {
        result = native_fail(handle, native_now() >= deadline && deadline != 0
                                         ? "Operation timed out"
                                         : "The response from %s ended early",
                             url.host);
    } else if (length < 0) {
        // Read to the end of the connection: nothing left to keep.
        keep = false;
    }
done:
    if (result == 0 && keep && connection->start == connection->end) {
        handle->kept = connection;
        handle->kept_place = strdup(place);
    } else {
        native_close(connection);
    }
    free(url.target);
    return result;
again:
    native_close(connection);
    free(url.target);
    return native_exchange(handle, url_text, method, deadline, location);
}

// A redirect's target, from the URL it came from: absolute, from the
// host's root, or beside the path.
static char *native_resolve(const char *from, const char *to) {
    if (strncasecmp(to, "http://", 7) == 0 || strncasecmp(to, "https://", 8) == 0) {
        return strdup(to);
    }
    const char *scheme_end = strstr(from, "://");
    const char *authority = scheme_end != NULL ? scheme_end + 3 : from;
    const char *path = authority + strcspn(authority, "/?#");
    size_t keep;
    if (strncmp(to, "//", 2) == 0) {
        keep = scheme_end != NULL ? (size_t)(scheme_end - from) + 1 : 0;
    } else if (to[0] == '/') {
        keep = (size_t)(path - from);
    } else {
        const char *end = path + strcspn(path, "?#");
        const char *slash = end;
        while (slash > path && slash[-1] != '/') {
            slash--;
        }
        keep = (size_t)(slash - from);
        if (slash == path) {
            char *joined = allocate_bytes(keep + strlen(to) + 2);
            memcpy(joined, from, keep);
            joined[keep] = '/';
            strcpy(joined + keep + 1, to);
            return joined;
        }
    }
    char *joined = allocate_bytes(keep + strlen(to) + 1);
    memcpy(joined, from, keep);
    strcpy(joined + keep, to);
    return joined;
}

// Whether two URLs name the same scheme, host and port.
static bool native_same_place(const char *left, const char *right) {
    NativeUrl one, other;
    if (!native_parse_url(left, &one)) {
        return false;
    }
    bool same = false;
    if (native_parse_url(right, &other)) {
        same = one.secure == other.secure && strcasecmp(one.host, other.host) == 0 &&
               strcmp(one.port, other.port) == 0;
        free(other.target);
    }
    free(one.target);
    return same;
}

static int native_easy_perform(Curl *given) {
    NativeCurl *handle = given;
    if (handle->url == NULL) {
        return native_fail(handle, "No URL set");
    }
    if (handle->error != NULL) {
        handle->error[0] = '\0';
    }
    int64_t deadline = handle->timeout > 0 ? native_now() + handle->timeout : 0;
    char *url = strdup(handle->url);
    char *method = strdup(handle->nobody ? "HEAD" : handle->method != NULL ? handle->method
                                         : handle->body_given          ? "POST"
                                                                        : "GET");
    int result = 0;
    handle->elsewhere = false;
    for (int redirects = 0;; redirects++) {
        char *location = NULL;
        result = native_exchange(handle, url, method, deadline, &location);
        if (result != 0 || location == NULL) {
            free(location);
            break;
        }
        if (redirects == handle->redirects) {
            free(location);
            result = native_fail(handle, "Maximum (%ld) redirects followed", handle->redirects);
            break;
        }
        char *next = native_resolve(url, location);
        free(location);
        // As libcurl: another server gets neither cookies nor credentials.
        handle->elsewhere = handle->elsewhere || !native_same_place(url, next);
        free(url);
        url = next;
        // As libcurl: 303, and 301/302 after a POST, go on with GET.
        if (handle->status == 303 ||
            ((handle->status == 301 || handle->status == 302) && strcmp(method, "POST") == 0)) {
            free(method);
            method = strdup("GET");
            handle->body_given = false;
        }
    }
    free(url);
    free(method);
    return result;
}

static void native_curl(CurlCalls *calls) {
    calls->easy_init = native_easy_init;
    calls->easy_setopt = native_easy_setopt;
    calls->easy_perform = native_easy_perform;
    calls->easy_getinfo = native_easy_getinfo;
    calls->easy_cleanup = native_easy_cleanup;
    calls->easy_reset = native_easy_reset;
    calls->easy_strerror = native_easy_strerror;
    calls->slist_append = native_slist_append;
    calls->slist_free_all = native_slist_free_all;
    calls->global_init = native_global_init;
}
