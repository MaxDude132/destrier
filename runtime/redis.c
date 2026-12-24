// The runtime's Redis client: RESP over a socket (or the bundled Mbed TLS
// for rediss:// URLs), signing in with AUTH and picking the database with
// SELECT. Compiled into programs that reach Redis (driver.rs adds it); no
// client library is used.
//
// A URL is redis://[user:password@]host[:port][/database][?options], or
// rediss:// for TLS. Options: ssl-ca (a file of root certificates; the
// system's otherwise), ssl-mode=insecure (TLS without checking the
// certificate), timeout (seconds to wait for an answer, 30 by default).
// Connections are pooled per URL: a command takes an idle one, or opens one,
// and gives it back when the answer is read; a broken one is closed.

#ifndef DESTRIER_WINDOWS
#include <netdb.h>
#endif
#include <stdarg.h>
#ifndef DESTRIER_WINDOWS
#include <netinet/in.h>
#endif
#ifndef DESTRIER_WINDOWS
#include <netinet/tcp.h>
#endif
#ifndef DESTRIER_WINDOWS
#include <poll.h>
#endif
#include <pthread.h>

typedef struct DestrierTls DestrierTls;
DestrierTls *destrier_tls_start(int socket, const char *host, int verify, const char *root_file,
                                char **error);
int destrier_tls_send(DestrierTls *tls, const unsigned char *bytes, size_t length);
long destrier_tls_receive(DestrierTls *tls, unsigned char *bytes, size_t length);
long destrier_tls_pending(DestrierTls *tls);
void destrier_tls_end(DestrierTls *tls);

// ----- Growing bytes -------------------------------------------------------------------

typedef struct RdBytes {
    char *bytes;
    size_t length;
    size_t capacity;
} RdBytes;

static void rd_add(RdBytes *out, const char *bytes, size_t length) {
    if (out->length + length + 1 > out->capacity) {
        size_t capacity = out->capacity == 0 ? 256 : out->capacity;
        while (capacity < out->length + length + 1) {
            capacity *= 2;
        }
        out->bytes = realloc(out->bytes, capacity);
        if (out->bytes == NULL) {
            out_of_memory();
        }
        out->capacity = capacity;
    }
    memcpy(out->bytes + out->length, bytes, length);
    out->length += length;
    out->bytes[out->length] = '\0';
}

static char *rd_format(const char *format, ...) {
    va_list arguments;
    va_start(arguments, format);
    va_list again;
    va_copy(again, arguments);
    int length = vsnprintf(NULL, 0, format, arguments);
    va_end(arguments);
    char *text = malloc((size_t)length + 1);
    if (text == NULL) {
        out_of_memory();
    }
    vsnprintf(text, (size_t)length + 1, format, again);
    va_end(again);
    return text;
}

static char *rd_copy(const char *bytes, size_t length) {
    char *copy = malloc(length + 1);
    if (copy == NULL) {
        out_of_memory();
    }
    memcpy(copy, bytes, length);
    copy[length] = '\0';
    return copy;
}

// ----- Addresses -----------------------------------------------------------------------

typedef struct RdAddress {
    char *host;
    char *port;
    char *user;
    char *password;
    long database;
    bool tls;
    bool verify;
    char *ca;
    int timeout_ms;
} RdAddress;

static void rd_address_free(RdAddress *address) {
    free(address->host);
    free(address->port);
    free(address->user);
    free(address->password);
    free(address->ca);
    memset(address, 0, sizeof *address);
}

static int rd_hex(char c) {
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    if (c >= 'A' && c <= 'F') {
        return c - 'A' + 10;
    }
    return -1;
}

// Percent-decodes `length` bytes of a URL part.
static char *rd_decode(const char *bytes, size_t length) {
    char *out = malloc(length + 1);
    if (out == NULL) {
        out_of_memory();
    }
    size_t at = 0;
    for (size_t i = 0; i < length; i++) {
        if (bytes[i] == '%' && i + 2 < length && rd_hex(bytes[i + 1]) >= 0 && rd_hex(bytes[i + 2]) >= 0) {
            out[at++] = (char)(rd_hex(bytes[i + 1]) * 16 + rd_hex(bytes[i + 2]));
            i += 2;
        } else {
            out[at++] = bytes[i];
        }
    }
    out[at] = '\0';
    return out;
}

// Reads a URL into `address`; returns why it cannot, or NULL.
static char *rd_address_parse(const char *url, RdAddress *address) {
    memset(address, 0, sizeof *address);
    address->verify = true;
    address->timeout_ms = 30000;
    const char *rest;
    if (strncmp(url, "redis://", 8) == 0) {
        rest = url + 8;
    } else if (strncmp(url, "rediss://", 9) == 0) {
        rest = url + 9;
        address->tls = true;
    } else {
        return rd_format("%s is not a Redis URL: it starts with redis:// or rediss://", url);
    }
    const char *end = rest + strcspn(rest, "/?");
    const char *at_sign = NULL;
    for (const char *each = rest; each < end; each++) {
        if (*each == '@') {
            at_sign = each;
        }
    }
    const char *host_start = rest;
    if (at_sign != NULL) {
        const char *colon = memchr(rest, ':', (size_t)(at_sign - rest));
        if (colon != NULL) {
            if (colon > rest) {
                address->user = rd_decode(rest, (size_t)(colon - rest));
            }
            address->password = rd_decode(colon + 1, (size_t)(at_sign - colon - 1));
        } else if (at_sign > rest) {
            // redis://secret@host: a password alone, as redis-cli reads it.
            address->password = rd_decode(rest, (size_t)(at_sign - rest));
        }
        host_start = at_sign + 1;
    }
    const char *port_colon = NULL;
    if (*host_start == '[') {
        const char *close = memchr(host_start, ']', (size_t)(end - host_start));
        if (close == NULL) {
            return rd_format("%s: the host's ] is missing", url);
        }
        address->host = rd_copy(host_start + 1, (size_t)(close - host_start - 1));
        if (close + 1 < end && close[1] == ':') {
            port_colon = close + 1;
        }
    } else {
        port_colon = memchr(host_start, ':', (size_t)(end - host_start));
        const char *host_end = port_colon != NULL ? port_colon : end;
        address->host = rd_copy(host_start, (size_t)(host_end - host_start));
    }
    if (address->host[0] == '\0') {
        free(address->host);
        address->host = rd_copy("localhost", 9);
    }
    if (port_colon != NULL && port_colon + 1 < end) {
        address->port = rd_copy(port_colon + 1, (size_t)(end - port_colon - 1));
    } else {
        address->port = rd_copy("6379", 4);
    }
    const char *after = end;
    if (*after == '/') {
        after++;
        size_t digits = strcspn(after, "?");
        if (digits > 0) {
            char *number = rd_copy(after, digits);
            char *stop = NULL;
            address->database = strtol(number, &stop, 10);
            bool bad = *stop != '\0' || address->database < 0;
            free(number);
            if (bad) {
                return rd_format("%s: the database after / is a number (0 by default)", url);
            }
        }
        after += digits;
    }
    if (*after == '?') {
        after++;
        while (*after != '\0') {
            size_t length = strcspn(after, "&");
            const char *equals = memchr(after, '=', length);
            size_t key_length = equals != NULL ? (size_t)(equals - after) : length;
            char *value = equals != NULL ? rd_decode(equals + 1, length - key_length - 1)
                                         : rd_copy("", 0);
            if (key_length == 6 && strncmp(after, "ssl-ca", 6) == 0) {
                free(address->ca);
                address->ca = value;
                value = NULL;
            } else if (key_length == 8 && strncmp(after, "ssl-mode", 8) == 0) {
                if (strcmp(value, "insecure") == 0) {
                    address->verify = false;
                } else if (strcmp(value, "verify") != 0) {
                    char *failure =
                        rd_format("%s: ssl-mode is verify (the default) or insecure", url);
                    free(value);
                    return failure;
                }
            } else if (key_length == 7 && strncmp(after, "timeout", 7) == 0) {
                char *stop = NULL;
                double seconds = strtod(value, &stop);
                if (*stop != '\0' || seconds <= 0) {
                    char *failure = rd_format("%s: timeout is a number of seconds", url);
                    free(value);
                    return failure;
                }
                address->timeout_ms = (int)(seconds * 1000);
            } else {
                char *failure = rd_format("%s: unknown option %.*s (ssl-ca, ssl-mode or timeout)",
                                          url, (int)key_length, after);
                free(value);
                return failure;
            }
            free(value);
            after += length;
            if (*after == '&') {
                after++;
            }
        }
    }
    return NULL;
}

// ----- Replies -------------------------------------------------------------------------

// A reply: '+' simple text, '-' an error, ':' a number, '$' bulk text,
// '*' a list (also RESP3 maps and sets, flattened), '_' nothing (nil).
typedef struct RdReply {
    char kind;
    long long number;
    char *text;
    size_t length;
    size_t count;
    struct RdReply **items;
    // One allocation holds the reply, its items and their bytes (an array
    // of bulk strings read whole from the buffer: rd_read_packed).
    bool packed;
} RdReply;

static void rd_reply_free(RdReply *reply) {
    if (reply == NULL) {
        return;
    }
    if (reply->packed) {
        free(reply);
        return;
    }
    for (size_t i = 0; i < reply->count; i++) {
        rd_reply_free(reply->items[i]);
    }
    free(reply->items);
    free(reply->text);
    free(reply);
}

// ----- Connections ---------------------------------------------------------------------

typedef struct Redis {
    int socket;
    DestrierTls *tls;
    int timeout_ms;
    // The wait `recv` was last told to give up after, in milliseconds: 0
    // for none told yet.
    int told_ms;
    unsigned char *received;
    size_t start;
    size_t end;
    size_t capacity;
    RdBytes out;
    struct Redis *next;
} Redis;

static void rd_close(Redis *redis) {
    if (redis == NULL) {
        return;
    }
    if (redis->tls != NULL) {
        destrier_tls_end(redis->tls);
    }
    if (redis->socket >= 0) {
        socket_close(redis->socket);
    }
    free(redis->received);
    free(redis->out.bytes);
    free(redis);
}

static bool rd_send_all(Redis *redis, const char *bytes, size_t length) {
    if (redis->tls != NULL) {
        return destrier_tls_send(redis->tls, (const unsigned char *)bytes, length) == 0;
    }
    while (length > 0) {
        ssize_t sent = send(redis->socket, bytes, length, MSG_NOSIGNAL);
        if (sent < 0) {
            if (errno == EINTR) {
                continue;
            }
            return false;
        }
        bytes += sent;
        length -= (size_t)sent;
    }
    return true;
}

// Reads more bytes; false when the connection broke or the wait ran out.
static bool rd_more(Redis *redis) {
    if (redis->start > 0 && redis->start == redis->end) {
        redis->start = redis->end = 0;
    }
    if (redis->capacity - redis->end < 4096) {
        if (redis->start > 0) {
            memmove(redis->received, redis->received + redis->start, redis->end - redis->start);
            redis->end -= redis->start;
            redis->start = 0;
        }
        if (redis->capacity - redis->end < 4096) {
            redis->capacity = redis->capacity * 2 + 16384;
            redis->received = realloc(redis->received, redis->capacity);
            if (redis->received == NULL) {
                out_of_memory();
            }
        }
    }
    bool buffered = redis->tls != NULL && destrier_tls_pending(redis->tls) > 0;
    // The socket itself gives up after the wait, so that reading a reply is
    // one call to the system rather than `poll` and then `recv`.
    bool told = false;
#ifndef _WIN32
    if (redis->tls == NULL && redis->timeout_ms != 0) {
        told = redis->told_ms == redis->timeout_ms;
        if (!told) {
            int wait = redis->timeout_ms < 0 ? 0 : redis->timeout_ms;
            struct timeval limit = {.tv_sec = wait / 1000, .tv_usec = wait % 1000 * 1000};
            told = setsockopt(redis->socket, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit) == 0;
            redis->told_ms = told ? redis->timeout_ms : 0;
        }
    }
#endif
    if (!buffered && !told) {
        struct pollfd wait = {.fd = redis->socket, .events = POLLIN};
        int ready;
        do {
            ready = poll(&wait, 1, redis->timeout_ms);
        } while (ready < 0 && errno == EINTR);
        if (ready <= 0) {
            return false;
        }
    }
    long got;
    if (redis->tls != NULL) {
        got = destrier_tls_receive(redis->tls, redis->received + redis->end,
                                   redis->capacity - redis->end);
    } else {
        do {
            got = recv(redis->socket, redis->received + redis->end, redis->capacity - redis->end,
                       0);
        } while (got < 0 && errno == EINTR);
    }
    if (got <= 0) {
        return false;
    }
    redis->end += (size_t)got;
    return true;
}

// The next line (without its \r\n), its length in `length`; NULL when the
// connection broke.
static const char *rd_line(Redis *redis, size_t *length) {
    size_t looked = redis->start;
    for (;;) {
        for (size_t i = looked; i + 1 < redis->end; i++) {
            if (redis->received[i] == '\r' && redis->received[i + 1] == '\n') {
                const char *line = (const char *)redis->received + redis->start;
                *length = i - redis->start;
                redis->start = i + 2;
                return line;
            }
        }
        size_t offset = redis->end > redis->start ? redis->end - redis->start : 0;
        if (!rd_more(redis)) {
            return NULL;
        }
        looked = redis->start + (offset > 0 ? offset - 1 : 0);
    }
}

static long long rd_number(const char *line, size_t length) {
    char buffer[32];
    size_t take = length < sizeof buffer - 1 ? length : sizeof buffer - 1;
    memcpy(buffer, line, take);
    buffer[take] = '\0';
    return strtoll(buffer, NULL, 10);
}

static RdReply *rd_new_reply(char kind) {
    RdReply *reply = calloc(1, sizeof *reply);
    if (reply == NULL) {
        out_of_memory();
    }
    reply->kind = kind;
    return reply;
}

// An array of `count` bulk strings whose bytes are all in the buffer
// already (a row's fields and values, a set's members), read into one
// allocation: NULL, with nothing read, when it is not one.
static RdReply *rd_read_packed(Redis *redis, size_t count) {
    if (count == 0 || count > 4096) {
        return NULL;
    }
    const char *bytes = (const char *)redis->received;
    size_t at = redis->start;
    size_t end = redis->end;
    size_t text = 0;
    // First pass: every item is `$<size>\r\n<bytes>\r\n` and in the buffer.
    for (size_t i = 0; i < count; i++) {
        if (at >= end || bytes[at] != '$') {
            return NULL;
        }
        size_t size = 0;
        size_t digits = 0;
        at++;
        while (at < end && bytes[at] >= '0' && bytes[at] <= '9' && digits < 18) {
            size = size * 10 + (size_t)(bytes[at] - '0');
            at++;
            digits++;
        }
        if (digits == 0 || at + 1 >= end || bytes[at] != '\r' || bytes[at + 1] != '\n') {
            return NULL;
        }
        at += 2;
        if (end - at < size + 2) {
            return NULL;
        }
        at += size + 2;
        text += size + 1;
    }
    size_t header = sizeof(RdReply) + count * (sizeof(RdReply *) + sizeof(RdReply));
    char *block = malloc(header + text);
    if (block == NULL) {
        out_of_memory();
    }
    RdReply *reply = (RdReply *)block;
    RdReply **items = (RdReply **)(block + sizeof(RdReply));
    RdReply *children = (RdReply *)(block + sizeof(RdReply) + count * sizeof(RdReply *));
    char *texts = block + header;
    *reply = (RdReply){.kind = '*', .count = count, .items = items, .packed = true};
    at = redis->start;
    for (size_t i = 0; i < count; i++) {
        size_t size = 0;
        at++;
        while (bytes[at] != '\r') {
            size = size * 10 + (size_t)(bytes[at] - '0');
            at++;
        }
        at += 2;
        memcpy(texts, bytes + at, size);
        texts[size] = '\0';
        children[i] = (RdReply){.kind = '$', .text = texts, .length = size};
        items[i] = &children[i];
        texts += size + 1;
        at += size + 2;
    }
    redis->start = at;
    return reply;
}

// Reads one reply; NULL when the connection broke.
static RdReply *rd_read(Redis *redis) {
    size_t length;
    const char *line = rd_line(redis, &length);
    if (line == NULL || length == 0) {
        return NULL;
    }
    char kind = line[0];
    const char *body = line + 1;
    size_t body_length = length - 1;
    switch (kind) {
    case '+':
    case '-':
    case '(':  // RESP3 big number: kept as text
    case ',': {  // RESP3 double: kept as text
        RdReply *reply = rd_new_reply(kind == '-' ? '-' : '+');
        reply->text = rd_copy(body, body_length);
        reply->length = body_length;
        return reply;
    }
    case ':': {
        RdReply *reply = rd_new_reply(':');
        reply->number = rd_number(body, body_length);
        return reply;
    }
    case '#': {
        RdReply *reply = rd_new_reply(':');
        reply->number = body_length > 0 && body[0] == 't';
        return reply;
    }
    case '_':
        return rd_new_reply('_');
    case '$':
    case '!':
    case '=': {
        long long size = rd_number(body, body_length);
        if (size < 0) {
            return rd_new_reply('_');
        }
        while (redis->end - redis->start < (size_t)size + 2) {
            if (!rd_more(redis)) {
                return NULL;
            }
        }
        RdReply *reply = rd_new_reply(kind == '!' ? '-' : '$');
        reply->text = rd_copy((const char *)redis->received + redis->start, (size_t)size);
        reply->length = (size_t)size;
        redis->start += (size_t)size + 2;
        return reply;
    }
    case '*':
    case '~':
    case '>':
    case '%':
    case '|': {
        long long count = rd_number(body, body_length);
        if (count < 0) {
            return rd_new_reply('_');
        }
        if (kind == '%' || kind == '|') {
            count *= 2;
        }
        if (kind != '|') {
            RdReply *packed = rd_read_packed(redis, (size_t)count);
            if (packed != NULL) {
                return packed;
            }
        }
        RdReply *reply = rd_new_reply('*');
        reply->items = calloc(count > 0 ? (size_t)count : 1, sizeof *reply->items);
        if (reply->items == NULL) {
            out_of_memory();
        }
        for (long long i = 0; i < count; i++) {
            RdReply *item = rd_read(redis);
            if (item == NULL) {
                rd_reply_free(reply);
                return NULL;
            }
            reply->items[reply->count++] = item;
        }
        if (kind == '|') {
            // Attributes come before the reply they describe: skip them.
            rd_reply_free(reply);
            return rd_read(redis);
        }
        return reply;
    }
    default:
        return NULL;
    }
}

// Adds `<kind><size>\r\n`.
static void rd_add_size(RdBytes *out, char kind, size_t size) {
    char header[32];
    char *at = header + sizeof header;
    *--at = '\n';
    *--at = '\r';
    do {
        *--at = (char)('0' + size % 10);
        size /= 10;
    } while (size > 0);
    *--at = kind;
    rd_add(out, at, (size_t)(header + sizeof header - at));
}

// Adds one command (its words and their lengths) to the bytes to send.
static void rd_queue(Redis *redis, size_t count, const char *const *words, const size_t *lengths) {
    rd_add_size(&redis->out, '*', count);
    for (size_t i = 0; i < count; i++) {
        size_t size = lengths != NULL ? lengths[i] : strlen(words[i]);
        rd_add_size(&redis->out, '$', size);
        rd_add(&redis->out, words[i], size);
        rd_add(&redis->out, "\r\n", 2);
    }
}

static bool rd_flush(Redis *redis) {
    bool sent = rd_send_all(redis, redis->out.bytes, redis->out.length);
    redis->out.length = 0;
    return sent;
}

// Sends one command and reads its reply; NULL when the connection broke.
static RdReply *rd_call(Redis *redis, size_t count, const char *const *words,
                        const size_t *lengths) {
    rd_queue(redis, count, words, lengths);
    if (!rd_flush(redis)) {
        return NULL;
    }
    return rd_read(redis);
}

static int rd_socket(RdAddress *address, char **failure) {
    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    struct addrinfo *found = NULL;
    int result = getaddrinfo(address->host, address->port, &hints, &found);
    if (result != 0) {
        *failure = rd_format("cannot find the Redis host %s: %s", address->host,
                             gai_strerror(result));
        return -1;
    }
    int fd = -1;
    int last_error = 0;
    for (struct addrinfo *each = found; each != NULL; each = each->ai_next) {
        fd = socket(each->ai_family, each->ai_socktype, each->ai_protocol);
        if (fd < 0) {
            last_error = errno;
            continue;
        }
        if (connect(fd, each->ai_addr, each->ai_addrlen) == 0) {
            break;
        }
        last_error = errno;
        socket_close(fd);
        fd = -1;
    }
    freeaddrinfo(found);
    if (fd < 0) {
        *failure = rd_format("cannot connect to Redis at %s:%s: %s", address->host,
                             address->port, strerror(last_error));
        return -1;
    }
    int on = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
    return fd;
}

// Opens a connection: TLS when asked, AUTH, SELECT. NULL and `failure` set
// when it cannot.
static Redis *rd_open(RdAddress *address, char **failure) {
    int fd = rd_socket(address, failure);
    if (fd < 0) {
        return NULL;
    }
    Redis *redis = calloc(1, sizeof *redis);
    if (redis == NULL) {
        out_of_memory();
    }
    redis->socket = fd;
    redis->timeout_ms = address->timeout_ms;
    if (address->tls) {
        char *problem = NULL;
        redis->tls = destrier_tls_start(fd, address->host, address->verify ? 2 : 0, address->ca,
                                        &problem);
        if (redis->tls == NULL) {
            *failure = rd_format("cannot start TLS with Redis at %s: %s", address->host,
                                 problem != NULL ? problem : "unknown reason");
            free(problem);
            rd_close(redis);
            return NULL;
        }
    }
    if (address->password != NULL) {
        const char *words[3] = {"AUTH", address->user, address->password};
        RdReply *reply = address->user != NULL
                             ? rd_call(redis, 3, words, NULL)
                             : rd_call(redis, 2, (const char *const[]){"AUTH", address->password},
                                       NULL);
        if (reply == NULL || reply->kind == '-') {
            *failure = reply == NULL
                           ? rd_format("the connection to Redis broke while signing in")
                           : rd_format("Redis refused the sign-in: %s", reply->text);
            rd_reply_free(reply);
            rd_close(redis);
            return NULL;
        }
        rd_reply_free(reply);
    }
    if (address->database != 0) {
        char number[24];
        snprintf(number, sizeof number, "%ld", address->database);
        RdReply *reply = rd_call(redis, 2, (const char *const[]){"SELECT", number}, NULL);
        if (reply == NULL || reply->kind == '-') {
            *failure = reply == NULL
                           ? rd_format("the connection to Redis broke while picking the database")
                           : rd_format("Redis refused the database %s: %s", number, reply->text);
            rd_reply_free(reply);
            rd_close(redis);
            return NULL;
        }
        rd_reply_free(reply);
    }
    return redis;
}

// ----- Pools ---------------------------------------------------------------------------

typedef struct RdPool {
    char *url;
    RdAddress address;
    char *invalid;  // why the URL cannot be used, or NULL
    Redis *idle;
    size_t idle_count;
    struct RdPool *next;
} RdPool;

static pthread_mutex_t rd_pools_lock = PTHREAD_MUTEX_INITIALIZER;
static RdPool *rd_pools = NULL;

enum { RD_IDLE_KEEP = 16 };

static RdPool *rd_pool(const char *url) {
    pthread_mutex_lock(&rd_pools_lock);
    for (RdPool *pool = rd_pools; pool != NULL; pool = pool->next) {
        if (strcmp(pool->url, url) == 0) {
            pthread_mutex_unlock(&rd_pools_lock);
            return pool;
        }
    }
    RdPool *pool = calloc(1, sizeof *pool);
    if (pool == NULL) {
        out_of_memory();
    }
    pool->url = rd_copy(url, strlen(url));
    pool->invalid = rd_address_parse(url, &pool->address);
    pool->next = rd_pools;
    rd_pools = pool;
    pthread_mutex_unlock(&rd_pools_lock);
    return pool;
}

// Takes a connection for `url`; NULL and `failure` set when it cannot.
static Redis *rd_take(const char *url, char **failure) {
    RdPool *pool = rd_pool(url);
    if (pool->invalid != NULL) {
        *failure = rd_copy(pool->invalid, strlen(pool->invalid));
        return NULL;
    }
    pthread_mutex_lock(&rd_pools_lock);
    Redis *redis = pool->idle;
    if (redis != NULL) {
        pool->idle = redis->next;
        pool->idle_count--;
        redis->next = NULL;
    }
    pthread_mutex_unlock(&rd_pools_lock);
    if (redis != NULL) {
        return redis;
    }
    return rd_open(&pool->address, failure);
}

// Gives a connection back to its pool, or closes it when `broken`.
static void rd_give_back(const char *url, Redis *redis, bool broken) {
    if (redis == NULL) {
        return;
    }
    if (broken || redis->start != redis->end) {
        rd_close(redis);
        return;
    }
    RdPool *pool = rd_pool(url);
    pthread_mutex_lock(&rd_pools_lock);
    if (pool->idle_count < RD_IDLE_KEEP) {
        redis->next = pool->idle;
        pool->idle = redis;
        pool->idle_count++;
        redis = NULL;
    }
    pthread_mutex_unlock(&rd_pools_lock);
    rd_close(redis);
}

// ----- Clusters ------------------------------------------------------------------------
//
// A Redis Cluster splits its keys into 16384 slots, each kept by one node,
// and answers a command for a key it does not keep with "MOVED <slot>
// <host>:<port>". The client starts from the URL it was given; the first
// MOVED marks that URL as a cluster's, and from then on each slot learned
// sends its keys straight to their node. A node's URL is the given URL with
// its host and port changed, so the sign-in and options carry over. "ASK"
// (a slot being moved) is followed once, after ASKING, without learning.

typedef struct RdCluster {
    char *url;
    // The node URL of each slot learned, NULL when not known yet; the
    // texts belong to `nodes`.
    const char *slots[16384];
    char **nodes;
    size_t node_count;
    struct RdCluster *next;
} RdCluster;

static pthread_mutex_t rd_clusters_lock = PTHREAD_MUTEX_INITIALIZER;
static RdCluster *rd_clusters = NULL;

static unsigned rd_crc16(const char *bytes, size_t length) {
    unsigned crc = 0;
    for (size_t i = 0; i < length; i++) {
        crc ^= (unsigned)(unsigned char)bytes[i] << 8;
        for (int bit = 0; bit < 8; bit++) {
            crc = (crc & 0x8000) ? ((crc << 1) ^ 0x1021) : (crc << 1);
            crc &= 0xFFFF;
        }
    }
    return crc;
}

// The slot of a key: of the text between its first { and the next } when
// that is not empty (a hash tag: keys sharing it share a slot).
static unsigned rd_slot(const char *key, size_t length) {
    const char *open = memchr(key, '{', length);
    if (open != NULL) {
        size_t after = (size_t)(open - key) + 1;
        const char *close = memchr(open + 1, '}', length - after);
        if (close != NULL && close > open + 1) {
            return rd_crc16(open + 1, (size_t)(close - open - 1)) % 16384;
        }
    }
    return rd_crc16(key, length) % 16384;
}

// `url` with its host and port replaced by `node` ("host:port").
static char *rd_node_url(const char *url, const char *node, size_t node_length) {
    const char *rest = strstr(url, "://");
    rest = rest != NULL ? rest + 3 : url;
    const char *end = rest + strcspn(rest, "/?");
    const char *host = rest;
    for (const char *each = rest; each < end; each++) {
        if (*each == '@') {
            host = each + 1;
        }
    }
    RdBytes out = {0};
    rd_add(&out, url, (size_t)(host - url));
    rd_add(&out, node, node_length);
    rd_add(&out, end, strlen(end));
    rd_add(&out, "", 1);
    return out.bytes;
}

// The cluster `url` is the given URL of, or one of the nodes of.
static RdCluster *rd_cluster_of(const char *url, bool make) {
    for (RdCluster *cluster = rd_clusters; cluster != NULL; cluster = cluster->next) {
        if (strcmp(cluster->url, url) == 0) {
            return cluster;
        }
        for (size_t i = 0; i < cluster->node_count; i++) {
            if (strcmp(cluster->nodes[i], url) == 0) {
                return cluster;
            }
        }
    }
    if (!make) {
        return NULL;
    }
    RdCluster *cluster = calloc(1, sizeof *cluster);
    if (cluster == NULL) {
        out_of_memory();
    }
    cluster->url = rd_copy(url, strlen(url));
    cluster->next = rd_clusters;
    rd_clusters = cluster;
    return cluster;
}

// The URL to send a command on `key` to: its slot's node, once learned.
// A copy, to free.
static char *rd_route(const char *url, const char *key, size_t length) {
    pthread_mutex_lock(&rd_clusters_lock);
    RdCluster *cluster = rd_cluster_of(url, false);
    const char *node = cluster != NULL ? cluster->slots[rd_slot(key, length)] : NULL;
    char *routed = rd_copy(node != NULL ? node : url, strlen(node != NULL ? node : url));
    pthread_mutex_unlock(&rd_clusters_lock);
    return routed;
}

// Reads a "MOVED <slot> <host>:<port>" or "ASK ..." error: the node's URL
// (a copy, to free), the slot learned when it moved; NULL for any other
// reply.
static char *rd_redirect(const char *url, RdReply *reply, bool *ask) {
    if (reply == NULL || reply->kind != '-') {
        return NULL;
    }
    const char *text = reply->text;
    size_t skip;
    if (strncmp(text, "MOVED ", 6) == 0) {
        *ask = false;
        skip = 6;
    } else if (strncmp(text, "ASK ", 4) == 0) {
        *ask = true;
        skip = 4;
    } else {
        return NULL;
    }
    char *stop = NULL;
    long slot = strtol(text + skip, &stop, 10);
    if (stop == text + skip || *stop != ' ' || slot < 0 || slot >= 16384) {
        return NULL;
    }
    const char *node = stop + 1;
    size_t node_length = strcspn(node, " \r\n");
    if (node_length == 0) {
        return NULL;
    }
    // "host:port" may come as ":port" (the node does not know its address):
    // the host of the URL then.
    char *found;
    if (node[0] == ':') {
        RdAddress address;
        char *invalid = rd_address_parse(url, &address);
        char *full = rd_format("%s%.*s", invalid == NULL ? address.host : "localhost",
                               (int)node_length, node);
        free(invalid);
        rd_address_free(&address);
        found = rd_node_url(url, full, strlen(full));
        free(full);
    } else {
        found = rd_node_url(url, node, node_length);
    }
    if (!*ask) {
        pthread_mutex_lock(&rd_clusters_lock);
        RdCluster *cluster = rd_cluster_of(url, true);
        const char *kept = NULL;
        for (size_t i = 0; i < cluster->node_count; i++) {
            if (strcmp(cluster->nodes[i], found) == 0) {
                kept = cluster->nodes[i];
            }
        }
        if (kept == NULL) {
            cluster->nodes = realloc(cluster->nodes, (cluster->node_count + 1) * sizeof(char *));
            if (cluster->nodes == NULL) {
                out_of_memory();
            }
            kept = cluster->nodes[cluster->node_count++] = rd_copy(found, strlen(found));
        }
        cluster->slots[slot] = kept;
        pthread_mutex_unlock(&rd_clusters_lock);
    }
    return found;
}

// A clearer text for a cluster's refusal of keys in different slots.
static const char *rd_cross_slot =
    "the keys of one atomic block are kept by different nodes of the Redis Cluster: give "
    "them a shared {tag} in their names (Cart:{5}, Seen:{5}) so they share a slot";

// ----- Answers for Destrier ------------------------------------------------------------
//
// A command's answer is a list of texts: "ok" and the reply, "held" (a write
// inside an atomic group, sent when it commits), "conflict" (a change whose
// key another client changed first), or "error" and why. The reply is
// written as tokens: "_" nothing, "$text", ":number", "-error", and "*n"
// before the n tokens of a list's items.

static void rd_tokens(Pieces *pieces, const TypeInfo *info, RdReply *reply) {
    switch (reply->kind) {
    case '_':
        pieces_add(pieces, info, "_", 1);
        return;
    case ':': {
        char number[32];
        int length = snprintf(number, sizeof number, ":%lld", reply->number);
        pieces_add(pieces, info, number, length);
        return;
    }
    case '*': {
        char count[32];
        int length = snprintf(count, sizeof count, "*%zu", reply->count);
        pieces_add(pieces, info, count, length);
        for (size_t i = 0; i < reply->count; i++) {
            rd_tokens(pieces, info, reply->items[i]);
        }
        return;
    }
    default: {
        RdBytes bytes = {0};
        rd_add(&bytes, reply->kind == '-' ? "-" : "$", 1);
        rd_add(&bytes, reply->text, reply->length);
        pieces_add(pieces, info, bytes.bytes, (int64_t)bytes.length);
        free(bytes.bytes);
        return;
    }
    }
}

static List *rd_answer(const TypeInfo *info, const char *status, RdReply *reply) {
    Pieces pieces = {0};
    pieces_add(&pieces, info, status, (int64_t)strlen(status));
    if (reply != NULL) {
        if (reply->kind == '-' && strcmp(status, "ok") == 0) {
            List *list = pieces_finish(&pieces, info);
            destrier_release(list);
            pieces = (Pieces){0};
            pieces_add(&pieces, info, "error", 5);
            pieces_add(&pieces, info, reply->text, (int64_t)reply->length);
        } else {
            rd_tokens(&pieces, info, reply);
        }
    }
    return pieces_finish(&pieces, info);
}

static List *rd_failure(const TypeInfo *info, const char *why) {
    Pieces pieces = {0};
    pieces_add(&pieces, info, "error", 5);
    pieces_add(&pieces, info, why, (int64_t)strlen(why));
    return pieces_finish(&pieces, info);
}

// A command's words, from a List<String>.
typedef struct RdWords {
    size_t count;
    const char **words;
    size_t *lengths;
} RdWords;

static RdWords rd_words(List *list) {
    RdWords words = {0};
    words.count = (size_t)list->length;
    words.words = malloc((words.count + 1) * sizeof(char *));
    words.lengths = malloc((words.count + 1) * sizeof(size_t));
    if (words.words == NULL || words.lengths == NULL) {
        out_of_memory();
    }
    String **items = (String **)list->data;
    for (size_t i = 0; i < words.count; i++) {
        words.words[i] = items[i]->bytes;
        words.lengths[i] = (size_t)items[i]->length;
    }
    return words;
}

static void rd_words_free(RdWords *words) {
    free(words->words);
    free(words->lengths);
}

// ----- Atomic groups -------------------------------------------------------------------
//
// Inside an atomic group, a write is held: its command is kept with the
// group, handed to the outer group when an inner one succeeds, and sent when
// the outermost one commits, in a MULTI ... EXEC per server. A read goes over
// the group's own connection to that server, after a WATCH of its key, so
// that the EXEC fails when another client changed a key the group read: the
// group then runs again. Reads do not see the group's own held writes.

typedef struct RdHeld {
    char *url;
    RdBytes command;
    struct RdHeld *next;
} RdHeld;

typedef struct RdGroupWrites {
    Group *group;
    RdHeld *first;
    RdHeld **end;
    struct RdGroupWrites *next;
} RdGroupWrites;

// The outermost group's connections, one per server.
typedef struct RdWatching {
    char *url;
    Redis *redis;
    bool broken;
    struct RdWatching *next;
} RdWatching;

static _Thread_local RdGroupWrites *rd_group_writes = NULL;
static _Thread_local RdWatching *rd_watching = NULL;
// Set once the outermost group's writes went out: they cannot be taken back.
static _Thread_local bool rd_applied = false;

static RdGroupWrites *rd_writes_of(Group *group, bool make) {
    for (RdGroupWrites *writes = rd_group_writes; writes != NULL; writes = writes->next) {
        if (writes->group == group) {
            return writes;
        }
    }
    if (!make) {
        return NULL;
    }
    RdGroupWrites *writes = calloc(1, sizeof *writes);
    if (writes == NULL) {
        out_of_memory();
    }
    writes->group = group;
    writes->end = &writes->first;
    writes->next = rd_group_writes;
    rd_group_writes = writes;
    return writes;
}

static void rd_writes_unlink(RdGroupWrites *gone) {
    for (RdGroupWrites **at = &rd_group_writes; *at != NULL; at = &(*at)->next) {
        if (*at == gone) {
            *at = gone->next;
            free(gone);
            return;
        }
    }
}

static void rd_held_free(RdHeld *held) {
    while (held != NULL) {
        RdHeld *next = held->next;
        free(held->url);
        free(held->command.bytes);
        free(held);
        held = next;
    }
}

static void rd_hold(Group *group, const char *url, RdWords *words) {
    RdGroupWrites *writes = rd_writes_of(group, true);
    RdHeld *held = calloc(1, sizeof *held);
    if (held == NULL) {
        out_of_memory();
    }
    held->url = rd_copy(url, strlen(url));
    Redis scratch = {0};
    rd_queue(&scratch, words->count, words->words, words->lengths);
    held->command = scratch.out;
    *writes->end = held;
    writes->end = &held->next;
}

// The outermost group's connection to `url`; NULL and `failure` set when it
// cannot connect.
static RdWatching *rd_watching_for(const char *url, char **failure) {
    for (RdWatching *watching = rd_watching; watching != NULL; watching = watching->next) {
        if (strcmp(watching->url, url) == 0) {
            return watching;
        }
    }
    Redis *redis = rd_take(url, failure);
    if (redis == NULL) {
        return NULL;
    }
    RdWatching *watching = calloc(1, sizeof *watching);
    if (watching == NULL) {
        out_of_memory();
    }
    watching->url = rd_copy(url, strlen(url));
    watching->redis = redis;
    watching->next = rd_watching;
    rd_watching = watching;
    return watching;
}

// Gives the outermost group's connections back, watching nothing.
static void rd_watching_end(void) {
    RdWatching *watching = rd_watching;
    rd_watching = NULL;
    while (watching != NULL) {
        RdWatching *next = watching->next;
        bool broken = watching->broken;
        if (!broken) {
            RdReply *reply = rd_call(watching->redis, 1, (const char *const[]){"UNWATCH"}, NULL);
            broken = reply == NULL;
            rd_reply_free(reply);
        }
        rd_give_back(watching->url, watching->redis, broken);
        free(watching->url);
        free(watching);
        watching = next;
    }
}

// Sends the outermost group's held writes. Gives true when a key it read
// changed since (nothing of that server's writes was made): the group runs
// again.
static bool redis_group_prepare(Group *group) {
    RdGroupWrites *writes = rd_writes_of(group, false);
    bool conflict = false;
    if (writes != NULL) {
        // One transaction per server, in the order of each server's first
        // write.
        while (writes->first != NULL && !conflict) {
            const char *url = writes->first->url;
            char *failure = NULL;
            RdWatching *watching = rd_watching_for(url, &failure);
            if (watching == NULL) {
                char *message = rd_format("redis: an atomic group's writes were not sent: %s",
                                          failure);
                free(failure);
                raise_panic(message);
            }
            Redis *redis = watching->redis;
            rd_queue(redis, 1, (const char *const[]){"MULTI"}, NULL);
            size_t count = 0;
            RdHeld **at = &writes->first;
            while (*at != NULL) {
                RdHeld *held = *at;
                if (strcmp(held->url, url) == 0) {
                    rd_add(&redis->out, held->command.bytes, held->command.length);
                    count++;
                    *at = held->next;
                    held->next = NULL;
                    rd_held_free(held);
                } else {
                    at = &held->next;
                }
            }
            writes->end = &writes->first;
            while (*writes->end != NULL) {
                writes->end = &(*writes->end)->next;
            }
            rd_queue(redis, 1, (const char *const[]){"EXEC"}, NULL);
            bool sent = rd_flush(redis);
            RdReply *exec = NULL;
            char *problem = NULL;
            for (size_t i = 0; sent && i < count + 2; i++) {
                RdReply *reply = rd_read(redis);
                if (reply == NULL) {
                    sent = false;
                    break;
                }
                if (reply->kind == '-') {
                    // Every slot a cluster says is elsewhere is learned
                    // at once, so that one more run is enough.
                    bool ask = false;
                    free(rd_redirect(url, reply, &ask));
                    if (problem == NULL) {
                        problem = rd_copy(reply->text, reply->length);
                    }
                }
                if (i == count + 1) {
                    exec = reply;
                } else {
                    rd_reply_free(reply);
                }
            }
            if (!sent) {
                watching->broken = true;
                free(problem);
                raise_panic(rd_format("redis: the connection to %s broke while an atomic "
                                      "group's writes were sent; they may not have been made",
                                      url));
            }
            bool moved = problem != NULL &&
                         (strncmp(problem, "MOVED ", 6) == 0 || strncmp(problem, "ASK ", 4) == 0);
            if (moved) {
                // A cluster's slot is elsewhere: learned, and the group runs
                // again (nothing of this transaction was made).
                conflict = true;
            } else if (exec->kind == '_') {
                conflict = true;
            } else if (exec->kind == '-') {
                bool cross = problem != NULL && strncmp(problem, "CROSSSLOT", 9) == 0;
                char *message =
                    rd_format("redis: an atomic group's writes were refused: %s",
                              cross ? rd_cross_slot : problem != NULL ? problem : exec->text);
                rd_reply_free(exec);
                free(problem);
                raise_panic(message);
            } else {
                rd_applied = true;
            }
            rd_reply_free(exec);
            free(problem);
        }
    }
    return conflict;
}

// Whether the outermost group's Redis writes were made: a database
// conflict after them cannot run the group again.
static bool redis_group_applied(void) {
    return rd_applied;
}

static void redis_group_done(Group *group, Group *parent, bool committed) {
    RdGroupWrites *writes = rd_writes_of(group, false);
    if (writes != NULL) {
        if (committed && parent != NULL && writes->first != NULL) {
            RdGroupWrites *outer = rd_writes_of(parent, true);
            *outer->end = writes->first;
            outer->end = writes->end;
        } else {
            rd_held_free(writes->first);
        }
        rd_writes_unlink(writes);
    }
    if (parent == NULL) {
        rd_watching_end();
        rd_applied = false;
    }
}

// ----- Commands ------------------------------------------------------------------------

// A connection kept between a `watch` and the `swap` that follows it (a
// store's `change` outside any atomic group).
static _Thread_local Redis *rd_reserved = NULL;
static _Thread_local char *rd_reserved_url = NULL;

static void rd_reserved_end(bool broken) {
    if (rd_reserved != NULL) {
        rd_give_back(rd_reserved_url, rd_reserved, broken);
    }
    free(rd_reserved_url);
    rd_reserved = NULL;
    rd_reserved_url = NULL;
}

// One command and its reply, on a connection of the pool, following a
// cluster's redirects; `wait_ms`, when not 0, is how long to wait for the
// reply (a waiting pop). NULL and `failure` set when it cannot.
static RdReply *rd_exchange(const char *url, RdWords *words, int wait_ms, char **failure) {
    char *target = rd_copy(url, strlen(url));
    bool asking = false;
    for (int hop = 0;; hop++) {
        Redis *redis = rd_take(target, failure);
        if (redis == NULL) {
            free(target);
            return NULL;
        }
        int timeout = redis->timeout_ms;
        if (wait_ms > 0) {
            redis->timeout_ms = wait_ms;
        }
        if (asking) {
            rd_queue(redis, 1, (const char *const[]){"ASKING"}, NULL);
        }
        rd_queue(redis, words->count, words->words, words->lengths);
        RdReply *asked = asking && rd_flush(redis) ? rd_read(redis) : NULL;
        bool sent = asking ? asked != NULL : rd_flush(redis);
        rd_reply_free(asked);
        RdReply *reply = sent ? rd_read(redis) : NULL;
        redis->timeout_ms = timeout;
        if (reply == NULL) {
            rd_give_back(target, redis, true);
            free(target);
            *failure = rd_copy("the connection to Redis broke", 29);
            return NULL;
        }
        rd_give_back(target, redis, false);
        bool ask = false;
        char *node = hop < 5 ? rd_redirect(url, reply, &ask) : NULL;
        if (node == NULL) {
            free(target);
            return reply;
        }
        rd_reply_free(reply);
        free(target);
        target = node;
        asking = ask;
    }
}

// One command on a connection of the pool.
static List *rd_once(const char *url, RdWords *words, const TypeInfo *info) {
    char *failure = NULL;
    RdReply *reply = rd_exchange(url, words, 0, &failure);
    if (reply == NULL) {
        List *answer = rd_failure(info, failure);
        free(failure);
        return answer;
    }
    List *answer = rd_answer(info, "ok", reply);
    rd_reply_free(reply);
    return answer;
}

// A read inside the outermost group's transaction: WATCH, then the command.
static List *rd_watched_read(const char *url, RdWords *words, const TypeInfo *info) {
    char *failure = NULL;
    RdWatching *watching = rd_watching_for(url, &failure);
    if (watching == NULL) {
        List *answer = rd_failure(info, failure);
        free(failure);
        return answer;
    }
    if (watching->broken) {
        return rd_failure(info, "the connection to Redis broke");
    }
    Redis *redis = watching->redis;
    rd_queue(redis, 2, (const char *const[]){"WATCH", words->words[1]},
             (const size_t[]){5, words->lengths[1]});
    rd_queue(redis, words->count, words->words, words->lengths);
    RdReply *watched = rd_flush(redis) ? rd_read(redis) : NULL;
    RdReply *reply = watched != NULL ? rd_read(redis) : NULL;
    rd_reply_free(watched);
    if (reply == NULL) {
        watching->broken = true;
        return rd_failure(info, "the connection to Redis broke");
    }
    bool ask = false;
    char *node = rd_redirect(url, reply, &ask);
    if (node != NULL && !ask) {
        // The slot moved: read it, watched, where it is now.
        rd_reply_free(reply);
        List *answer = rd_watched_read(node, words, info);
        free(node);
        return answer;
    }
    free(node);
    List *answer = rd_answer(info, "ok", reply);
    rd_reply_free(reply);
    return answer;
}

// Runs a command for generated code. `operation` is "read", "write", "raw"
// (a block's `run`: at once, even inside a group), "peek" (a read that
// watches nothing: what a counter's `add` gives inside a group), "watch" (a read whose
// key the following "swap" checks) or "swap" (a write made only if the
// watched key did not change).
List *destrier_redis_run(String *target, String *operation, String *url, List *words,
                         const TypeInfo *info) {
    (void)target;
    if (words->length == 0) {
        return rd_failure(info, "a command has at least one word");
    }
    RdWords command = rd_words(words);
    const char *op = operation->bytes;
    Group *group = current_group;
    List *answer;
    // On a cluster, the node that keeps the key (its second word).
    char *routed = command.count >= 2 && strcmp(op, "raw") != 0
                       ? rd_route(url->bytes, command.words[1], command.lengths[1])
                       : rd_copy(url->bytes, (size_t)url->length);
    if (strcmp(op, "wait") == 0) {
        // A waiting pop (BLPOP key seconds): at once, even inside a group,
        // its reply awaited a little longer than the pop waits.
        char *failure = NULL;
        double seconds = command.count >= 3 ? strtod(command.words[command.count - 1], NULL) : 0;
        int wait_ms = (int)(seconds * 1000) + 10000;
        RdReply *reply = rd_exchange(routed, &command, wait_ms, &failure);
        if (reply == NULL) {
            answer = rd_failure(info, failure);
            free(failure);
        } else {
            answer = rd_answer(info, "ok", reply);
            rd_reply_free(reply);
        }
        free(routed);
        rd_words_free(&command);
        return answer;
    }
    if (strcmp(op, "raw") == 0 || strcmp(op, "peek") == 0 ||
        (group == NULL && (strcmp(op, "read") == 0 || strcmp(op, "write") == 0))) {
        answer = rd_once(routed, &command, info);
    } else if (group != NULL && (strcmp(op, "write") == 0 || strcmp(op, "swap") == 0)) {
        rd_hold(group, routed, &command);
        answer = rd_answer(info, "held", NULL);
    } else if (group != NULL) {
        // "read" and "watch".
        answer = command.count >= 2 ? rd_watched_read(routed, &command, info)
                                    : rd_once(routed, &command, info);
    } else if (strcmp(op, "watch") == 0) {
        rd_reserved_end(false);
        char *failure = NULL;
        Redis *redis = rd_take(routed, &failure);
        if (redis == NULL) {
            answer = rd_failure(info, failure);
            free(failure);
        } else {
            rd_queue(redis, 2, (const char *const[]){"WATCH", command.words[1]},
                     (const size_t[]){5, command.lengths[1]});
            rd_queue(redis, command.count, command.words, command.lengths);
            RdReply *watched = rd_flush(redis) ? rd_read(redis) : NULL;
            RdReply *reply = watched != NULL ? rd_read(redis) : NULL;
            rd_reply_free(watched);
            if (reply == NULL) {
                rd_give_back(routed, redis, true);
                answer = rd_failure(info, "the connection to Redis broke");
            } else {
                rd_reserved = redis;
                rd_reserved_url = rd_copy(routed, strlen(routed));
                answer = rd_answer(info, "ok", reply);
                rd_reply_free(reply);
            }
        }
    } else if (strcmp(op, "swap") == 0) {
        Redis *redis = rd_reserved;
        if (redis == NULL || strcmp(rd_reserved_url, routed) != 0) {
            rd_reserved_end(false);
            char *failure = NULL;
            redis = rd_take(routed, &failure);
            if (redis == NULL) {
                answer = rd_failure(info, failure);
                free(failure);
                rd_words_free(&command);
                free(routed);
                return answer;
            }
            rd_reserved = redis;
            rd_reserved_url = rd_copy(routed, strlen(routed));
        }
        rd_queue(redis, 1, (const char *const[]){"MULTI"}, NULL);
        rd_queue(redis, command.count, command.words, command.lengths);
        rd_queue(redis, 1, (const char *const[]){"EXEC"}, NULL);
        bool sent = rd_flush(redis);
        RdReply *replies[3] = {NULL, NULL, NULL};
        for (int i = 0; sent && i < 3; i++) {
            replies[i] = rd_read(redis);
            sent = replies[i] != NULL;
        }
        if (!sent) {
            answer = rd_failure(info, "the connection to Redis broke");
        } else if (replies[2]->kind == '_') {
            answer = rd_answer(info, "conflict", NULL);
        } else if (replies[2]->kind == '*' && replies[2]->count == 1) {
            answer = rd_answer(info, "ok", replies[2]->items[0]);
        } else {
            answer = rd_answer(info, "ok", replies[1]->kind == '-' ? replies[1] : replies[2]);
        }
        for (int i = 0; i < 3; i++) {
            rd_reply_free(replies[i]);
        }
        rd_reserved_end(!sent);
    } else {
        answer = rd_failure(info, "unknown operation");
    }
    rd_words_free(&command);
    free(routed);
    return answer;
}

// ----- Channels ------------------------------------------------------------------------

// A connection subscribed to one channel, opened again (after a pause) when
// it breaks. Gives the next message's text, or NULL when `stop` was set.
typedef struct RdSubscriber {
    char *url;
    char *key;
    Redis *redis;
    bool told;  // the last failure to connect was printed
} RdSubscriber;

static RdReply *rd_next_message(RdSubscriber *subscriber) {
    for (;;) {
        if (subscriber->redis == NULL) {
            RdAddress address;
            char *failure = rd_address_parse(subscriber->url, &address);
            Redis *redis = NULL;
            if (failure == NULL) {
                redis = rd_open(&address, &failure);
            }
            rd_address_free(&address);
            if (redis != NULL) {
                redis->timeout_ms = -1;
                RdReply *reply = rd_call(redis, 2, (const char *const[]){"SUBSCRIBE", subscriber->key},
                                         NULL);
                if (reply == NULL || reply->kind != '*') {
                    failure = rd_format("cannot subscribe to %s", subscriber->key);
                    rd_close(redis);
                    redis = NULL;
                }
                rd_reply_free(reply);
            }
            if (redis == NULL) {
                if (!subscriber->told) {
                    fprintf(stderr, "redis: listening to %s: %s; trying again every second\n",
                            subscriber->key, failure != NULL ? failure : "cannot connect");
                    subscriber->told = true;
                }
                free(failure);
                sleep(1);
                continue;
            }
            subscriber->told = false;
            subscriber->redis = redis;
        }
        RdReply *reply = rd_read(subscriber->redis);
        if (reply == NULL) {
            rd_close(subscriber->redis);
            subscriber->redis = NULL;
            continue;
        }
        if (reply->kind == '*' && reply->count == 3 && reply->items[0]->text != NULL &&
            strcmp(reply->items[0]->text, "message") == 0 && reply->items[2]->text != NULL) {
            return reply;
        }
        rd_reply_free(reply);
    }
}

typedef struct RdListen {
    Generator generator;
    char *url;
    char *key;
} RdListen;

typedef struct RdListenIterator {
    Iterator iterator;
    RdSubscriber subscriber;
} RdListenIterator;

static void rd_listen_drop(Object *object) {
    RdListen *listen = (RdListen *)object;
    free(listen->url);
    free(listen->key);
}

static void rd_listen_iterator_drop(Object *object) {
    RdListenIterator *iterator = (RdListenIterator *)object;
    rd_close(iterator->subscriber.redis);
    free(iterator->subscriber.url);
    free(iterator->subscriber.key);
}

static bool rd_listen_next(Iterator *iterator, void *out) {
    RdListenIterator *listening = (RdListenIterator *)iterator;
    // What the program printed shows before it waits, which can be long.
    fflush(stdout);
    RdReply *message = rd_next_message(&listening->subscriber);
    String *text = destrier_string_new(message->items[2]->text,
                                       (int64_t)message->items[2]->length);
    rd_reply_free(message);
    memcpy(out, &text, sizeof text);
    return true;
}

static Iterator *rd_listen_start(Generator *generator) {
    RdListen *listen = (RdListen *)generator;
    RdListenIterator *iterator =
        destrier_allocate(sizeof(RdListenIterator), rd_listen_iterator_drop);
    iterator->iterator.next = rd_listen_next;
    memset(&iterator->subscriber, 0, sizeof iterator->subscriber);
    iterator->subscriber.url = rd_copy(listen->url, strlen(listen->url));
    iterator->subscriber.key = rd_copy(listen->key, strlen(listen->key));
    return &iterator->iterator;
}

// The messages published on `key`, for as long as the program reads them.
Generator *destrier_redis_listen(String *target, String *url, String *key, const TypeInfo *info) {
    (void)target;
    RdListen *listen = destrier_allocate(sizeof(RdListen), rd_listen_drop);
    listen->generator.start = rd_listen_start;
    listen->generator.element = info;
    listen->generator.pure = false;
    listen->url = rd_copy(url->bytes, (size_t)url->length);
    listen->key = rd_copy(key->bytes, (size_t)key->length);
    return &listen->generator;
}

// ----- Streams followed ----------------------------------------------------------------
//
// A stream's `follow`: a connection of its own waits (XREAD BLOCK) for the
// entries after the last one given, and gives each as "<id>\n<value>". It
// connects again, once a second, when it breaks, going on after the last
// id it gave.

typedef struct RdFollow {
    Generator generator;
    char *url;
    char *key;
    char *after;
} RdFollow;

typedef struct RdFollowIterator {
    Iterator iterator;
    char *url;
    char *key;
    char *last;
    Redis *redis;
    bool told;
    RdReply *batch;  // the entries read, given one by one
    size_t next;
} RdFollowIterator;

static void rd_follow_drop(Object *object) {
    RdFollow *follow = (RdFollow *)object;
    free(follow->url);
    free(follow->key);
    free(follow->after);
}

static void rd_follow_iterator_drop(Object *object) {
    RdFollowIterator *iterator = (RdFollowIterator *)object;
    rd_close(iterator->redis);
    rd_reply_free(iterator->batch);
    free(iterator->url);
    free(iterator->key);
    free(iterator->last);
}

static bool rd_follow_next(Iterator *iterator, void *out) {
    RdFollowIterator *following = (RdFollowIterator *)iterator;
    fflush(stdout);
    for (;;) {
        // The next entry of the batch: [id, [field, value, ...]].
        while (following->batch != NULL && following->next < following->batch->count) {
            RdReply *entry = following->batch->items[following->next++];
            if (entry->kind != '*' || entry->count < 2 || entry->items[0]->text == NULL) {
                continue;
            }
            free(following->last);
            following->last = rd_copy(entry->items[0]->text, entry->items[0]->length);
            RdReply *fields = entry->items[1];
            const char *value = "";
            size_t value_length = 0;
            for (size_t i = 0; i + 1 < fields->count; i += 2) {
                if (fields->items[i]->text != NULL && strcmp(fields->items[i]->text, "v") == 0 &&
                    fields->items[i + 1]->text != NULL) {
                    value = fields->items[i + 1]->text;
                    value_length = fields->items[i + 1]->length;
                }
            }
            RdBytes text = {0};
            rd_add(&text, entry->items[0]->text, entry->items[0]->length);
            rd_add(&text, "\n", 1);
            rd_add(&text, value, value_length);
            String *given = destrier_string_new(text.bytes != NULL ? text.bytes : "",
                                                (int64_t)text.length);
            free(text.bytes);
            memcpy(out, &given, sizeof given);
            return true;
        }
        rd_reply_free(following->batch);
        following->batch = NULL;
        following->next = 0;
        if (following->redis == NULL) {
            RdAddress address;
            char *failure = rd_address_parse(following->url, &address);
            Redis *redis = NULL;
            if (failure == NULL) {
                redis = rd_open(&address, &failure);
            }
            rd_address_free(&address);
            if (redis == NULL) {
                if (!following->told) {
                    fprintf(stderr, "redis: following %s: %s; trying again every second\n",
                            following->key, failure != NULL ? failure : "cannot connect");
                    following->told = true;
                }
                free(failure);
                sleep(1);
                continue;
            }
            redis->timeout_ms = -1;
            following->told = false;
            following->redis = redis;
        }
        const char *words[8] = {"XREAD", "COUNT", "100", "BLOCK", "0", "STREAMS",
                                following->key, following->last};
        rd_queue(following->redis, 8, words, NULL);
        // The reply: [[key, [entries]]], or nothing.
        RdReply *reply = rd_flush(following->redis) ? rd_read(following->redis) : NULL;
        if (reply == NULL) {
            rd_close(following->redis);
            following->redis = NULL;
            continue;
        }
        if (reply->kind == '-') {
            fprintf(stderr, "redis: following %s: %s\n", following->key, reply->text);
            rd_reply_free(reply);
            sleep(1);
            continue;
        }
        if (reply->kind == '*' && reply->count >= 1 && reply->items[0]->kind == '*' &&
            reply->items[0]->count >= 2) {
            // "$" means "after what is there now": from here on, the ids read.
            RdReply *entries = reply->items[0]->items[1];
            reply->items[0]->items[1] = NULL;
            reply->items[0]->count = 1;
            following->batch = entries;
        }
        rd_reply_free(reply);
    }
}

static Iterator *rd_follow_start(Generator *generator) {
    RdFollow *follow = (RdFollow *)generator;
    RdFollowIterator *iterator =
        destrier_allocate(sizeof(RdFollowIterator), rd_follow_iterator_drop);
    memset((char *)iterator + sizeof(Iterator), 0, sizeof *iterator - sizeof(Iterator));
    iterator->iterator.next = rd_follow_next;
    iterator->url = rd_copy(follow->url, strlen(follow->url));
    iterator->key = rd_copy(follow->key, strlen(follow->key));
    iterator->last = rd_copy(follow->after, strlen(follow->after));
    return &iterator->iterator;
}

// A stream's entries after `after` ("$": those added from now on), for as
// long as the program reads them.
Generator *destrier_redis_follow(String *target, String *url, String *key, String *after,
                                 const TypeInfo *info) {
    (void)target;
    RdFollow *follow = destrier_allocate(sizeof(RdFollow), rd_follow_drop);
    follow->generator.start = rd_follow_start;
    follow->generator.element = info;
    follow->generator.pure = false;
    char *routed = rd_route(url->bytes, key->bytes, (size_t)key->length);
    follow->url = routed;
    follow->key = rd_copy(key->bytes, (size_t)key->length);
    follow->after = rd_copy(after->bytes, (size_t)after->length);
    return &follow->generator;
}

// A channel's handler: a thread of its own subscribes and gives each
// message to the handler, which runs it in an atomic group and gives back
// why it failed, or nothing.
typedef struct RdHandler {
    RdSubscriber subscriber;
    Closure *handler;
    Adapter1 adapter;
} RdHandler;

static void *rd_handler_thread(void *argument) {
    RdHandler *handler = argument;
    for (;;) {
        RdReply *message = rd_next_message(&handler->subscriber);
        String *text = destrier_string_new(message->items[2]->text,
                                           (int64_t)message->items[2]->length);
        rd_reply_free(message);
        String *result = NULL;
        Boundary here;
        here.outer = boundary;
        here.stays = stays_here;
        if (sigsetjmp(here.jump, 0) == 0) {
            boundary = &here;
            handler->adapter(handler->handler, &text, &result);
            boundary = here.outer;
            if (result != NULL && result->length > 0) {
                fflush(stdout);
                fprintf(stderr, "redis: the handler of %s failed: %s\n", handler->subscriber.key,
                        result->bytes);
            }
            destrier_release(result);
            continue;
        }
        boundary = here.outer;
        fflush(stdout);
        fprintf(stderr, "redis: the handler of %s panicked: %s\n", handler->subscriber.key,
                panic_message != NULL ? panic_message : "(no message)");
        free(panic_message);
        panic_message = NULL;
        while (current_group != NULL) {
            destrier_atomic_abort();
        }
        draining = false;
        pending_count = 0;
    }
    return NULL;
}

void destrier_redis_subscribe(String *target, String *url, String *key, Closure *handler,
                              Adapter1 adapter) {
    (void)target;
    RdHandler *subscription = calloc(1, sizeof *subscription);
    if (subscription == NULL) {
        out_of_memory();
    }
    subscription->subscriber.url = rd_copy(url->bytes, (size_t)url->length);
    subscription->subscriber.key = rd_copy(key->bytes, (size_t)key->length);
    destrier_retain(handler);
    subscription->handler = handler;
    subscription->adapter = adapter;
    pthread_t thread;
    destrier_sharing_forever();
    if (pthread_create(&thread, NULL, rd_handler_thread, subscription) != 0) {
        destrier_panic_text("redis: cannot start a channel's handler");
    }
    pthread_detach(thread);
}

// Tables kept in Redis, for programs that use the `sql` module.
#ifdef DESTRIER_SQL
#include "redis_tables.c"
#endif
