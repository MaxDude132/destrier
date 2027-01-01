// The runtime's websocket client (RFC 6455), over the runtime's sockets and
// the bundled Mbed TLS for wss:// (tls.c). Compiled into programs that use
// the `http` module's `WebSocket` and into apps of the `graphics` module
// (driver.rs adds it), on every system but the browser, whose own WebSocket
// serves pages (runtime/destrier.js).
//
// A connection is opened by a thread of its own, which then reads the
// server's frames: each message, the opening and the end are handed to the
// connection's listener. Plain programs keep them in a queue that
// `receive` takes from (`destrier_socket_run`, `destrier_socket_messages`);
// an app's window gets them as events (graphics.c). Texts sent before the
// connection opened wait and go out once it has. Frames go out whole under
// the connection's lock, so that a reply to a ping and the program's own
// messages never interleave, and so that TLS is only used by one thread at a
// time (the reading thread waits for the socket to be readable before it
// takes the lock).

#ifndef DESTRIER_WINDOWS
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sys/socket.h>
#endif
#include <ctype.h>
#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <strings.h>

#ifndef SHUT_RDWR
#define SHUT_RDWR 2
#endif

typedef struct DestrierTls DestrierTls;
DestrierTls *destrier_tls_start(int socket, const char *host, int verify, const char *root_file,
                                char **error);
int destrier_tls_send(DestrierTls *tls, const unsigned char *bytes, size_t length);
long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes, size_t length);
long destrier_tls_pending(DestrierTls *tls);
void destrier_tls_end(DestrierTls *tls);
void destrier_sha1(const unsigned char *input, size_t length, unsigned char out[20]);
int destrier_random_bytes(unsigned char *out, size_t length);

// The largest message taken, as the server's (16 MB).
#define WS_MESSAGE_LIMIT (16 * 1024 * 1024)

// What a listener hears.
enum {
    WS_OPENED,  // the server accepted: the bytes are the protocol it chose
    WS_TEXT,    // a text message
    WS_BINARY,  // a binary message
    WS_CLOSED,  // the end: `code` and the reason (1006 and why, when lost)
};

typedef void (*WsListener)(void *data, int kind, int code, const char *bytes, size_t length);

// ----- Growing bytes -----------------------------------------------------------------

typedef struct {
    char *bytes;
    size_t length;
    size_t capacity;
} WsBytes;

static void ws_add(WsBytes *buffer, const void *bytes, size_t length) {
    if (buffer->length + length + 1 > buffer->capacity) {
        size_t capacity = buffer->capacity == 0 ? 256 : buffer->capacity;
        while (capacity < buffer->length + length + 1) {
            capacity *= 2;
        }
        buffer->bytes = realloc(buffer->bytes, capacity);
        if (buffer->bytes == NULL) {
            abort();
        }
        buffer->capacity = capacity;
    }
    memcpy(buffer->bytes + buffer->length, bytes, length);
    buffer->length += length;
    buffer->bytes[buffer->length] = '\0';
}

static void ws_add_c(WsBytes *buffer, const char *text) {
    ws_add(buffer, text, strlen(text));
}

static char *ws_format(const char *format, ...) {
    va_list arguments;
    va_start(arguments, format);
    char *text = NULL;
    int length = vsnprintf(NULL, 0, format, arguments);
    va_end(arguments);
    if (length >= 0) {
        text = malloc((size_t)length + 1);
        if (text != NULL) {
            va_start(arguments, format);
            vsnprintf(text, (size_t)length + 1, format, arguments);
            va_end(arguments);
        }
    }
    return text;
}

// ----- Base64 (binary messages cross to Destrier as base64 text) -------------------

static const char ws_alphabet[] =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

static void ws_base64(WsBytes *out, const unsigned char *bytes, size_t length) {
    for (size_t at = 0; at < length; at += 3) {
        unsigned value = (unsigned)bytes[at] << 16;
        if (at + 1 < length) {
            value |= (unsigned)bytes[at + 1] << 8;
        }
        if (at + 2 < length) {
            value |= bytes[at + 2];
        }
        char four[4] = {ws_alphabet[(value >> 18) & 63], ws_alphabet[(value >> 12) & 63],
                        at + 1 < length ? ws_alphabet[(value >> 6) & 63] : '=',
                        at + 2 < length ? ws_alphabet[value & 63] : '='};
        ws_add(out, four, 4);
    }
}

// Decodes base64 (whitespace skipped); false on a character that is not.
static bool ws_unbase64(WsBytes *out, const char *text, size_t length) {
    unsigned value = 0;
    int bits = 0;
    for (size_t at = 0; at < length; at++) {
        char c = text[at];
        if (c == '=' || c == '\n' || c == '\r' || c == ' ') {
            continue;
        }
        const char *found = memchr(ws_alphabet, c, 64);
        if (found == NULL || c == '\0') {
            return false;
        }
        value = (value << 6) | (unsigned)(found - ws_alphabet);
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            unsigned char byte = (unsigned char)((value >> bits) & 0xFF);
            ws_add(out, &byte, 1);
        }
    }
    return true;
}

// Whether the bytes are UTF-8 text (a text message must be).
static bool ws_utf8(const unsigned char *bytes, size_t length) {
    size_t at = 0;
    while (at < length) {
        unsigned char c = bytes[at];
        size_t more;
        unsigned minimum;
        unsigned code;
        if (c < 0x80) {
            at++;
            continue;
        } else if ((c & 0xE0) == 0xC0) {
            more = 1, minimum = 0x80, code = c & 0x1F;
        } else if ((c & 0xF0) == 0xE0) {
            more = 2, minimum = 0x800, code = c & 0x0F;
        } else if ((c & 0xF8) == 0xF0) {
            more = 3, minimum = 0x10000, code = c & 0x07;
        } else {
            return false;
        }
        for (size_t index = 1; index <= more; index++) {
            if (at + index >= length || (bytes[at + index] & 0xC0) != 0x80) {
                return false;
            }
            code = (code << 6) | (bytes[at + index] & 0x3F);
        }
        if (code < minimum || code > 0x10FFFF || (code >= 0xD800 && code <= 0xDFFF)) {
            return false;
        }
        at += more + 1;
    }
    return true;
}

// ----- URLs ------------------------------------------------------------------------

// The parts of a ws://, wss://, http:// or https:// URL.
typedef struct {
    bool secure;
    char host[256];
    char port[8];
    bool default_port;
    // The path and query, from the `/`.
    char *target;
} WsUrl;

static bool ws_parse_url(const char *url, WsUrl *parts) {
    memset(parts, 0, sizeof *parts);
    const char *rest;
    if (strncasecmp(url, "wss://", 6) == 0) {
        parts->secure = true;
        rest = url + 6;
    } else if (strncasecmp(url, "ws://", 5) == 0) {
        rest = url + 5;
    } else if (strncasecmp(url, "https://", 8) == 0) {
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
        if (inner == 0 || inner >= sizeof parts->host) {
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
        parts->default_port = true;
    }
    const char *path = rest + authority;
    size_t path_length = strcspn(path, "#");
    parts->target = malloc(path_length + 2);
    if (parts->target == NULL) {
        abort();
    }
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

// ----- Connections -----------------------------------------------------------------

typedef struct WsMessage {
    int kind;
    int code;
    char *bytes;
    size_t length;
    struct WsMessage *next;
} WsMessage;

typedef struct WsConnection {
    char *url;
    // "Name: value" lines.
    char *headers;
    int64_t timeout;
    int socket;
    DestrierTls *tls;
    // Held while a frame goes out, and while TLS reads.
    pthread_mutex_t io;
    // Guards what follows.
    pthread_mutex_t lock;
    pthread_cond_t changed;
    bool open;          // the handshake succeeded
    bool ending;        // WS_CLOSED is being told (claimed once)
    bool ended;         // WS_CLOSED was told (or the connection never opened)
    bool closing;       // the program closed it: its close frame went out
    bool released;      // the program forgot it: the thread frees it at the end
    bool thread_done;
    char *protocol;     // the server's choice
    // Texts sent before the connection opened: frames, ready to go.
    WsBytes waiting;
    // Messages heard and not yet taken (plain programs).
    WsMessage *first, *last;
    WsListener listener;
    void *listener_data;
    // Read ahead of what was taken.
    unsigned char buffer[16384];
    size_t start, end;
} WsConnection;

static pthread_mutex_t ws_lock = PTHREAD_MUTEX_INITIALIZER;
static WsConnection **ws_connections = NULL;
static size_t ws_connection_count = 0;

static WsConnection *ws_find(int64_t number) {
    WsConnection *found = NULL;
    pthread_mutex_lock(&ws_lock);
    if (number >= 1 && (size_t)number <= ws_connection_count) {
        found = ws_connections[number - 1];
    }
    pthread_mutex_unlock(&ws_lock);
    return found;
}

static int64_t ws_now(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

// Writes every byte; false when the connection failed.
static bool ws_write(WsConnection *connection, const char *bytes, size_t length) {
    if (connection->tls != NULL) {
        return destrier_tls_send(connection->tls, (const unsigned char *)bytes, length) == 0;
    }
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

// Reads more into the buffer: false at the end or on an error. Waits for
// the socket to be readable before taking the lock, so that frames can go
// out meanwhile.
static bool ws_fill(WsConnection *connection) {
    if (connection->start == connection->end) {
        connection->start = connection->end = 0;
    } else if (connection->end == sizeof connection->buffer) {
        memmove(connection->buffer, connection->buffer + connection->start,
                connection->end - connection->start);
        connection->end -= connection->start;
        connection->start = 0;
    }
    bool pending = false;
    if (connection->tls != NULL) {
        pthread_mutex_lock(&connection->io);
        pending = destrier_tls_pending(connection->tls) > 0;
        pthread_mutex_unlock(&connection->io);
    }
    if (!pending) {
        struct pollfd wanted = {.fd = connection->socket, .events = POLLIN};
        int ready;
        do {
            ready = poll(&wanted, 1, -1);
        } while (ready < 0 && errno == EINTR);
        if (ready < 0) {
            return false;
        }
    }
    size_t room = sizeof connection->buffer - connection->end;
    long got;
    if (connection->tls != NULL) {
        pthread_mutex_lock(&connection->io);
        got = destrier_tls_receive(connection->tls, connection->buffer + connection->end, room);
        pthread_mutex_unlock(&connection->io);
    } else {
        do {
            got = recv(connection->socket, (char *)connection->buffer + connection->end, room, 0);
        } while (got < 0 && errno == EINTR);
    }
    if (got <= 0) {
        return false;
    }
    connection->end += (size_t)got;
    return true;
}

// The next `length` bytes, copied into `out`; false when the connection
// ended first.
static bool ws_take(WsConnection *connection, unsigned char *out, size_t length) {
    while (length > 0) {
        if (connection->start == connection->end && !ws_fill(connection)) {
            return false;
        }
        size_t have = connection->end - connection->start;
        size_t taken = have < length ? have : length;
        memcpy(out, connection->buffer + connection->start, taken);
        connection->start += taken;
        out += taken;
        length -= taken;
    }
    return true;
}

// A line of the handshake's answer, without its line break; NULL at the end.
static char *ws_line(WsConnection *connection) {
    WsBytes line = {0};
    for (;;) {
        unsigned char c;
        if (!ws_take(connection, &c, 1)) {
            free(line.bytes);
            return NULL;
        }
        if (c == '\n') {
            break;
        }
        if (c != '\r') {
            ws_add(&line, &c, 1);
        }
        if (line.length > 65536) {
            free(line.bytes);
            return NULL;
        }
    }
    if (line.bytes == NULL) {
        ws_add(&line, "", 0);
    }
    return line.bytes;
}

// A frame as the client sends it: masked.
static void ws_frame(WsBytes *out, int opcode, const char *bytes, size_t length) {
    unsigned char head[14];
    size_t size = 0;
    head[size++] = (unsigned char)(0x80 | opcode);
    if (length < 126) {
        head[size++] = (unsigned char)(0x80 | length);
    } else if (length <= 0xFFFF) {
        head[size++] = 0x80 | 126;
        head[size++] = (unsigned char)(length >> 8);
        head[size++] = (unsigned char)length;
    } else {
        head[size++] = 0x80 | 127;
        for (int shift = 56; shift >= 0; shift -= 8) {
            head[size++] = (unsigned char)((uint64_t)length >> shift);
        }
    }
    unsigned char mask[4];
    if (destrier_random_bytes(mask, 4) != 0) {
        uint32_t fallback = (uint32_t)ws_now() * 2654435761u;
        memcpy(mask, &fallback, 4);
    }
    memcpy(head + size, mask, 4);
    size += 4;
    ws_add(out, head, size);
    size_t at = out->length;
    ws_add(out, bytes, length);
    for (size_t index = 0; index < length; index++) {
        out->bytes[at + index] ^= (char)mask[index % 4];
    }
}

// Sends a frame now; false when the connection failed.
static bool ws_send_frame(WsConnection *connection, int opcode, const char *bytes,
                          size_t length) {
    WsBytes frame = {0};
    ws_frame(&frame, opcode, bytes, length);
    pthread_mutex_lock(&connection->io);
    bool sent = ws_write(connection, frame.bytes, frame.length);
    pthread_mutex_unlock(&connection->io);
    free(frame.bytes);
    return sent;
}

// The close frame's payload: the code, then the reason (at most 123 bytes).
static void ws_close_payload(WsBytes *out, int code, const char *reason) {
    unsigned char two[2] = {(unsigned char)(code >> 8), (unsigned char)code};
    ws_add(out, two, 2);
    size_t length = strlen(reason);
    if (length > 123) {
        length = 123;
        // Not in the middle of a character.
        while (length > 0 && ((unsigned char)reason[length] & 0xC0) == 0x80) {
            length--;
        }
    }
    ws_add(out, reason, length);
}

// Hands what was heard to the listener.
static void ws_tell(WsConnection *connection, int kind, int code, const char *bytes,
                    size_t length) {
    connection->listener(connection->listener_data, kind, code, bytes, length);
}

// A plain program's listener: the queue.
static void ws_keep(void *data, int kind, int code, const char *bytes, size_t length) {
    WsConnection *connection = data;
    WsMessage *message = calloc(1, sizeof(WsMessage));
    if (message == NULL) {
        abort();
    }
    message->kind = kind;
    message->code = code;
    message->bytes = malloc(length + 1);
    if (message->bytes == NULL) {
        abort();
    }
    memcpy(message->bytes, bytes, length);
    message->bytes[length] = '\0';
    message->length = length;
    pthread_mutex_lock(&connection->lock);
    if (kind == WS_OPENED) {
        // The protocol is the connection's already.
        free(message->bytes);
        free(message);
    } else {
        if (connection->last != NULL) {
            connection->last->next = message;
        } else {
            connection->first = message;
        }
        connection->last = message;
    }
    pthread_cond_broadcast(&connection->changed);
    pthread_mutex_unlock(&connection->lock);
}

// Connects to the host within the time given; -1 with `*error` set on failure.
static int ws_connect(WsUrl *url, int64_t deadline, char **error) {
    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    struct addrinfo *found = NULL;
    int looked = getaddrinfo(url->host, url->port, &hints, &found);
    if (looked != 0) {
        *error = ws_format("cannot find the host %s", url->host);
        return -1;
    }
    int connected = -1;
    int last = ECONNREFUSED;
    for (struct addrinfo *each = found; each != NULL && connected < 0; each = each->ai_next) {
#ifdef SOCK_CLOEXEC
        int fd = socket(each->ai_family, each->ai_socktype | SOCK_CLOEXEC, each->ai_protocol);
        if (fd < 0) {
            last = errno;
            continue;
        }
#else
        int fd = socket(each->ai_family, each->ai_socktype, each->ai_protocol);
        if (fd < 0) {
            last = errno;
            continue;
        }
        fcntl(fd, F_SETFD, FD_CLOEXEC);
#ifdef SO_NOSIGPIPE
        int quiet = 1;
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &quiet, sizeof quiet);
#endif
#endif
        socket_blocking(fd, 0);
        int result = connect(fd, each->ai_addr, each->ai_addrlen);
        if (result != 0 && errno == EINPROGRESS) {
            struct pollfd waiting = {.fd = fd, .events = POLLOUT};
            int wait = (int)(deadline - ws_now());
            if (wait < 1) {
                wait = 1;
            }
            int ready = poll(&waiting, 1, wait);
            if (ready == 1) {
                int problem = 0;
                socklen_t size = sizeof problem;
                getsockopt(fd, SOL_SOCKET, SO_ERROR, (void *)&problem, &size);
                result = problem == 0 ? 0 : -1;
#ifdef DESTRIER_WINDOWS
                WSASetLastError(problem);
                destrier_win_socket_errno();
#else
                errno = problem;
#endif
            } else {
                result = -1;
                errno = ready == 0 ? ETIMEDOUT : errno;
            }
        }
        if (result == 0) {
            socket_blocking(fd, 1);
            int on = 1;
            setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, (void *)&on, sizeof on);
            connected = fd;
        } else {
            last = errno;
            socket_close(fd);
        }
    }
    freeaddrinfo(found);
    if (connected < 0) {
        *error = ws_format("cannot connect to %s port %s: %s", url->host, url->port,
                           strerror(last));
    }
    return connected;
}

// Sets the socket's timeouts for the handshake (0: none, for the messages).
static void ws_timeouts(int socket, int64_t milliseconds) {
    struct timeval limit = {(time_t)(milliseconds / 1000), (long)(milliseconds % 1000 * 1000)};
    setsockopt(socket, SOL_SOCKET, SO_RCVTIMEO, (void *)&limit, sizeof limit);
    setsockopt(socket, SOL_SOCKET, SO_SNDTIMEO, (void *)&limit, sizeof limit);
}

// Whether a header line names `name` (case aside); its value then.
static const char *ws_header_value(const char *line, const char *name) {
    size_t length = strlen(name);
    if (strncasecmp(line, name, length) != 0 || line[length] != ':') {
        return NULL;
    }
    const char *value = line + length + 1;
    while (*value == ' ' || *value == '\t') {
        value++;
    }
    return value;
}

static bool ws_has_token(const char *value, const char *token) {
    size_t length = strlen(token);
    for (const char *at = value; *at != '\0';) {
        while (*at == ' ' || *at == ',' || *at == '\t') {
            at++;
        }
        size_t word = strcspn(at, ", \t");
        if (word == length && strncasecmp(at, token, length) == 0) {
            return true;
        }
        at += word;
    }
    return false;
}

// Connects and shakes hands. NULL on success, else why not (allocated).
static char *ws_handshake(WsConnection *connection) {
    WsUrl url;
    for (const char *at = connection->url; *at != '\0'; at++) {
        if ((unsigned char)*at <= ' ' || *at == 0x7f) {
            return ws_format("the URL holds a space, a line break or another control character");
        }
    }
    for (const char *at = connection->headers; *at != '\0'; at++) {
        if (((unsigned char)*at < ' ' && *at != '\n' && *at != '\t') || *at == 0x7f) {
            return ws_format("a header holds a line break or another control character");
        }
    }
    if (!ws_parse_url(connection->url, &url)) {
        return ws_format("`%s` is not a ws://, wss://, http:// or https:// URL", connection->url);
    }
    int64_t deadline = ws_now() + (connection->timeout > 0 ? connection->timeout : 30000);
    char *problem = NULL;
    connection->socket = ws_connect(&url, deadline, &problem);
    if (connection->socket < 0) {
        free(url.target);
        return problem;
    }
    int64_t left = deadline - ws_now();
    ws_timeouts(connection->socket, left < 1 ? 1 : left);
    if (url.secure) {
        connection->tls = destrier_tls_start(connection->socket, url.host, 2, NULL, &problem);
        if (connection->tls == NULL) {
            char *why = ws_format("TLS with %s failed: %s", url.host,
                                  problem != NULL ? problem : "out of memory");
            free(problem);
            free(url.target);
            return why;
        }
    }
    unsigned char nonce[16];
    if (destrier_random_bytes(nonce, sizeof nonce) != 0) {
        for (size_t index = 0; index < sizeof nonce; index++) {
            nonce[index] = (unsigned char)(ws_now() >> (index % 8));
        }
    }
    WsBytes key = {0};
    ws_base64(&key, nonce, sizeof nonce);
    WsBytes request = {0};
    ws_add_c(&request, "GET ");
    ws_add_c(&request, url.target);
    ws_add_c(&request, " HTTP/1.1\r\nHost: ");
    bool bracketed = strchr(url.host, ':') != NULL;
    if (bracketed) {
        ws_add_c(&request, "[");
    }
    ws_add_c(&request, url.host);
    if (bracketed) {
        ws_add_c(&request, "]");
    }
    if (!url.default_port) {
        ws_add_c(&request, ":");
        ws_add_c(&request, url.port);
    }
    ws_add_c(&request, "\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ");
    ws_add_c(&request, key.bytes);
    ws_add_c(&request, "\r\nSec-WebSocket-Version: 13\r\n");
    bool asked_protocol = false;
    for (const char *line = connection->headers; *line != '\0';) {
        size_t length = strcspn(line, "\n");
        if (length > 0) {
            if (strncasecmp(line, "sec-websocket-protocol:", 23) == 0) {
                asked_protocol = true;
            }
            ws_add(&request, line, length);
            ws_add_c(&request, "\r\n");
        }
        line += length;
        if (*line == '\n') {
            line++;
        }
    }
    ws_add_c(&request, "\r\n");
    free(url.target);
    bool sent = ws_write(connection, request.bytes, request.length);
    free(request.bytes);
    if (!sent) {
        free(key.bytes);
        return ws_format("the connection to %s was lost", url.host);
    }
    char *status = ws_line(connection);
    if (status == NULL) {
        free(key.bytes);
        return ws_format("%s gave no answer", url.host);
    }
    int code = 0;
    const char *space = strchr(status, ' ');
    if (strncmp(status, "HTTP/", 5) == 0 && space != NULL) {
        code = atoi(space + 1);
    }
    bool upgraded = false, connection_upgrade = false, accepted = false;
    char *protocol = NULL;
    // What the server must answer: SHA-1 of the key and the protocol's GUID.
    WsBytes expected = {0};
    {
        WsBytes joined = {0};
        ws_add_c(&joined, key.bytes);
        ws_add_c(&joined, "258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        unsigned char digest[20];
        destrier_sha1((const unsigned char *)joined.bytes, joined.length, digest);
        ws_base64(&expected, digest, sizeof digest);
        free(joined.bytes);
    }
    free(key.bytes);
    for (;;) {
        char *line = ws_line(connection);
        if (line == NULL) {
            free(status);
            free(expected.bytes);
            free(protocol);
            return ws_format("%s ended the connection during the handshake", url.host);
        }
        if (line[0] == '\0') {
            free(line);
            break;
        }
        const char *value;
        if ((value = ws_header_value(line, "upgrade")) != NULL) {
            upgraded = ws_has_token(value, "websocket");
        } else if ((value = ws_header_value(line, "connection")) != NULL) {
            connection_upgrade = ws_has_token(value, "upgrade");
        } else if ((value = ws_header_value(line, "sec-websocket-accept")) != NULL) {
            accepted = strcmp(value, expected.bytes) == 0;
        } else if ((value = ws_header_value(line, "sec-websocket-protocol")) != NULL) {
            free(protocol);
            protocol = strdup(value);
        }
        free(line);
    }
    free(expected.bytes);
    char *why = NULL;
    if (code != 101) {
        // The server refused: its status line says why.
        why = ws_format("the server answered %s", space != NULL ? space + 1 : status);
    } else if (!upgraded || !connection_upgrade || !accepted) {
        why = ws_format("the server's answer is not a websocket's");
    } else if (protocol != NULL && !asked_protocol) {
        why = ws_format("the server chose a protocol (%s) that was not asked for", protocol);
    }
    free(status);
    if (why != NULL) {
        free(protocol);
        return why;
    }
    connection->protocol = protocol != NULL ? protocol : strdup("");
    ws_timeouts(connection->socket, 0);
    return NULL;
}

// Tells the listener of the end, once, then marks it: a thread waiting for
// the end finds the close (and its reason) queued when it wakes.
static void ws_end(WsConnection *connection, int code, const char *reason) {
    pthread_mutex_lock(&connection->lock);
    bool told = connection->ending;
    connection->ending = true;
    pthread_mutex_unlock(&connection->lock);
    if (told) {
        return;
    }
    ws_tell(connection, WS_CLOSED, code, reason, strlen(reason));
    pthread_mutex_lock(&connection->lock);
    connection->ended = true;
    pthread_cond_broadcast(&connection->changed);
    pthread_mutex_unlock(&connection->lock);
}

// Reads frames until the connection ends.
static void ws_read(WsConnection *connection) {
    WsBytes message = {0};
    int message_kind = -1;
    for (;;) {
        unsigned char head[2];
        if (!ws_take(connection, head, 2)) {
            bool closing;
            pthread_mutex_lock(&connection->lock);
            closing = connection->closing;
            pthread_mutex_unlock(&connection->lock);
            ws_end(connection, closing ? 1000 : 1006,
                   closing ? "" : "the connection was lost");
            break;
        }
        bool final = (head[0] & 0x80) != 0;
        int opcode = head[0] & 0x0F;
        bool masked = (head[1] & 0x80) != 0;
        uint64_t length = head[1] & 0x7F;
        bool ok = true;
        if (length == 126) {
            unsigned char two[2];
            ok = ws_take(connection, two, 2);
            length = ((uint64_t)two[0] << 8) | two[1];
        } else if (length == 127) {
            unsigned char eight[8];
            ok = ws_take(connection, eight, 8);
            length = 0;
            for (int index = 0; index < 8; index++) {
                length = (length << 8) | eight[index];
            }
        }
        unsigned char mask[4] = {0, 0, 0, 0};
        if (ok && masked) {
            ok = ws_take(connection, mask, 4);
        }
        if (!ok) {
            ws_end(connection, 1006, "the connection was lost");
            break;
        }
        // A server's frames are not masked; reserved bits and opcodes are not
        // used; control frames are short and whole.
        const char *broken = NULL;
        if (masked) {
            broken = "the server masked a frame";
        } else if ((head[0] & 0x70) != 0) {
            broken = "the server used a reserved bit";
        } else if (opcode >= 8 && (!final || length > 125)) {
            broken = "the server sent a broken control frame";
        } else if (opcode != 0 && opcode != 1 && opcode != 2 && opcode != 8 && opcode != 9 &&
                   opcode != 10) {
            broken = "the server sent an unknown frame";
        } else if (opcode == 0 && message_kind < 0) {
            broken = "the server continued no message";
        } else if ((opcode == 1 || opcode == 2) && message_kind >= 0) {
            broken = "the server started a message inside another";
        } else if (opcode < 8 && message.length + length > WS_MESSAGE_LIMIT) {
            WsBytes payload = {0};
            ws_close_payload(&payload, 1009, "message too big");
            ws_send_frame(connection, 8, payload.bytes, payload.length);
            free(payload.bytes);
            ws_end(connection, 1009, "the server sent a message over 16 MB");
            break;
        }
        if (broken != NULL) {
            WsBytes payload = {0};
            ws_close_payload(&payload, 1002, "protocol error");
            ws_send_frame(connection, 8, payload.bytes, payload.length);
            free(payload.bytes);
            ws_end(connection, 1002, broken);
            break;
        }
        unsigned char *payload = malloc(length + 1);
        if (payload == NULL) {
            abort();
        }
        if (!ws_take(connection, payload, (size_t)length)) {
            free(payload);
            ws_end(connection, 1006, "the connection was lost");
            break;
        }
        if (opcode == 9) {
            // A ping: answered with its payload.
            ws_send_frame(connection, 10, (const char *)payload, (size_t)length);
            free(payload);
            continue;
        }
        if (opcode == 10) {
            free(payload);
            continue;
        }
        if (opcode == 8) {
            int code = 1005;
            const char *reason = "";
            if (length >= 2) {
                code = (payload[0] << 8) | payload[1];
                payload[length] = '\0';
                reason = (const char *)payload + 2;
            }
            pthread_mutex_lock(&connection->lock);
            bool closing = connection->closing;
            connection->closing = true;
            pthread_mutex_unlock(&connection->lock);
            if (!closing) {
                // The server closed first: the same code goes back.
                WsBytes answer = {0};
                if (length >= 2) {
                    unsigned char two[2] = {payload[0], payload[1]};
                    ws_add(&answer, two, 2);
                }
                ws_send_frame(connection, 8, answer.bytes != NULL ? answer.bytes : "",
                              answer.length);
                free(answer.bytes);
            }
            ws_end(connection, code, reason);
            free(payload);
            break;
        }
        if (opcode != 0) {
            message_kind = opcode == 1 ? WS_TEXT : WS_BINARY;
            message.length = 0;
        }
        ws_add(&message, payload, (size_t)length);
        free(payload);
        if (!final) {
            continue;
        }
        if (message_kind == WS_TEXT &&
            !ws_utf8((const unsigned char *)message.bytes, message.length)) {
            WsBytes close = {0};
            ws_close_payload(&close, 1007, "not UTF-8 text");
            ws_send_frame(connection, 8, close.bytes, close.length);
            free(close.bytes);
            ws_end(connection, 1007, "the server sent a text message that is not UTF-8");
            break;
        }
        ws_tell(connection, message_kind, 0, message.bytes != NULL ? message.bytes : "",
                message.length);
        message_kind = -1;
        message.length = 0;
    }
    free(message.bytes);
}

static void ws_free(WsConnection *connection) {
    if (connection->tls != NULL) {
        destrier_tls_end(connection->tls);
    }
    if (connection->socket >= 0) {
        socket_close(connection->socket);
    }
    for (WsMessage *message = connection->first; message != NULL;) {
        WsMessage *next = message->next;
        free(message->bytes);
        free(message);
        message = next;
    }
    free(connection->waiting.bytes);
    free(connection->url);
    free(connection->headers);
    free(connection->protocol);
    pthread_mutex_destroy(&connection->io);
    pthread_mutex_destroy(&connection->lock);
    pthread_cond_destroy(&connection->changed);
    free(connection);
}

static void *ws_thread(void *argument) {
    WsConnection *connection = argument;
    char *problem = ws_handshake(connection);
    if (problem != NULL) {
        ws_end(connection, 1006, problem);
        free(problem);
    } else {
        // The texts sent meanwhile go first.
        pthread_mutex_lock(&connection->lock);
        connection->open = true;
        WsBytes waiting = connection->waiting;
        memset(&connection->waiting, 0, sizeof connection->waiting);
        bool closing = connection->closing;
        pthread_mutex_unlock(&connection->lock);
        if (closing) {
            // Closed while it opened: it ends at once.
            free(waiting.bytes);
            WsBytes payload = {0};
            ws_close_payload(&payload, 1000, "");
            ws_send_frame(connection, 8, payload.bytes, payload.length);
            free(payload.bytes);
            ws_end(connection, 1000, "");
            goto done;
        }
        ws_tell(connection, WS_OPENED, 0, connection->protocol, strlen(connection->protocol));
        bool sent = true;
        if (waiting.length > 0) {
            pthread_mutex_lock(&connection->io);
            sent = ws_write(connection, waiting.bytes, waiting.length);
            pthread_mutex_unlock(&connection->io);
        }
        free(waiting.bytes);
        if (!sent) {
            ws_end(connection, 1006, "the connection was lost");
        } else {
            ws_read(connection);
        }
    }
done:
    pthread_mutex_lock(&connection->lock);
    connection->thread_done = true;
    bool released = connection->released;
    pthread_cond_broadcast(&connection->changed);
    pthread_mutex_unlock(&connection->lock);
    if (released) {
        ws_free(connection);
    }
    return NULL;
}

// Starts a connection: its number (from 1). The listener hears it open (or
// close at once, when it cannot), its messages, and its end. NULL as the
// listener keeps them for `ws_receive`.
static int64_t ws_open(const char *url, const char *headers, int64_t timeout,
                       WsListener listener, void *data) {
    WsConnection *connection = calloc(1, sizeof(WsConnection));
    if (connection == NULL) {
        abort();
    }
    connection->url = strdup(url);
    connection->headers = strdup(headers);
    connection->timeout = timeout;
    connection->socket = -1;
    pthread_mutex_init(&connection->io, NULL);
    pthread_mutex_init(&connection->lock, NULL);
    pthread_cond_init(&connection->changed, NULL);
    connection->listener = listener != NULL ? listener : ws_keep;
    connection->listener_data = listener != NULL ? data : connection;
    pthread_mutex_lock(&ws_lock);
    ws_connections = realloc(ws_connections, (ws_connection_count + 1) * sizeof(WsConnection *));
    if (ws_connections == NULL) {
        abort();
    }
    ws_connections[ws_connection_count] = connection;
    int64_t number = (int64_t)++ws_connection_count;
    pthread_mutex_unlock(&ws_lock);
    pthread_t thread;
    if (pthread_create(&thread, NULL, ws_thread, connection) != 0) {
        connection->thread_done = true;
        ws_end(connection, 1006, "cannot start a thread for the connection");
    } else {
        pthread_detach(thread);
    }
    return number;
}

// Sends a message (text unless `binary`). Before the connection opened, it
// waits to go out once it has. False, with why in `*error`, when the
// connection ended.
static bool ws_send(int64_t number, bool binary, const char *bytes, size_t length,
                    char **error) {
    WsConnection *connection = ws_find(number);
    if (connection == NULL) {
        *error = ws_format("no such websocket");
        return false;
    }
    pthread_mutex_lock(&connection->lock);
    if (connection->ending || connection->closing) {
        pthread_mutex_unlock(&connection->lock);
        *error = ws_format("the websocket is closed");
        return false;
    }
    if (!connection->open) {
        ws_frame(&connection->waiting, binary ? 2 : 1, bytes, length);
        pthread_mutex_unlock(&connection->lock);
        return true;
    }
    pthread_mutex_unlock(&connection->lock);
    if (!ws_send_frame(connection, binary ? 2 : 1, bytes, length)) {
        *error = ws_format("the connection was lost");
        return false;
    }
    return true;
}

// Closes a connection: sends the close frame, waits a little for the
// server's, then ends it. Forgets it unless `keep` (a plain program's
// connection keeps its queue for `ws_receive`).
static void ws_close(int64_t number, int code, const char *reason, bool forget) {
    WsConnection *connection = ws_find(number);
    if (connection == NULL) {
        return;
    }
    pthread_mutex_lock(&connection->lock);
    bool send_close = connection->open && !connection->closing && !connection->ending;
    if (!connection->open && !connection->ended) {
        // Not open yet: nothing waiting goes out.
        connection->waiting.length = 0;
    }
    connection->closing = true;
    pthread_mutex_unlock(&connection->lock);
    if (send_close) {
        WsBytes payload = {0};
        ws_close_payload(&payload, code, reason);
        ws_send_frame(connection, 8, payload.bytes, payload.length);
        free(payload.bytes);
    }
    // The server answers with its own close frame, and the reading thread
    // ends; after two seconds the connection is cut.
    pthread_mutex_lock(&connection->lock);
    int64_t deadline = ws_now() + 2000;
    while (!connection->thread_done && connection->open) {
        int64_t left = deadline - ws_now();
        if (left <= 0) {
            break;
        }
        struct timespec until;
        clock_gettime(CLOCK_REALTIME, &until);
        until.tv_sec += (time_t)(left / 1000);
        until.tv_nsec += (long)(left % 1000) * 1000000;
        if (until.tv_nsec >= 1000000000) {
            until.tv_sec++;
            until.tv_nsec -= 1000000000;
        }
        pthread_cond_timedwait(&connection->changed, &connection->lock, &until);
    }
    bool done = connection->thread_done;
    pthread_mutex_unlock(&connection->lock);
    if (!done && connection->socket >= 0) {
        // Wakes the reading thread (or the handshake) with the end.
        shutdown(connection->socket, SHUT_RDWR);
    }
    if (forget) {
        pthread_mutex_lock(&ws_lock);
        ws_connections[number - 1] = NULL;
        pthread_mutex_unlock(&ws_lock);
        pthread_mutex_lock(&connection->lock);
        connection->released = true;
        bool free_now = connection->thread_done;
        pthread_mutex_unlock(&connection->lock);
        if (free_now) {
            ws_free(connection);
        }
    }
}

// The next message of a plain program's connection, waiting for it: its
// kind and bytes (allocated), or WS_CLOSED with the code and reason.
static int ws_receive(int64_t number, int *code, char **bytes, size_t *length) {
    WsConnection *connection = ws_find(number);
    if (connection == NULL) {
        *code = 1006;
        *bytes = strdup("no such websocket");
        *length = strlen(*bytes);
        return WS_CLOSED;
    }
    pthread_mutex_lock(&connection->lock);
    while (connection->first == NULL) {
        pthread_cond_wait(&connection->changed, &connection->lock);
    }
    WsMessage *message = connection->first;
    int kind = message->kind;
    if (kind == WS_CLOSED) {
        // The end stays, for every later `receive`.
        *bytes = strndup(message->bytes, message->length);
    } else {
        connection->first = message->next;
        if (connection->first == NULL) {
            connection->last = NULL;
        }
        *bytes = message->bytes;
    }
    *code = message->code;
    *length = message->length;
    if (kind != WS_CLOSED) {
        free(message);
    }
    pthread_mutex_unlock(&connection->lock);
    return kind;
}

// Waits for a plain program's connection to open: NULL, or why it did not
// (allocated).
static char *ws_wait_open(int64_t number, char **protocol) {
    WsConnection *connection = ws_find(number);
    if (connection == NULL) {
        return strdup("no such websocket");
    }
    pthread_mutex_lock(&connection->lock);
    while (!connection->open && !connection->ended) {
        pthread_cond_wait(&connection->changed, &connection->lock);
    }
    char *problem = NULL;
    if (!connection->open) {
        WsMessage *end = connection->first;
        problem = strdup(end != NULL ? end->bytes : "the connection failed");
    } else {
        *protocol = strdup(connection->protocol != NULL ? connection->protocol : "");
    }
    pthread_mutex_unlock(&connection->lock);
    return problem;
}

// ----- The `http` module's `WebSocket` -----------------------------------------------
//
// `destrier_socket_run(operation, arguments)` gives text back:
// - "open": arguments "timeout\nurl\nheader lines"; gives "ok\nnumber\nprotocol",
//   or "error\n\nwhy".
// - "send": "number\nt" and the text, or "number\nb" and base64; gives "ok"
//   or "error\n\nwhy".
// - "receive": "number"; gives "t" and the text, "b" and base64, or "c",
//   the code, a line break and the reason (the end).
// - "close": "number\ncode\nreason"; gives "ok".

String *destrier_socket_run(String *operation, String *arguments) {
    WsBytes out = {0};
    const char *text = arguments->bytes;
    size_t length = (size_t)arguments->length;
    char *end = NULL;
    long long number = strtoll(text, &end, 10);
    const char *rest = end != NULL && *end == '\n' ? end + 1 : text + length;
    size_t rest_length = (size_t)(text + length - rest);
    if (strcmp(operation->bytes, "open") == 0) {
        long long timeout = number;
        const char *line_end = memchr(rest, '\n', rest_length);
        size_t url_length = line_end != NULL ? (size_t)(line_end - rest) : rest_length;
        char *url = strndup(rest, url_length);
        const char *headers = line_end != NULL ? line_end + 1 : "";
        int64_t opened = ws_open(url, headers, timeout, NULL, NULL);
        free(url);
        char *protocol = NULL;
        char *problem = ws_wait_open(opened, &protocol);
        if (problem != NULL) {
            ws_close(opened, 1000, "", true);
            ws_add_c(&out, "error\n\n");
            ws_add_c(&out, problem);
            free(problem);
        } else {
            char head[64];
            snprintf(head, sizeof head, "ok\n%lld\n", (long long)opened);
            ws_add_c(&out, head);
            ws_add_c(&out, protocol);
            free(protocol);
        }
    } else if (strcmp(operation->bytes, "send") == 0) {
        bool binary = rest_length > 0 && rest[0] == 'b';
        const char *payload = rest_length > 0 ? rest + 1 : rest;
        size_t payload_length = rest_length > 0 ? rest_length - 1 : 0;
        char *problem = NULL;
        bool sent;
        if (binary) {
            WsBytes bytes = {0};
            ws_add(&bytes, "", 0);
            ws_unbase64(&bytes, payload, payload_length);
            sent = ws_send(number, true, bytes.bytes, bytes.length, &problem);
            free(bytes.bytes);
        } else {
            sent = ws_send(number, false, payload, payload_length, &problem);
        }
        if (sent) {
            ws_add_c(&out, "ok");
        } else {
            ws_add_c(&out, "error\n\n");
            ws_add_c(&out, problem);
            free(problem);
        }
    } else if (strcmp(operation->bytes, "receive") == 0) {
        // What the program printed shows before it waits, which can be long.
        fflush(stdout);
        int code = 0;
        char *bytes = NULL;
        size_t got = 0;
        int kind = ws_receive(number, &code, &bytes, &got);
        if (kind == WS_TEXT) {
            ws_add_c(&out, "t");
            ws_add(&out, bytes, got);
        } else if (kind == WS_BINARY) {
            ws_add_c(&out, "b");
            ws_base64(&out, (const unsigned char *)bytes, got);
        } else {
            char head[32];
            snprintf(head, sizeof head, "c%d\n", code);
            ws_add_c(&out, head);
            // A reason is UTF-8 text, or not shown.
            if (ws_utf8((const unsigned char *)bytes, got)) {
                ws_add(&out, bytes, got);
            }
        }
        free(bytes);
    } else if (strcmp(operation->bytes, "close") == 0) {
        const char *line_end = memchr(rest, '\n', rest_length);
        int code = atoi(rest);
        char *reason = line_end != NULL ? strndup(line_end + 1, (size_t)(rest + rest_length -
                                                                         line_end - 1))
                                        : strdup("");
        if (code < 1000 || code > 4999) {
            code = 1000;
        }
        ws_close(number, code, reason, false);
        free(reason);
        ws_add_c(&out, "ok");
    } else {
        ws_add_c(&out, "error\n\nunknown websocket operation");
    }
    if (out.bytes == NULL) {
        ws_add(&out, "", 0);
    }
    String *result = destrier_string_new(out.bytes, (int64_t)out.length);
    free(out.bytes);
    return result;
}

// `messages()`: a generator of what "receive" gives, ending with the
// connection (its last item is the end, "c...").
typedef struct WsMessages {
    Generator generator;
    int64_t number;
} WsMessages;

typedef struct WsMessagesIterator {
    Iterator iterator;
    int64_t number;
    bool ended;
} WsMessagesIterator;

static bool ws_messages_next(Iterator *iterator, void *out) {
    WsMessagesIterator *reading = (WsMessagesIterator *)iterator;
    if (reading->ended) {
        return false;
    }
    char arguments[32];
    snprintf(arguments, sizeof arguments, "%lld", (long long)reading->number);
    String *operation = destrier_string_new("receive", 7);
    String *given = destrier_string_new(arguments, (int64_t)strlen(arguments));
    String *answer = destrier_socket_run(operation, given);
    destrier_release(operation);
    destrier_release(given);
    if (answer->length > 0 && answer->bytes[0] == 'c') {
        reading->ended = true;
        destrier_release(answer);
        return false;
    }
    memcpy(out, &answer, sizeof answer);
    return true;
}

static Iterator *ws_messages_start(Generator *generator) {
    WsMessages *messages = (WsMessages *)generator;
    WsMessagesIterator *iterator =
        destrier_allocate(sizeof(WsMessagesIterator), NULL);
    iterator->iterator.next = ws_messages_next;
    iterator->number = messages->number;
    iterator->ended = false;
    return &iterator->iterator;
}

Generator *destrier_socket_messages(String *arguments, const TypeInfo *info) {
    WsMessages *messages = destrier_allocate(sizeof(WsMessages), NULL);
    messages->generator.start = ws_messages_start;
    messages->generator.element = info;
    messages->generator.pure = false;
    messages->number = strtoll(arguments->bytes, NULL, 10);
    return &messages->generator;
}
