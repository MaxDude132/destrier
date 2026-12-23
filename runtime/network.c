// The `network` module's connections, listeners and UDP sockets. Compiled
// into programs that use the module (driver.rs adds it after websocket.c,
// whose connecting, growing bytes and clock it uses).
//
// The program knows each by a number. What waits (receiving, accepting)
// waits in steps, so that closing it elsewhere, or the end of a `within`
// around it, is noticed: the waiting then ends as if the socket was closed,
// and the call leaves (`destrier_limit_check`) once it let go of everything.

#ifndef DESTRIER_WINDOWS
#include <arpa/inet.h>
#endif

enum { NET_STEP = 100 };  // how long a wait's steps are, in milliseconds
// The longest line, and the most bytes `receive_exactly` takes.
#define NET_LIMIT (256 * 1024 * 1024)
#define NET_LINE_LIMIT (16 * 1024 * 1024)

typedef enum { NET_CONNECTION, NET_LISTENER, NET_PACKETS } NetKind;

typedef struct NetSocket {
    NetKind kind;
    int64_t number;
    int socket;
    DestrierTls *tls;
    pthread_mutex_t io;  // held to use `tls`, by one thread at a time
    // What came and was not taken yet: `start` to `length`.
    pthread_mutex_t reading;
    WsBytes came;
    size_t start;
    char host[INET6_ADDRSTRLEN];
    int port;
    // Of `net_lock`.
    int holders;
    _Atomic bool closed;
    struct NetSocket *next;
} NetSocket;

static pthread_mutex_t net_lock = PTHREAD_MUTEX_INITIALIZER;
static NetSocket *net_sockets;
static int64_t net_count;
// The connection a handler of `serve` answers, on its thread.
static __thread int64_t net_served;

static void net_name(const struct sockaddr_storage *address, char *host, int *port) {
    if (address->ss_family == AF_INET6) {
        const struct sockaddr_in6 *six = (const struct sockaddr_in6 *)address;
        inet_ntop(AF_INET6, &six->sin6_addr, host, INET6_ADDRSTRLEN);
        *port = ntohs(six->sin6_port);
        // An IPv4 address, as a socket for both writes it.
        if (strncmp(host, "::ffff:", 7) == 0 && strchr(host, '.') != NULL) {
            memmove(host, host + 7, strlen(host + 7) + 1);
        }
    } else {
        const struct sockaddr_in *four = (const struct sockaddr_in *)address;
        inet_ntop(AF_INET, &four->sin_addr, host, INET6_ADDRSTRLEN);
        *port = ntohs(four->sin_port);
    }
}

static NetSocket *net_add(NetKind kind, int fd) {
    NetSocket *made = calloc(1, sizeof(NetSocket));
    if (made == NULL) {
        abort();
    }
    made->kind = kind;
    made->socket = fd;
    pthread_mutex_init(&made->io, NULL);
    pthread_mutex_init(&made->reading, NULL);
    made->holders = 1;
    struct sockaddr_storage address;
    socklen_t size = sizeof address;
    int known = kind == NET_CONNECTION ? getpeername(fd, (struct sockaddr *)&address, &size)
                                       : getsockname(fd, (struct sockaddr *)&address, &size);
    if (known == 0) {
        net_name(&address, made->host, &made->port);
    }
    pthread_mutex_lock(&net_lock);
    made->number = ++net_count;
    made->next = net_sockets;
    net_sockets = made;
    pthread_mutex_unlock(&net_lock);
    return made;
}

// The socket `number`, held until `net_leave`; NULL once closed.
static NetSocket *net_hold(int64_t number) {
    pthread_mutex_lock(&net_lock);
    NetSocket *found = net_sockets;
    while (found != NULL && found->number != number) {
        found = found->next;
    }
    if (found != NULL) {
        found->holders++;
    }
    pthread_mutex_unlock(&net_lock);
    return found;
}

static void net_leave(NetSocket *one) {
    pthread_mutex_lock(&net_lock);
    bool last = --one->holders == 0;
    pthread_mutex_unlock(&net_lock);
    if (last) {
        if (one->tls != NULL) {
            destrier_tls_end(one->tls);
        }
        socket_close(one->socket);
        pthread_mutex_destroy(&one->io);
        pthread_mutex_destroy(&one->reading);
        free(one->came.bytes);
        free(one);
    }
}

static void net_close(int64_t number) {
    pthread_mutex_lock(&net_lock);
    NetSocket **place = &net_sockets;
    while (*place != NULL && (*place)->number != number) {
        place = &(*place)->next;
    }
    NetSocket *found = *place;
    if (found != NULL) {
        *place = found->next;
        atomic_store(&found->closed, true);
    }
    pthread_mutex_unlock(&net_lock);
    if (found != NULL) {
        net_leave(found);
    }
}

// Waits for `events` on a socket: 1 when ready, 0 past `deadline`
// (`ws_now()`; below zero: none), -1 once the program closed it.
static int net_wait(NetSocket *one, short events, int64_t deadline) {
    while (true) {
        if (atomic_load(&one->closed) ||
            (current_limit != NULL && limit_over(current_limit))) {
            return -1;
        }
        int64_t step = NET_STEP;
        if (deadline >= 0) {
            int64_t left = deadline - ws_now();
            step = left < 0 ? 0 : left < step ? left : step;
        }
        struct pollfd wanted = {.fd = one->socket, .events = events};
        int ready = poll(&wanted, 1, (int)step);
        if (ready > 0) {
            return 1;
        }
        if (deadline >= 0 && ws_now() >= deadline) {
            return 0;
        }
    }
}

// Reads more of a connection: 1 when some came, 0 at its end, -1 past the
// deadline, -2 on a failure (`errno`), -3 once closed here.
static int net_fill(NetSocket *one, int64_t deadline) {
    if (one->start > 0) {
        memmove(one->came.bytes, one->came.bytes + one->start, one->came.length - one->start);
        one->came.length -= one->start;
        one->start = 0;
    }
    unsigned char piece[65536];
    while (true) {
        bool pending = false;
        if (one->tls != NULL) {
            pthread_mutex_lock(&one->io);
            pending = destrier_tls_pending(one->tls) > 0;
            pthread_mutex_unlock(&one->io);
        }
        if (!pending) {
            int ready = net_wait(one, POLLIN, deadline);
            if (ready <= 0) {
                return ready == 0 ? -1 : -3;
            }
        }
        long got;
        if (one->tls != NULL) {
            pthread_mutex_lock(&one->io);
            got = destrier_tls_receive(one->tls, piece, sizeof piece);
            pthread_mutex_unlock(&one->io);
        } else {
            got = recv(one->socket, (char *)piece, sizeof piece, 0);
            if (got < 0 && (errno == EINTR || errno == EAGAIN)) {
                continue;
            }
        }
        if (got < 0) {
            return -2;
        }
        if (got > 0) {
            ws_add(&one->came, piece, (size_t)got);
        }
        return got > 0 ? 1 : 0;
    }
}

static bool net_send(NetSocket *one, const char *bytes, size_t length) {
    if (one->tls != NULL) {
        pthread_mutex_lock(&one->io);
        bool sent = destrier_tls_send(one->tls, (const unsigned char *)bytes, length) == 0;
        pthread_mutex_unlock(&one->io);
        return sent;
    }
    while (length > 0) {
        int ready = net_wait(one, POLLOUT, -1);
        if (ready < 0) {
            errno = EPIPE;
            return false;
        }
        // In pieces: a blocking socket waits until a piece is taken.
        size_t piece = length < 65536 ? length : 65536;
        ssize_t sent = send(one->socket, bytes, piece, MSG_NOSIGNAL);
        if (sent <= 0) {
            if (sent < 0 && (errno == EINTR || errno == EAGAIN)) {
                continue;
            }
            return false;
        }
        bytes += sent;
        length -= (size_t)sent;
    }
    return true;
}

// A socket bound to `host` and `port`; -1 with why in `*error`.
static int net_bind(const char *host, const char *port, int type, char **error) {
    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = type;
    hints.ai_flags = AI_PASSIVE;
    struct addrinfo *found = NULL;
    if (getaddrinfo(host, port, &hints, &found) != 0) {
        *error = ws_format("cannot find the host %s", host);
        return -1;
    }
    int fd = -1, problem = EADDRNOTAVAIL;
    for (struct addrinfo *each = found; each != NULL && fd < 0; each = each->ai_next) {
#ifdef SOCK_CLOEXEC
        fd = socket(each->ai_family, each->ai_socktype | SOCK_CLOEXEC, each->ai_protocol);
#else
        fd = socket(each->ai_family, each->ai_socktype, each->ai_protocol);
#endif
        if (fd < 0) {
            problem = errno;
            continue;
        }
#ifndef SOCK_CLOEXEC
        // Apple's systems: no SOCK_CLOEXEC, and SIGPIPE turned off per socket.
        fcntl(fd, F_SETFD, FD_CLOEXEC);
        int quiet = 1;
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &quiet, sizeof quiet);
#endif
#ifndef DESTRIER_WINDOWS
        // (On Windows this would let two programs share the port.)
        int on = 1;
        if (type == SOCK_STREAM) {
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
        }
#endif
        if (bind(fd, each->ai_addr, each->ai_addrlen) != 0 ||
            (type == SOCK_STREAM && listen(fd, 512) != 0)) {
            problem = errno;
            socket_close(fd);
            fd = -1;
        }
    }
    freeaddrinfo(found);
    if (fd < 0) {
        *error = ws_format("cannot listen on %s port %s: %s", host, port, strerror(problem));
    }
    return fd;
}

// The next connection made to a listener, or NULL: once closed, or with
// `*error` set.
static NetSocket *net_accept(NetSocket *listener, char **error) {
    while (true) {
        if (net_wait(listener, POLLIN, -1) < 0) {
            return NULL;
        }
        int fd = accept(listener->socket, NULL, NULL);
        if (fd >= 0) {
#ifdef F_SETFD
            fcntl(fd, F_SETFD, FD_CLOEXEC);
#endif
#ifdef SO_NOSIGPIPE
            int quiet = 1;
            setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &quiet, sizeof quiet);
#endif
            socket_blocking(fd, 1);
            int on = 1;
            setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, (void *)&on, sizeof on);
            return net_add(NET_CONNECTION, fd);
        }
        if (errno == EMFILE || errno == ENFILE || errno == ENOBUFS || errno == ENOMEM) {
            // Until a connection open now is closed.
            struct timespec pause = {0, 20 * 1000000};
            nanosleep(&pause, NULL);
        } else if (errno == EBADF || errno == EINVAL) {
            *error = ws_format("cannot take a connection: %s", strerror(errno));
            return NULL;
        }
        // Anything else is about a connection that ended before it was taken.
    }
}

// ----- What the module calls ---------------------------------------------------------
//
// `destrier_network_run(operation, arguments, bytes)` gives a letter and
// what follows it: "k" what was asked, "n" when there is nothing more, "t"
// past the time limit, "e" and why it failed. The arguments are lines; the
// first is the socket's number, or the host.

static String *net_answer(char letter, const char *bytes, size_t length) {
    String *answer = destrier_allocate((int64_t)(sizeof(String) + length + 2), NULL);
    answer->length = (int64_t)length + 1;
    answer->bytes[length + 1] = '\0';
    answer->bytes[0] = letter;
    if (length > 0) {
        memcpy(answer->bytes + 1, bytes, length);
    }
    return answer;
}

static String *net_failure(char *why) {
    String *answer = net_answer('e', why, strlen(why));
    free(why);
    return answer;
}

static String *net_described(const NetSocket *one) {
    char text[128];
    snprintf(text, sizeof text, "%lld\n%s\n%d", (long long)one->number, one->host, one->port);
    return net_answer('k', text, strlen(text));
}

// The next line of `text`, whose end it moves to; ended by a zero.
static char *net_line(char **text) {
    char *line = *text;
    char *end = strchr(line, '\n');
    if (end != NULL) {
        *end = '\0';
        *text = end + 1;
    } else {
        *text = line + strlen(line);
    }
    return line;
}

static String *net_connect(char *arguments) {
    WsUrl url = {0};
    snprintf(url.host, sizeof url.host, "%s", net_line(&arguments));
    snprintf(url.port, sizeof url.port, "%s", net_line(&arguments));
    bool secure = net_line(&arguments)[0] == '1';
    int64_t limit = strtoll(net_line(&arguments), NULL, 10);
    char *error = NULL;
    int fd = ws_connect(&url, ws_now() + limit, &error);
    if (fd < 0) {
        return net_failure(error);
    }
    DestrierTls *tls = NULL;
    if (secure) {
        ws_timeouts(fd, limit > 0 ? limit : 1);
        const char *roots = getenv("SSL_CERT_FILE");
        tls = destrier_tls_start(fd, url.host, 1, roots, &error);
        if (tls == NULL) {
            socket_close(fd);
            return net_failure(error != NULL ? error : ws_format("the TLS handshake failed"));
        }
        ws_timeouts(fd, 0);
    }
    NetSocket *made = net_add(NET_CONNECTION, fd);
    made->tls = tls;
    return net_described(made);
}

static String *net_open(char *arguments, int type) {
    const char *host = net_line(&arguments);
    const char *port = net_line(&arguments);
    char *error = NULL;
    int fd = net_bind(host, port, type, &error);
    if (fd < 0) {
        return net_failure(error);
    }
    return net_described(net_add(type == SOCK_STREAM ? NET_LISTENER : NET_PACKETS, fd));
}

static String *net_send_to(NetSocket *one, char *arguments, String *bytes) {
    const char *host = net_line(&arguments);
    const char *port = net_line(&arguments);
    struct sockaddr_storage own;
    socklen_t size = sizeof own;
    getsockname(one->socket, (struct sockaddr *)&own, &size);
    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = own.ss_family;
    hints.ai_socktype = SOCK_DGRAM;
#ifdef AI_V4MAPPED
    if (own.ss_family == AF_INET6) {
        hints.ai_flags = AI_V4MAPPED;
    }
#endif
    struct addrinfo *found = NULL;
    if (getaddrinfo(host, port, &hints, &found) != 0) {
        return net_failure(ws_format("cannot find the host %s", host));
    }
    ssize_t sent = sendto(one->socket, bytes->bytes, (size_t)bytes->length, MSG_NOSIGNAL,
                          found->ai_addr, found->ai_addrlen);
    int problem = errno;
    freeaddrinfo(found);
    if (sent < 0) {
        return net_failure(
            ws_format("cannot send to %s port %s: %s", host, port, strerror(problem)));
    }
    return net_answer('k', NULL, 0);
}

// How many bytes of the name of who sent a packet come before it.
enum { NET_SENDER = 64 };

static String *net_packet(NetSocket *one, int64_t deadline) {
    char *piece = malloc(65536 + NET_SENDER);
    if (piece == NULL) {
        abort();
    }
    while (true) {
        int ready = net_wait(one, POLLIN, deadline);
        if (ready <= 0) {
            free(piece);
            return net_answer(ready == 0 ? 't' : 'n', NULL, 0);
        }
        struct sockaddr_storage from;
        socklen_t size = sizeof from;
        ssize_t got = recvfrom(one->socket, piece + NET_SENDER, 65536, 0, (struct sockaddr *)&from,
                               &size);
        if (got < 0) {
            // A packet lost, or the answer to one sent where nobody listens.
            continue;
        }
        char host[INET6_ADDRSTRLEN] = "";
        int port = 0;
        net_name(&from, host, &port);
        memset(piece, ' ', NET_SENDER);
        char name[NET_SENDER + 1];
        int length = snprintf(name, sizeof name, "%s %d", host, port);
        memcpy(piece, name, (size_t)length);
        String *answer = net_answer('k', piece, NET_SENDER + (size_t)got);
        free(piece);
        return answer;
    }
}

static String *net_no_more(int filled) {
    if (filled == -1) {
        return net_answer('t', NULL, 0);
    }
    if (filled == -2) {
        return net_failure(ws_format("the connection was lost: %s", strerror(errno)));
    }
    return net_answer('n', NULL, 0);
}

static String *net_take(NetSocket *one, size_t length, size_t drop) {
    String *answer = net_answer('k', one->came.bytes + one->start, length);
    one->start += length + drop;
    return answer;
}

// What came, `most` bytes at most, waiting for one at least.
static String *net_receive(NetSocket *one, int64_t most, int64_t deadline) {
    if (one->start == one->came.length) {
        int filled = net_fill(one, deadline);
        if (filled <= 0) {
            return net_no_more(filled);
        }
    }
    size_t have = one->came.length - one->start;
    return net_take(one, have < (size_t)most ? have : (size_t)most, 0);
}

static String *net_receive_exactly(NetSocket *one, int64_t count, int64_t deadline) {
    if (count > NET_LIMIT) {
        return net_failure(ws_format("more than 256 MB asked at once"));
    }
    while (one->came.length - one->start < (size_t)count) {
        int filled = net_fill(one, deadline);
        if (filled == 0 && one->came.length > one->start) {
            return net_failure(ws_format("the connection ended after %lld of %lld bytes",
                                         (long long)(one->came.length - one->start),
                                         (long long)count));
        }
        if (filled <= 0) {
            return net_no_more(filled);
        }
    }
    return net_take(one, (size_t)count, 0);
}

static String *net_receive_line(NetSocket *one, int64_t deadline) {
    size_t looked = 0;
    while (true) {
        size_t have = one->came.length - one->start;
        const char *bytes = one->came.bytes + one->start;
        const char *end = have > looked ? memchr(bytes + looked, '\n', have - looked) : NULL;
        if (end != NULL) {
            size_t length = (size_t)(end - bytes);
            size_t drop = 1;
            if (length > 0 && bytes[length - 1] == '\r') {
                length--;
                drop++;
            }
            return net_take(one, length, drop);
        }
        if (have > NET_LINE_LIMIT) {
            return net_failure(ws_format("a line longer than 16 MB"));
        }
        looked = have;
        int filled = net_fill(one, deadline);
        if (filled == 0 && one->came.length > one->start) {
            // The last line, without its end.
            return net_take(one, one->came.length - one->start, 0);
        }
        if (filled <= 0) {
            return net_no_more(filled);
        }
    }
}

// What waits for the one socket, `kind` of it at a time.
static String *net_next(NetSocket *one, const char *kind, int64_t amount, int64_t limit) {
    int64_t deadline = limit < 0 ? -1 : ws_now() + limit;
    if (strcmp(kind, "accept") == 0) {
        char *error = NULL;
        NetSocket *made = net_accept(one, &error);
        if (made == NULL) {
            return error != NULL ? net_failure(error) : net_answer('n', NULL, 0);
        }
        return net_described(made);
    }
    if (strcmp(kind, "packet") == 0) {
        return net_packet(one, deadline);
    }
    pthread_mutex_lock(&one->reading);
    String *answer = strcmp(kind, "line") == 0      ? net_receive_line(one, deadline)
                     : strcmp(kind, "exactly") == 0 ? net_receive_exactly(one, amount, deadline)
                                                    : net_receive(one, amount, deadline);
    pthread_mutex_unlock(&one->reading);
    return answer;
}

String *destrier_network_run(String *operation, String *arguments, String *bytes) {
    const char *asked = operation->bytes;
    char *copy = strndup(arguments->bytes, (size_t)arguments->length);
    char *rest = copy;
    String *answer;
    if (strcmp(asked, "connect") == 0) {
        answer = net_connect(rest);
    } else if (strcmp(asked, "listen") == 0) {
        answer = net_open(rest, SOCK_STREAM);
    } else if (strcmp(asked, "packets") == 0) {
        answer = net_open(rest, SOCK_DGRAM);
    } else {
        int64_t number = strcmp(asked, "served") == 0 ? net_served
                                                      : strtoll(net_line(&rest), NULL, 10);
        NetSocket *one = net_hold(number);
        if (strcmp(asked, "close") == 0) {
            net_close(number);
            answer = net_answer('k', NULL, 0);
        } else if (one == NULL) {
            answer = net_failure(ws_format("it is closed"));
        } else if (strcmp(asked, "served") == 0) {
            answer = net_described(one);
        } else if (strcmp(asked, "send") == 0) {
            answer = net_send(one, bytes->bytes, (size_t)bytes->length)
                         ? net_answer('k', NULL, 0)
                         : net_failure(ws_format("the connection was lost"));
        } else if (strcmp(asked, "send_to") == 0) {
            answer = net_send_to(one, rest, bytes);
        } else if (strcmp(asked, "finish") == 0) {
            shutdown(one->socket, SHUT_WR);
            answer = net_answer('k', NULL, 0);
        } else {
            int64_t amount = strtoll(net_line(&rest), NULL, 10);
            int64_t limit = strtoll(net_line(&rest), NULL, 10);
            answer = net_next(one, asked, amount, limit);
        }
        if (one != NULL) {
            net_leave(one);
        }
    }
    free(copy);
    if (current_limit != NULL && limit_over(current_limit)) {
        destrier_release(answer);
        destrier_limit_check();
    }
    return answer;
}

// ----- Everything that comes, for a `for` ------------------------------------------

typedef struct NetComing {
    Generator generator;
    int64_t number;
    char kind[16];
} NetComing;

typedef struct NetComingIterator {
    Iterator iterator;
    int64_t number;
    const char *kind;
    bool ended;
} NetComingIterator;

static bool net_coming_next(Iterator *iterator, void *out) {
    NetComingIterator *coming = (NetComingIterator *)iterator;
    if (coming->ended) {
        return false;
    }
    NetSocket *one = net_hold(coming->number);
    String *answer = one != NULL ? net_next(one, coming->kind, 65536, -1) : NULL;
    if (one != NULL) {
        net_leave(one);
    }
    if (answer == NULL || answer->bytes[0] != 'k') {
        coming->ended = true;
        destrier_release(answer);
        destrier_limit_check();
        return false;
    }
    memcpy(out, &answer, sizeof answer);
    return true;
}

static const char *const net_kinds[] = {"accept", "packet", "line", "receive"};

static Iterator *net_coming_start(Generator *generator) {
    NetComing *coming = (NetComing *)generator;
    NetComingIterator *iterator = destrier_allocate(sizeof(NetComingIterator), NULL);
    iterator->iterator.next = net_coming_next;
    iterator->number = coming->number;
    iterator->ended = false;
    for (size_t index = 0; index < sizeof net_kinds / sizeof *net_kinds; index++) {
        if (strcmp(net_kinds[index], coming->kind) == 0) {
            iterator->kind = net_kinds[index];
        }
    }
    return &iterator->iterator;
}

Generator *destrier_network_coming(String *kind, String *number, const TypeInfo *info) {
    NetComing *coming = destrier_allocate(sizeof(NetComing), NULL);
    coming->generator.start = net_coming_start;
    coming->generator.element = info;
    coming->generator.pure = false;
    coming->number = strtoll(number->bytes, NULL, 10);
    snprintf(coming->kind, sizeof coming->kind, "%s", kind->bytes);
    return &coming->generator;
}

// ----- Answering each connection on a thread of its own ----------------------------

typedef struct NetServing {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    int64_t open;
} NetServing;

typedef struct NetAnswer {
    NetServing *serving;
    Closure *work;
    Adapter0 adapter;
    const TypeInfo *info;
    int64_t number;
    Limit *limit;
    bool serial;
    int slot;
} NetAnswer;

static void net_answer_one(Closure *work, Adapter0 adapter, const TypeInfo *info,
                           int64_t number, Limit *limit) {
    int64_t outer = net_served;
    net_served = number;
    char *panic = NULL;
    List *result = limit_run(work, adapter, info, limit, &panic);
    limit_end(limit);
    net_served = outer;
    net_close(number);
    if (panic != NULL && !is_limit(panic)) {
        // It ends this connection, not the program.
        fprintf(stderr, "panic answering a connection: %s\n", panic);
    }
    free(panic);
    destrier_release(result);
}

static void *net_answer_main(void *argument) {
    NetAnswer *answer = argument;
    thread_index = answer->slot;
    serial_thread = answer->serial || answer->slot == 0;
    prepare_thread_stack();
    if (!serial_thread) {
        atomic_fetch_add(&running_threads, 1);
    }
    net_answer_one(answer->work, answer->adapter, answer->info, answer->number,
                   answer->limit);
    destrier_release(answer->work);
    if (serial_thread) {
        serial_thread_end();
    } else {
        atomic_fetch_sub(&running_threads, 1);
    }
    guest_leave(answer->slot);
    NetServing *serving = answer->serving;
    free(answer);
    pthread_mutex_lock(&serving->lock);
    serving->open--;
    pthread_cond_signal(&serving->changed);
    pthread_mutex_unlock(&serving->lock);
    return NULL;
}

// Calls the one function of `works` for each connection made to the
// listener, until it is closed; then waits for the connections still open.
void destrier_network_serve(List *works, String *listener, Adapter0 adapter,
                            const TypeInfo *info) {
    Closure *work = ((Closure **)works->data)[0];
    NetSocket *one = net_hold(strtoll(listener->bytes, NULL, 10));
    if (one == NULL) {
        return;
    }
    ensure_pool();
    destrier_sharing_forever();
    NetServing serving = {.open = 0};
    pthread_mutex_init(&serving.lock, NULL);
    pthread_cond_init(&serving.changed, NULL);
    pthread_attr_t attributes;
    pthread_attr_init(&attributes);
    pthread_attr_setdetachstate(&attributes, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attributes, (size_t)64 * 1024 * 1024);
    while (true) {
        char *error = NULL;
        NetSocket *made = net_accept(one, &error);
        free(error);
        if (made == NULL) {
            break;
        }
        NetAnswer *answer = allocate_bytes(sizeof(NetAnswer));
        *answer = (NetAnswer){.serving = &serving,
                              .work = work,
                              .adapter = adapter,
                              .info = info,
                              .number = made->number,
                              .limit = limit_begin(current_limit),
                              .serial = serial_thread || stays_here > 0};
        destrier_retain(work);
        answer->slot = answer->serial ? 0 : guest_enter();
        pthread_mutex_lock(&serving.lock);
        serving.open++;
        pthread_mutex_unlock(&serving.lock);
        pthread_t thread;
        if (pthread_create(&thread, &attributes, net_answer_main, answer) != 0) {
            // No thread to be had: this one answers.
            guest_leave(answer->slot);
            Limit *limit = answer->limit;
            int64_t answer_number = answer->number;
            free(answer);
            net_answer_one(work, adapter, info, answer_number, limit);
            destrier_release(work);
            pthread_mutex_lock(&serving.lock);
            serving.open--;
            pthread_mutex_unlock(&serving.lock);
        }
    }
    pthread_attr_destroy(&attributes);
    pthread_mutex_lock(&serving.lock);
    while (serving.open > 0) {
        pthread_cond_wait(&serving.changed, &serving.lock);
    }
    pthread_mutex_unlock(&serving.lock);
    pthread_mutex_destroy(&serving.lock);
    pthread_cond_destroy(&serving.changed);
    net_leave(one);
    destrier_limit_check();
}
